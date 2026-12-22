//! Check the runtime's CPU baseline before executing it.
//! Custom builds may target a different baseline.
use std::io::{self, Read};
use std::path::Path;

const V3_MARKERS: [&[u8]; 2] = [b"DUKKAN-PORT-CPU:x86-64-v3;", b"VODKA-CPU:x86-64-v3;"];
const MAX_MARKER_LEN: usize = 30; // max("DUKKAN-PORT-CPU:x86-64-v3;".len(), "VODKA-CPU:x86-64-v3;".len())

#[cfg(target_arch = "x86_64")]
fn unavailable() -> Vec<&'static str> {
    // Matches rustc --print cfg -C target-cpu=x86-64-v3 over the x64 baseline.
    // Rust checks usable AVX state, including operating system support.
    macro_rules! detect {
        ($($feature:tt),+) => {
            [$(($feature, std::is_x86_feature_detected!($feature))),+]
        };
    }
    detect!(
        "avx2",
        "avx",
        "bmi1",
        "bmi2",
        "f16c",
        "fma",
        "lzcnt",
        "movbe",
        "xsave",
        "sse3",
        "ssse3",
        "sse4.1",
        "sse4.2",
        "popcnt",
        "cmpxchg16b"
    )
    .into_iter()
    .filter_map(|(name, present)| (!present).then_some(name))
    .collect()
}

#[cfg(not(target_arch = "x86_64"))]
fn unavailable() -> Vec<&'static str> {
    Vec::new()
}

fn marked_v3(mut reader: impl Read) -> io::Result<bool> {
    // Keep the tail of every read so even a split marker can be recognized.
    let mut buf = vec![0; 64 * 1024];
    let mut carry = 0;
    loop {
        let n = reader.read(&mut buf[carry..])?;
        if n == 0 {
            return Ok(false);
        }
        let end = carry + n;
        for marker in V3_MARKERS {
            if buf[..end].windows(marker.len()).any(|bytes| bytes == marker) {
                return Ok(true);
            }
        }
        carry = end.min(MAX_MARKER_LEN - 1);
        buf.copy_within(end - carry..end, 0);
    }
}

fn check(missing: &[&str], inspect: impl FnOnce() -> io::Result<bool>) -> Option<String> {
    // Skip disk access on supported CPUs so unreadable paths surface normally.
    if missing.is_empty() || !inspect().unwrap_or(false) {
        return None;
    }
    Some(format!(
        "This build needs an x86-64-v3 (AVX2) CPU. Unavailable features: {}.",
        missing.join(", ").to_ascii_uppercase()
    ))
}

pub fn incompatibility(exe: &Path) -> Option<String> {
    check(&unavailable(), || marked_v3(std::fs::File::open(exe)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_cpu_only_blocks_identified_v3_runners() {
        for marker in V3_MARKERS {
            assert_eq!(
                check(&["avx2", "bmi1"], || marked_v3(marker)).as_deref(),
                Some("This build needs an x86-64-v3 (AVX2) CPU. Unavailable features: AVX2, BMI1.")
            );
        }
        assert!(check(&["bmi2"], || marked_v3(&b"DUKKAN-PORT-CPU:x86-64-v2;"[..])).is_none());
        assert!(check(&["avx2"], || Err(io::ErrorKind::PermissionDenied.into())).is_none());
        assert!(check(&[], || panic!("checked a supported CPU")).is_none());
    }

    #[test]
    fn recognizes_markers_crossing_a_read_boundary() {
        for marker in V3_MARKERS {
            let mut bytes = vec![0; 64 * 1024 - 6];
            bytes.extend_from_slice(marker);
            assert!(marked_v3(bytes.as_slice()).unwrap());
            bytes.pop();
            assert!(!marked_v3(bytes.as_slice()).unwrap());
        }
    }
}
