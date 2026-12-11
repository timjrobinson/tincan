fn main() {
    // Android 15 phones can run with 16 KB memory pages and warn about a library whose
    // segments are aligned for 4 KB. NDK 28 links this way by default; 27 has to be told.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android") {
        println!("cargo:rustc-link-arg=-Wl,-z,max-page-size=16384");
    }
    tauri_build::build()
}
