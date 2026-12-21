fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android") {
        // Also support 16 KiB pages when building with an older Android NDK.
        println!("cargo:rustc-link-arg-cdylib=-Wl,-z,max-page-size=16384");
    }
    println!("cargo:rustc-check-cfg=cfg(bundled_page)");
    println!("cargo:rerun-if-changed=../dist");
    if std::path::Path::new("../dist/remote/mobile.html").is_file() {
        println!("cargo:rustc-cfg=bundled_page");
    }
    tauri_build::build()
}
