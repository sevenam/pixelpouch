//! Puts the icon, name and version into the Windows executable, and lets the
//! macOS one start without the newest frameworks.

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
            .set("ProductName", pixelpouch_core::APP_NAME)
            // What Task Manager and the firewall call the program.
            .set("FileDescription", pixelpouch_core::APP_NAME)
            .compile()?;
    }
    Ok(())
}
