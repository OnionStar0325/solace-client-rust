//! Embed the application icon into the Windows executable (Explorer,
//! taskbar, Alt+Tab). Other platforms set the window icon at runtime.

fn main() {
    println!("cargo:rerun-if-changed=../../assets/icon.ico");
    #[cfg(windows)]
    {
        if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
            let mut res = winresource::WindowsResource::new();
            res.set_icon("../../assets/icon.ico")
                .set("FileDescription", "Solace Client")
                .set("ProductName", "Solace Client");
            // A missing resource compiler must not break the build: only the
            // Explorer icon is lost, the window icon is set at runtime.
            if let Err(e) = res.compile() {
                println!("cargo:warning=executable icon not embedded: {e}");
            }
        }
    }
}
