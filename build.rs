fn main() {
    println!("cargo:rerun-if-changed=macos/launcher.m");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        cc::Build::new()
            .env("MACOSX_DEPLOYMENT_TARGET", "11.0")
            .file("macos/launcher.m")
            .flag("-fobjc-arc")
            .warnings_into_errors(true)
            .compile("vast_documents");
        println!("cargo:rustc-link-lib=framework=AppKit");
    }
}
