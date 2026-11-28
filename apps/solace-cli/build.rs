//! Embed the application icon into the Windows executable.

fn main() {
    println!("cargo:rerun-if-changed=../../assets/icon.ico");
    #[cfg(windows)]
    {
        if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
            let mut res = winresource::WindowsResource::new();
            res.set_icon("../../assets/icon.ico")
                .set("FileDescription", "Solace Client CLI")
                .set("ProductName", "Solace Client");
            if let Err(e) = res.compile() {
                println!("cargo:warning=executable icon not embedded: {e}");
            }
        }
    }
}
