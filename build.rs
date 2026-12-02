use std::{env, path::Path};

/// 只增加透明留白，让 512 像素原稿的电脑轮廓在 Dock 中与相邻图标等高并居中。
fn write_dock_icon(output_dir: &Path) {
    const ARTWORK_SIDE: u32 = 512;
    const CANVAS_SIDE: u32 = 544;
    const ARTWORK_ORIGIN: (i64, i64) = (17, 11);
    let source = image::open("assets/vast.png")
        .expect("无法读取 Vast 图标")
        .into_rgba8();
    assert_eq!(
        source.dimensions(),
        (ARTWORK_SIDE, ARTWORK_SIDE),
        "Vast 图标原稿尺寸已改变，请核对 Dock 留白"
    );
    let mut canvas = image::RgbaImage::new(CANVAS_SIDE, CANVAS_SIDE);
    // 可见轮廓的中心在原稿的 (255.5, 260.5)，需把它对齐到画布中心 (272, 272)。
    image::imageops::replace(&mut canvas, &source, ARTWORK_ORIGIN.0, ARTWORK_ORIGIN.1);
    canvas
        .save(output_dir.join("vast-dock.png"))
        .expect("无法写入 Vast Dock 图标");
}

fn main() {
    println!("cargo:rerun-if-changed=macos/launcher.m");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rerun-if-changed=assets/vast.png");
        let output_dir = env::var_os("OUT_DIR").expect("Cargo 未提供构建输出目录");
        write_dock_icon(Path::new(&output_dir));
        cc::Build::new()
            .env("MACOSX_DEPLOYMENT_TARGET", "11.0")
            .file("macos/launcher.m")
            .flag("-fobjc-arc")
            .warnings_into_errors(true)
            .compile("vast_documents");
        println!("cargo:rustc-link-lib=framework=AppKit");
    }
}
