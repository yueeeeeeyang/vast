use super::*;
use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use std::io::Cursor;

fn raster(width: u32, height: u32, format: ImageFormat) -> Vec<u8> {
    let image = RgbaImage::from_pixel(width, height, Rgba([210, 32, 16, 255]));
    let mut out = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(image)
        .write_to(&mut out, format)
        .unwrap();
    out.into_inner()
}

#[test]
fn selected_formats_decode_real_pixels_and_preserve_svg_alpha() {
    let cancelled = AtomicBool::new(false);
    for (extension, format) in [
        ("png", ImageFormat::Png),
        ("jpg", ImageFormat::Jpeg),
        ("gif", ImageFormat::Gif),
        ("bmp", ImageFormat::Bmp),
        ("jpeg", ImageFormat::Jpeg),
        ("webp", ImageFormat::WebP),
        ("ico", ImageFormat::Ico),
        ("tiff", ImageFormat::Tiff),
    ] {
        assert!(supports_extension(extension));
        let bytes = raster(3, 2, format);
        let ImagePreview::Decoded(image) = ImagePreview::decode(&bytes, &cancelled, 16).unwrap()
        else {
            panic!("应先产生解码像素")
        };
        assert_eq!(image.size, [3, 2]);
        assert!(
            image
                .pixels
                .iter()
                .all(|p| p.r() > 200 && p.g() < 45 && p.b() < 25)
        );
    }
    for extension in ["apng", "jfif", "svg", "tif"] {
        assert!(supports_extension(extension));
    }
    assert!(!supports_extension("txt"));
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="3" height="2"><rect width="1" height="1" fill="red"/></svg>"#;
    let ImagePreview::Decoded(image) = ImagePreview::decode(svg, &cancelled, 16).unwrap() else {
        panic!("应产生 SVG 像素")
    };
    assert_eq!(image.pixels[0], Color32::RED);
    assert_eq!(image.pixels[5], Color32::TRANSPARENT);
    let text_svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><text y="12">A</text></svg>"#;
    assert!(
        ImagePreview::decode(text_svg, &cancelled, 16)
            .err()
            .unwrap()
            .contains("文字")
    );
}

#[test]
fn camera_orientation_is_applied_before_fitting_the_photo() {
    let jpeg = raster(3, 2, ImageFormat::Jpeg);
    // EXIF 的方向 6 表示顺时针旋转 90 度，显示时宽高应交换。
    let exif = b"Exif\0\0II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
    let mut photo = jpeg[..2].to_vec();
    photo.extend([0xff, 0xe1]);
    photo.extend(((exif.len() + 2) as u16).to_be_bytes());
    photo.extend(exif);
    photo.extend(&jpeg[2..]);
    let ImagePreview::Decoded(image) =
        ImagePreview::decode(&photo, &AtomicBool::new(false), 16).unwrap()
    else {
        panic!("应产生旋转后的像素");
    };
    assert_eq!(image.size, [2, 3]);
}

#[test]
fn thumbnails_keep_original_dimensions_and_fit_non_square_texture_limits() {
    let cancelled = AtomicBool::new(false);
    for (original, texture) in [([9, 3], [4, 1]), ([1, 15], [1, 4]), ([4, 2], [4, 2])] {
        let bytes = raster(original[0], original[1], ImageFormat::Png);
        let ImagePreview::Decoded(image) = ImagePreview::decode(&bytes, &cancelled, 4).unwrap()
        else {
            panic!("应先产生缩略图")
        };
        assert_eq!(image.size, texture);
        assert_eq!(
            image.source_size,
            egui::vec2(original[0] as f32, original[1] as f32)
        );
    }
}

#[test]
fn corrupt_cancelled_and_oversized_files_have_visible_errors() {
    let active = AtomicBool::new(false);
    assert!(ImagePreview::decode(b"GIF89a", &active, 128).is_err());
    assert!(
        ImagePreview::decode(b"GIF89a", &AtomicBool::new(true), 128)
            .err()
            .unwrap()
            .contains("取消")
    );
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="8001" height="4000"/>"#;
    assert!(
        ImagePreview::decode(svg, &active, 64)
            .err()
            .unwrap()
            .contains("像素")
    );
    assert!(
        ImagePreview::decode(svg, &active, 0)
            .err()
            .unwrap()
            .contains("显卡")
    );
}

#[test]
fn resized_pane_centers_image_without_reuploading_texture() {
    let ctx = egui::Context::default();
    let mut preview = ImagePreview::decode(
        &raster(100, 50, ImageFormat::Png),
        &AtomicBool::new(false),
        64,
    )
    .unwrap();
    for (index, size) in [egui::vec2(200.0, 150.0), egui::vec2(50.0, 40.0)]
        .into_iter()
        .enumerate()
    {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, size);
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| preview.show(ui));
            },
        );
        let ImagePreview::Uploaded { texture, .. } = &preview else {
            panic!("应完成纹理上传")
        };
        assert_eq!(
            output
                .textures_delta
                .set
                .iter()
                .any(|(id, _)| *id == texture.id()),
            index == 0
        );
        let rect = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Mesh(mesh) if mesh.texture_id == texture.id() => {
                    Some(mesh.calc_bounds())
                }
                _ => None,
            })
            .expect("应在窗格内绘制图片");
        assert_eq!(rect.center(), screen.center());
        assert_eq!(rect.width(), size.x.min(100.0));
        assert_eq!(rect.height() * 2.0, rect.width());
    }
}
