//! Puts the icon, name and version into the Windows executable.

fn main() -> Result<(), Box<dyn std::error::Error>> {
    const ICON: &str = "../../assets/icon/icon.ico";
    println!("cargo::rerun-if-changed={ICON}");
    println!("cargo::rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        winresource::WindowsResource::new()
            .set_icon(ICON)
            .set("ProductName", pixelpouch_core::APP_NAME)
            // What Task Manager and the firewall call the program.
            .set("FileDescription", pixelpouch_core::APP_NAME)
            .compile()?;
    }
    Ok(())
}
