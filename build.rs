fn main() {
    // Embed the app icon and metadata into the Windows executable so Explorer
    // and the taskbar show a real icon instead of a blank/default one.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winres::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("FileDescription", "ChromiumMemGuard");
        res.set("ProductName", "ChromiumMemGuard");
        res.compile().expect("embed icon resource");
    }
}
