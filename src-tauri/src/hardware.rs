use serde::Serialize;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Hardware {
    pub gpu: Option<String>,
    pub arch: String,
    pub vendor_id: Option<u32>,
    pub vram_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vram_budget_bytes: Option<u64>,
    /// Per-process local VRAM usage from DXGI (NOT system-wide usage).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vram_current_usage_bytes: Option<u64>,
    pub logical_cores: usize,
    pub cpu: Option<String>,
    pub os: String,
    pub driver: Option<String>,
    pub monitor_max_width: Option<u32>,
    pub monitor_max_height: Option<u32>,
}

/// Reads the processor brand string via CPUID leaves `0x8000_0002..=0x8000_0004` without spawning processes.
pub(crate) fn detect_cpu_brand() -> Option<String> {
    #[cfg(target_arch = "x86_64")]
    {
        #[allow(unused_unsafe)]
        let max_ext = unsafe { core::arch::x86_64::__cpuid(0x8000_0000) }.eax;
        if max_ext < 0x8000_0004 {
            return None;
        }
        let mut raw = [0u8; 48];
        for (i, leaf) in [0x8000_0002u32, 0x8000_0003, 0x8000_0004]
            .into_iter()
            .enumerate()
        {
            #[allow(unused_unsafe)]
            let res = unsafe { core::arch::x86_64::__cpuid(leaf) };
            let offset = i * 16;
            raw[offset..offset + 4].copy_from_slice(&res.eax.to_le_bytes());
            raw[offset + 4..offset + 8].copy_from_slice(&res.ebx.to_le_bytes());
            raw[offset + 8..offset + 12].copy_from_slice(&res.ecx.to_le_bytes());
            raw[offset + 12..offset + 16].copy_from_slice(&res.edx.to_le_bytes());
        }
        let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
        let cleaned = String::from_utf8_lossy(&raw[..end])
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        return (!cleaned.is_empty()).then_some(cleaned);
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        None
    }
}

pub(crate) fn architecture(name: Option<&str>) -> String {
    adapter_family(name.unwrap_or_default()).into()
}

// Keep this classifier in sync with larp-gpu's overlay/advisor.rs.
fn adapter_family(adapter: &str) -> &'static str {
    let lower = adapter.trim_end_matches('\0').to_ascii_lowercase();
    // Workstation model numbers overlap multiple GeForce generations.
    if lower.contains("rtx") {
        for word in lower.split_ascii_whitespace() {
            match word {
                "blackwell" => return "blackwell",
                "ada" => return "ada",
                "quadro" => return "turing",
                _ => {}
            }
        }
    }
    if let Some((_, suffix)) = lower.split_once("rx") {
        let model = suffix.trim_start().as_bytes();
        if model.iter().take_while(|b| b.is_ascii_digit()).count() == 4 {
            return match model[0] {
                b'6' => "rdna2",
                b'7' => "rdna3",
                b'9' => "rdna4",
                _ => "unknown",
            };
        }
    }
    let name = lower.replace(' ', "");
    // Bare 4-digit workstation models (RTX 4000 / RTX 5000 / RTX PRO 6000) without an
    // explicit generation word overlap consumer prefixes like "rtx40"/"rtx50".
    if [
        "rtx2000",
        "rtx3000",
        "rtx4000",
        "rtx5000",
        "rtx6000",
        "rtxpro2000",
        "rtxpro4000",
        "rtxpro5000",
        "rtxpro6000",
    ]
    .iter()
    .any(|ws| name.contains(ws))
    {
        return "unknown";
    }
    for (model, arch) in [
        ("titanrtx", "turing"),
        ("rtxa", "ampere"),
        ("rtx2050", "ampere"),
        ("rtx20", "turing"),
        ("gtx16", "turing"),
        ("rtx30", "ampere"),
        ("rtx40", "ada"),
        ("rtx50", "blackwell"),
        ("intel(r)arc", "arc"),
        ("intelarc", "arc"),
    ] {
        if name.contains(model) {
            return arch;
        }
    }
    "unknown"
}

#[derive(Clone, Debug, Default)]
pub struct GpuDriverInfo {
    pub gpu: String,
    pub vendor: u32,
    pub vram_bytes: u64,
    pub vram_budget_bytes: Option<u64>,
    /// Per-process local VRAM usage from DXGI (NOT system-wide usage).
    pub vram_current_usage_bytes: Option<u64>,
    pub driver_id: String,
    pub nvidia_driver: Option<(u32, u32)>,
    pub adapters: usize,
}

/// Extracts NVIDIA's user-mode driver version (`572.16`) from DXGI `a.b.c.d`.
pub fn nvidia_version(umd: u64) -> (u32, u32) {
    let c = ((umd >> 16) & 0xffff) as u32;
    let d = (umd & 0xffff) as u32;
    let joined = (c % 10) * 10000 + d;
    (joined / 100, joined % 100)
}

pub(crate) fn select_preferred_adapter_index(descs: &[(u32, u64, &str)]) -> Option<usize> {
    if descs.is_empty() {
        return None;
    }
    const ONE_GIB: u64 = 1024 * 1024 * 1024;
    const HALF_GIB: u64 = 512 * 1024 * 1024;
    descs
        .iter()
        .enumerate()
        .max_by_key(|(idx, (vendor, vram, name))| {
            let lower = name.trim_end_matches('\0').to_ascii_lowercase();
            let is_small_igpu = (*vram <= HALF_GIB)
                && ((*vendor == 0x8086
                    && (lower.contains("uhd")
                        || lower.contains("iris")
                        || lower.contains("hd graphics")))
                    || (*vendor == 0x1002 && lower.contains("radeon(tm) graphics")));
            let is_discrete = *vram > 0
                && !is_small_igpu
                && (matches!(*vendor, 0x10de | 0x1002)
                    || adapter_family(name) == "arc"
                    || *vram >= ONE_GIB);
            // Higher tier wins, then higher dedicated VRAM, then earlier DXGI index.
            (u8::from(is_discrete), *vram, usize::MAX - idx)
        })
        .map(|(idx, _)| idx)
}

#[cfg(windows)]
pub fn detect_gpu_driver() -> GpuDriverInfo {
    use windows::{
        Win32::Graphics::Dxgi::{
            CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
            DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter1,
            IDXGIAdapter3, IDXGIDevice, IDXGIFactory1, IDXGIFactory6,
        },
        core::Interface,
    };

    let mut info = GpuDriverInfo::default();
    unsafe {
        if let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() {
            let mut adapters: Vec<IDXGIAdapter1> = Vec::new();
            if let Ok(f6) = factory.cast::<IDXGIFactory6>() {
                let mut i = 0;
                while let Ok(a) = f6.EnumAdapterByGpuPreference::<IDXGIAdapter1>(
                    i,
                    DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
                ) {
                    adapters.push(a);
                    i += 1;
                }
            } else {
                let mut i = 0;
                while let Ok(a) = factory.EnumAdapters1(i) {
                    adapters.push(a);
                    i += 1;
                }
            }
            let hardware: Vec<_> = adapters
                .into_iter()
                .filter_map(|a| a.GetDesc1().ok().map(|d| (a, d)))
                .filter(|(_, d)| d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0)
                .filter(|(_, d)| {
                    d.DedicatedVideoMemory > 0 || matches!(d.VendorId, 0x10de | 0x1002 | 0x8086)
                })
                .collect();
            info.adapters = hardware.len();
            let descs: Vec<(u32, u64, String)> = hardware
                .iter()
                .map(|(_, d)| {
                    (
                        d.VendorId,
                        d.DedicatedVideoMemory as u64,
                        String::from_utf16_lossy(&d.Description)
                            .trim_end_matches('\0')
                            .trim()
                            .to_owned(),
                    )
                })
                .collect();
            let desc_refs: Vec<(u32, u64, &str)> = descs
                .iter()
                .map(|(v, m, n)| (*v, *m, n.as_str()))
                .collect();
            if let Some(best_idx) = select_preferred_adapter_index(&desc_refs) {
                let (adapter, desc) = &hardware[best_idx];
                info.gpu = String::from_utf16_lossy(&desc.Description)
                    .trim_end_matches('\0')
                    .trim()
                    .to_owned();
                info.vendor = desc.VendorId;
                info.vram_bytes = desc.DedicatedVideoMemory as u64;
                if let Ok(a3) = adapter.cast::<IDXGIAdapter3>() {
                    let mut mem = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
                    if a3
                        .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut mem)
                        .is_ok()
                    {
                        info.vram_budget_bytes = Some(mem.Budget);
                        info.vram_current_usage_bytes = Some(mem.CurrentUsage);
                    }
                }
                if let Ok(umd) = adapter.CheckInterfaceSupport(&IDXGIDevice::IID) {
                    let raw = umd as u64;
                    if desc.VendorId == 0x10de {
                        let (major, minor) = nvidia_version(raw);
                        info.nvidia_driver = Some((major, minor));
                        info.driver_id = format!("{major}.{minor:02}");
                    } else {
                        info.driver_id = format!("umd:{raw:016x}");
                    }
                }
            }
        }
    }
    info
}

#[cfg(not(windows))]
pub fn detect_gpu_driver() -> GpuDriverInfo {
    GpuDriverInfo::default()
}

#[cfg(target_os = "windows")]
fn detect_monitor_max_resolution() -> (Option<u32>, Option<u32>) {
    use windows::{
        core::{BOOL, PCWSTR},
        Win32::{
            Foundation::{LPARAM, RECT},
            Graphics::Gdi::{
                EnumDisplayMonitors, EnumDisplaySettingsW, GetMonitorInfoW, DEVMODEW,
                ENUM_CURRENT_SETTINGS, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
            },
        },
    };

    unsafe extern "system" fn callback(
        hmon: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        let best = unsafe { &mut *(data.0 as *mut Option<(u32, u32)>) };
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if unsafe { GetMonitorInfoW(hmon, &mut info as *mut MONITORINFOEXW as *mut MONITORINFO) }
            .as_bool()
        {
            let mut devmode = DEVMODEW {
                dmSize: std::mem::size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            if unsafe {
                EnumDisplaySettingsW(
                    PCWSTR(info.szDevice.as_ptr()),
                    ENUM_CURRENT_SETTINGS,
                    &mut devmode,
                )
            }
            .as_bool()
            {
                let w = devmode.dmPelsWidth;
                let h = devmode.dmPelsHeight;
                if w > 0 && h > 0 {
                    let pixels = u64::from(w) * u64::from(h);
                    let replace = best
                        .map_or(true, |(bw, bh)| pixels > u64::from(bw) * u64::from(bh));
                    if replace {
                        *best = Some((w, h));
                    }
                }
            }
        }
        BOOL(1)
    }

    let mut best: Option<(u32, u32)> = None;
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(callback),
            LPARAM(&mut best as *mut Option<(u32, u32)> as isize),
        );
    }
    match best {
        Some((w, h)) => (Some(w), Some(h)),
        None => (None, None),
    }
}

#[cfg(windows)]
pub fn detect() -> Hardware {
    use windows::{
        Wdk::System::SystemServices::RtlGetVersion,
        Win32::System::SystemInformation::OSVERSIONINFOW,
    };

    let gpu_info = detect_gpu_driver();
    let mut version = OSVERSIONINFOW {
        dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    let os = if unsafe { RtlGetVersion(&mut version) }.is_ok() {
        let name = if version.dwBuildNumber >= 22000 {
            "Windows 11"
        } else if version.dwBuildNumber >= 10240 {
            "Windows 10"
        } else {
            "Windows"
        };
        format!(
            "{name} · {}.{}.{}",
            version.dwMajorVersion, version.dwMinorVersion, version.dwBuildNumber
        )
    } else {
        "Windows".into()
    };
    let gpu = (!gpu_info.gpu.is_empty()).then_some(gpu_info.gpu);
    let arch = architecture(gpu.as_deref());
    let (monitor_max_width, monitor_max_height) = detect_monitor_max_resolution();
    Hardware {
        arch,
        gpu,
        vendor_id: (gpu_info.vendor != 0).then_some(gpu_info.vendor),
        vram_bytes: (gpu_info.vram_bytes > 0).then_some(gpu_info.vram_bytes),
        vram_budget_bytes: gpu_info.vram_budget_bytes,
        vram_current_usage_bytes: gpu_info.vram_current_usage_bytes,
        logical_cores: std::thread::available_parallelism().map_or(1, usize::from),
        cpu: detect_cpu_brand(),
        os,
        driver: (!gpu_info.driver_id.is_empty()).then_some(gpu_info.driver_id),
        monitor_max_width,
        monitor_max_height,
    }
}

#[cfg(not(windows))]
pub fn detect() -> Hardware {
    let gpu_info = detect_gpu_driver();
    let gpu = (!gpu_info.gpu.is_empty()).then_some(gpu_info.gpu);
    let arch = architecture(gpu.as_deref());
    Hardware {
        arch,
        gpu,
        vendor_id: (gpu_info.vendor != 0).then_some(gpu_info.vendor),
        vram_bytes: (gpu_info.vram_bytes > 0).then_some(gpu_info.vram_bytes),
        vram_budget_bytes: gpu_info.vram_budget_bytes,
        vram_current_usage_bytes: gpu_info.vram_current_usage_bytes,
        logical_cores: std::thread::available_parallelism().map_or(1, usize::from),
        cpu: detect_cpu_brand(),
        os: std::env::consts::OS.to_owned(),
        driver: (!gpu_info.driver_id.is_empty()).then_some(gpu_info.driver_id),
        monitor_max_width: None,
        monitor_max_height: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adapter_names_identify_only_known_families() {
        for (name, arch) in [
            ("GeForce RTX 2080 Ti", "turing"),
            ("card0 NVIDIA GeForce RTX 3070 Laptop GPU", "ampere"),
            ("rtx4060ti", "ada"),
            ("NVIDIA GeForce RTX 5090 D", "blackwell"),
            ("AMD Radeon RX 6700 XT", "rdna2"),
            ("Radeon RX 7900XTX", "rdna3"),
            ("RX 9070 XT", "rdna4"),
            ("Intel(R) Arc(TM) A770 Graphics", "arc"),
            ("Intel Arc B580", "arc"),
            ("Intel UHD Graphics", "unknown"),
            ("GeForce GTX 1660 SUPER", "turing"),
            ("NVIDIA TITAN RTX", "turing"),
            ("Quadro RTX 5000", "turing"),
            ("RTX 2050", "ampere"),
            ("RTX A4000", "ampere"),
            ("RTX A5000", "ampere"),
            ("RTX A6000", "ampere"),
            ("RTX 2000 Ada", "ada"),
            ("NVIDIA RTX 5000 Ada Generation", "ada"),
            (
                "NVIDIA RTX PRO 6000 Blackwell Workstation Edition",
                "blackwell",
            ),
            ("AMD Radeon RX 640", "unknown"),
            ("Radeon RX 640 4GB", "unknown"),
            ("Radeon RX 790", "unknown"),
            ("Radeon RX7900XTX", "rdna3"),
            ("AMD Radeon RX 67000", "unknown"),
            ("AMD Radeon RX 580", "unknown"),
            ("Microsoft Basic Display Adapter", "unknown"),
        ] {
            assert_eq!(architecture(Some(name)), arch, "{name}");
        }
        assert_eq!(architecture(None), "unknown");
    }

    #[test]
    fn neural_rendering_receives_the_adapter_name_and_pci_vendor_even_without_a_driver_version() {
        for (name, vendor) in [
            (Some("NVIDIA GeForce RTX 5080"), Some(0x10de)),
            (Some("AMD Radeon RX 7900 XTX"), Some(0x1002)),
            (None, None),
        ] {
            let hardware = Hardware {
                arch: architecture(name),
                gpu: name.map(str::to_owned),
                vendor_id: vendor,
                vram_bytes: None,
                vram_budget_bytes: None,
                vram_current_usage_bytes: None,
                logical_cores: 8,
                cpu: Some("AMD Ryzen 7 7800X3D".to_owned()),
                os: "Windows".to_owned(),
                driver: None,
                monitor_max_width: None,
                monitor_max_height: None,
            };
            let json = serde_json::to_value(hardware).unwrap();
            assert_eq!(json["gpu"].as_str(), name);
            assert_eq!(json["arch"], architecture(name));
            assert_eq!(json["vendorId"].as_u64(), vendor.map(u64::from));
        }
    }

    #[test]
    fn hardware_serializes_monitor_max_resolution_camel_case() {
        let hardware = Hardware {
            arch: "ada".to_owned(),
            gpu: Some("NVIDIA GeForce RTX 4070".to_owned()),
            vendor_id: Some(0x10de),
            vram_bytes: Some(12 * 1024 * 1024 * 1024),
            vram_budget_bytes: None,
            vram_current_usage_bytes: None,
            logical_cores: 16,
            cpu: Some("AMD Ryzen 7 7800X3D".to_owned()),
            os: "Windows 11".to_owned(),
            driver: Some("572.16".to_owned()),
            monitor_max_width: Some(2560),
            monitor_max_height: Some(1440),
        };
        let json = serde_json::to_value(hardware).unwrap();
        assert_eq!(json["monitorMaxWidth"], 2560);
        assert_eq!(json["monitorMaxHeight"], 1440);
    }
}
