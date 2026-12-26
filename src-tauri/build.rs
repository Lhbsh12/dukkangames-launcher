const WINDOWS_MANIFEST: &str = r#"<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency>
    <dependentAssembly>
      <assemblyIdentity
        type="win32"
        name="Microsoft.Windows.Common-Controls"
        version="6.0.0.0"
        processorArchitecture="*"
        publicKeyToken="6595b64144ccf1df"
        language="*"
      />
    </dependentAssembly>
  </dependency>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2, PerMonitor</dpiAwareness>
    </windowsSettings>
  </application>
</assembly>"#;

fn main() {
    println!("cargo:rerun-if-changed=icons/icon.ico");
    println!("cargo:rerun-if-changed=keys/dukkan-port-release.pub");
    println!("cargo:rerun-if-changed=keys/manifest-signing.pub");
    println!("cargo:rerun-if-env-changed=DUKKAN_SETUP_API_BASE");
    println!("cargo:rerun-if-env-changed=DUKKAN_ALLOW_NON_MSVC");
    println!("cargo:rerun-if-env-changed=DUKKAN_SHADER_ABI_SIG");

    // Guard against shipping a MinGW/gnullvm release binary: webview2-com-sys only links
    // WebView2LoaderStatic.lib statically under MSVC, falling back to an external
    // WebView2Loader.dll under GNU/gnullvm which fails on customer PCs.
    let profile = std::env::var("PROFILE").unwrap_or_default();
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let allow_non_msvc = std::env::var("DUKKAN_ALLOW_NON_MSVC").ok().as_deref() == Some("1");
    if profile == "release" && target_os == "windows" && target_env != "msvc" && !allow_non_msvc {
        panic!(
            "Release builds of DukkanGamesLauncher.exe must target x86_64-pc-windows-msvc \
             so WebView2Loader is statically linked (detected target_env={target_env:?}). \
             Build via GitHub Actions windows-latest or MSVC toolchain."
        );
    }

    let api_base = std::env::var("DUKKAN_SETUP_API_BASE")
        .ok()
        .map(|v| v.trim().trim_end_matches('/').to_owned())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "https://dukkangames.com".to_owned());
    let pkg_version = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "3.1.0".to_owned());
    println!("cargo:rustc-env=DUKKAN_SETUP_API_BASE={api_base}");
    println!("cargo:rustc-env=DUKKAN_PORT_APP_VERSION={pkg_version}");
    println!("cargo:rustc-env=DUKKAN_PORT_UPDATE_REPO=Lhbsh12/dukkangames-launcher");
    println!("cargo:rustc-env=DUKKAN_PORT_BUILD_ID=v{pkg_version}");
    let shader_abi_sig = std::env::var("DUKKAN_SHADER_ABI_SIG")
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| {
            "c84b03fa12f22039cf3548ebeff094e63cb9a5071ea911decd95efe0b5ba816b".to_owned()
        });
    println!("cargo:rustc-env=DUKKAN_SHADER_ABI_SIG={shader_abi_sig}");
    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    std::fs::write(
        out_dir.join("shipped_shaders.rs"),
        "pub(crate) const SHIPPED_SHADERS: &[&str] = &[];\npub(crate) const RELEASE_SHADERS: &[&str] = &[];\n",
    )
    .expect("failed to write shipped_shaders.rs");
    let windows = tauri_build::WindowsAttributes::new().app_manifest(WINDOWS_MANIFEST);
    tauri_build::try_build(tauri_build::Attributes::new().windows_attributes(windows))
        .expect("failed to run tauri-build");
}
