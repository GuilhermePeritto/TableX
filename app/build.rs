//! Windows: embeds the icon and version info in tablex.exe (Explorer,
//! taskbar, Alt+Tab). macOS gets its icon from the .app bundle.

fn main() {
    println!("cargo:rerun-if-changed=assets/icon/TableX.ico");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon/TableX.ico");
        res.set("ProductName", "TableX");
        res.set("FileDescription", "TableX");
        res.compile().expect("Windows resources (icon)");
    }
}
