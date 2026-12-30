//! Puts the icon, name, version and manifest into the Windows executable, and
//! lets the macOS one start without the newest frameworks.

/// Without this, Windows gives a program sizes and positions as if every
/// monitor was at 100 %, and captures would be cut off. The app needs none, as
/// its window library asks for the same when it starts.
const MANIFEST: &str = r#"
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    </windowsSettings>
  </application>
</assembly>
"#;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    const ICON: &str = "../../assets/icon/icon.ico";
    println!("cargo::rerun-if-changed={ICON}");
    println!("cargo::rerun-if-changed=build.rs");
    let system = std::env::var("CARGO_CFG_TARGET_OS")?;
    if system == "macos" {
        // It came with macOS 12.3; `pixelpouch-record` does without before.
        println!("cargo::rustc-link-arg-bins=-Wl,-weak_framework,ScreenCaptureKit");
    }
    if system == "windows" {
        winresource::WindowsResource::new()
            .set_icon(ICON)
            .set_manifest(MANIFEST)
            .set("ProductName", pixelpouch_core::APP_NAME)
            .set("FileDescription", "PixelPouch for the terminal")
            .compile()?;
    }
    Ok(())
}
