fn main() {
    // Embed the app icon and metadata into the Windows executable so Explorer
    // and the taskbar show a real icon instead of a blank/default one.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winres::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("FileDescription", "ChromiumMemGuard");
        res.set("ProductName", "ChromiumMemGuard");
        res.compile().expect("embed icon resource");

        // winres emits `cargo:rustc-link-lib=static=resource`. A static library
        // member with no exported symbols is dropped by GNU linkers, so the
        // .rsrc section (icon + version info) never reaches the exe. Linking
        // the object directly forces it in. rust-lld also handles the
        // non-ASCII project path, unlike MinGW ld.
        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu") {
            let out_dir = std::env::var("OUT_DIR").expect("OUT_DIR");
            let resource_obj = std::path::Path::new(&out_dir).join("resource.o");
            println!("cargo:rustc-link-arg={}", resource_obj.display());
        }
    }
}
