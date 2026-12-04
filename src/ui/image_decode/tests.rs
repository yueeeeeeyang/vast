use super::*;
use image::{DynamicImage, Rgb, RgbImage};

fn raster(format: ImageFormat) -> Vec<u8> {
    let mut result = Cursor::new(Vec::new());
    let image = RgbImage::from_pixel(3, 2, Rgb([255, 0, 0]));
    DynamicImage::ImageRgb8(image)
        .write_to(&mut result, format)
        .unwrap();
    result.into_inner()
}

#[test]
fn supported_rasters_check_the_canvas_before_decoding_pixels() {
    let active = AtomicBool::new(false);
    for format in [
        ImageFormat::Png,
        ImageFormat::Jpeg,
        ImageFormat::Gif,
        ImageFormat::WebP,
    ] {
        let bytes = raster(format);
        let image = ImageSource::Remote
            .decode_with_limit(&bytes, &active, 6)
            .unwrap();
        assert_eq!(image.size, [3, 2]);
        assert!(
            image
                .pixels
                .iter()
                .all(|pixel| pixel.r() > 245 && pixel.g() < 10)
        );
        assert_eq!(
            ImageSource::Remote
                .decode_with_limit(&bytes, &active, 5)
                .unwrap_err(),
            PIXEL_LIMIT
        );
    }
    let photo = (6000, 4000);
    assert_eq!(
        check_pixels(photo.0, photo.1, 1, ImageSource::File.pixel_limit()),
        Ok(24_000_000)
    );
    assert_eq!(
        check_pixels(photo.0, photo.1, 1, ImageSource::Remote.pixel_limit()).unwrap_err(),
        PIXEL_LIMIT
    );
    assert_eq!(
        check_pixels(8001, 4000, 1, ImageSource::File.pixel_limit()).unwrap_err(),
        PIXEL_LIMIT
    );
    assert_eq!(
        check_pixels(4000, 4000, 1, REMOTE_MAX_PIXELS),
        Ok(REMOTE_MAX_PIXELS)
    );
    assert_eq!(
        check_pixels(4001, 4000, 1, REMOTE_MAX_PIXELS).unwrap_err(),
        PIXEL_LIMIT
    );
}

#[test]
fn extra_raster_formats_only_accept_file_previews() {
    let active = AtomicBool::new(false);
    for format in [ImageFormat::Bmp, ImageFormat::Ico, ImageFormat::Tiff] {
        let mut bytes = Cursor::new(Vec::new());
        DynamicImage::new_rgba8(3, 2)
            .write_to(&mut bytes, format)
            .unwrap();
        let bytes = bytes.into_inner();
        assert!(ImageSource::Remote.decode(&bytes, &active).is_err());
        assert!(
            ImageSource::File
                .decode_with_limit(&bytes, &active, 6)
                .is_ok()
        );
        assert_eq!(
            ImageSource::File
                .decode_with_limit(&bytes, &active, 5)
                .unwrap_err(),
            PIXEL_LIMIT
        );
    }
}

#[test]
fn small_gif_subframes_count_as_full_composited_canvases() {
    let mut bytes = Vec::new();
    {
        let mut encoder = gif::Encoder::new(&mut bytes, 3, 2, &[0, 0, 0, 255, 0, 0]).unwrap();
        let frame = gif::Frame {
            width: 1,
            height: 1,
            buffer: std::borrow::Cow::Borrowed(&[1]),
            ..Default::default()
        };
        encoder.write_frame(&frame).unwrap();
        encoder.write_frame(&frame).unwrap();
    }
    let active = AtomicBool::new(false);
    assert_eq!(
        ImageSource::File
            .decode_with_limit(&bytes, &active, 6)
            .unwrap()
            .size,
        [3, 2]
    );
    assert_eq!(
        ImageSource::File
            .decode_with_limit(&bytes, &active, 5)
            .unwrap_err(),
        PIXEL_LIMIT
    );
    assert_eq!(
        ImageSource::Remote
            .decode_with_limit(&bytes, &active, 12)
            .unwrap()
            .size,
        [3, 2]
    );
    assert_eq!(
        ImageSource::Remote
            .decode_with_limit(&bytes, &active, 11)
            .unwrap_err(),
        PIXEL_LIMIT
    );
}

#[test]
fn apng_counts_actual_frames_and_the_separate_default_image() {
    for separate in [false, true] {
        let mut bytes = Vec::new();
        let count = 2 + u64::from(separate);
        let mut encoder = png::Encoder::new(&mut bytes, 3, 2);
        encoder.set_color(png::ColorType::Grayscale);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_animated(2, 0).unwrap();
        encoder.set_sep_def_img(separate).unwrap();
        let mut writer = encoder.write_header().unwrap();
        for brightness in 0..count {
            writer.write_image_data(&[brightness as u8; 6]).unwrap();
        }
        writer.finish().unwrap();
        let active = AtomicBool::new(false);
        assert_eq!(
            ImageSource::File
                .decode_with_limit(&bytes, &active, 6)
                .unwrap()
                .size,
            [3, 2]
        );
        assert_eq!(
            ImageSource::File
                .decode_with_limit(&bytes, &active, 5)
                .unwrap_err(),
            PIXEL_LIMIT
        );
        assert_eq!(
            ImageSource::Remote
                .decode_with_limit(&bytes, &active, count * 6)
                .unwrap()
                .size,
            [3, 2]
        );
        assert_eq!(
            ImageSource::Remote
                .decode_with_limit(&bytes, &active, count * 6 - 1)
                .unwrap_err(),
            PIXEL_LIMIT
        );
        let at = bytes.windows(4).position(|tag| tag == b"acTL").unwrap();
        bytes[at + 4..at + 8].copy_from_slice(&1u32.to_be_bytes());
        assert_eq!(
            check_png(&bytes, &active, REMOTE_MAX_PIXELS, ImageSource::Remote).unwrap_err(),
            INVALID_IMAGE
        );
    }
}

fn riff_chunk(target: &mut Vec<u8>, kind: &[u8; 4], payload: &[u8]) {
    target.extend(kind);
    target.extend((payload.len() as u32).to_le_bytes());
    target.extend(payload);
    if !payload.len().is_multiple_of(2) {
        target.push(0);
    }
}

#[test]
fn animated_webp_uses_all_frame_headers_for_the_budget() {
    let single = raster(ImageFormat::WebP);
    let mut webp = b"WEBP".to_vec();
    riff_chunk(&mut webp, b"VP8X", &[2, 0, 0, 0, 2, 0, 0, 1, 0, 0]);
    riff_chunk(&mut webp, b"ANIM", &[0; 6]);
    let mut frame = vec![0; 16];
    frame[6] = 2;
    frame[9] = 1;
    frame.extend(&single[12..]);
    riff_chunk(&mut webp, b"ANMF", &frame);
    riff_chunk(&mut webp, b"ANMF", &frame);
    let mut bytes = Vec::new();
    riff_chunk(&mut bytes, b"RIFF", &webp);
    let active = AtomicBool::new(false);
    assert_eq!(
        ImageSource::File
            .decode_with_limit(&bytes, &active, 6)
            .unwrap()
            .size,
        [3, 2]
    );
    assert_eq!(
        ImageSource::File
            .decode_with_limit(&bytes, &active, 5)
            .unwrap_err(),
        PIXEL_LIMIT
    );
    assert_eq!(
        ImageSource::Remote
            .decode_with_limit(&bytes, &active, 12)
            .unwrap()
            .size,
        [3, 2]
    );
    assert_eq!(
        ImageSource::Remote
            .decode_with_limit(&bytes, &active, 11)
            .unwrap_err(),
        PIXEL_LIMIT
    );
}

#[test]
fn svg_uses_resolved_raster_dimensions_and_never_resolves_external_or_embedded_images() {
    let active = AtomicBool::new(false);
    let square = br#"<svg xmlns="http://www.w3.org/2000/svg" width="1in" height="1in"><rect x="0" y="0" width="96" height="96" fill="red"/></svg>"#;
    let image = ImageSource::Remote
        .decode_with_limit(square, &active, 96 * 96)
        .unwrap();
    assert_eq!(image.size, [96, 96]);
    assert_eq!(image.pixels[0], eframe::egui::Color32::RED);
    assert_eq!(
        ImageSource::Remote
            .decode_with_limit(square, &active, 96 * 96 - 1)
            .unwrap_err(),
        PIXEL_LIMIT
    );
    for resource in [
        "relative.png",
        "https://example.invalid/photo.png",
        "data:image/png;base64,AA==",
    ] {
        let source = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="2" height="2"><image href="{resource}" width="2" height="2"/></svg>"#
        );
        assert!(
            ImageSource::Remote
                .decode(source.as_bytes(), &active)
                .unwrap_err()
                .contains("资源")
        );
    }
    let layered = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><g opacity="0.5"><rect width="5" height="5"/><circle r="2"/></g></svg>"#;
    assert_eq!(
        ImageSource::Remote
            .decode_with_limit(layered, &active, 100)
            .unwrap_err(),
        PIXEL_LIMIT
    );
    assert_eq!(
        ImageSource::Remote.decode(layered, &active).unwrap().size,
        [10, 10]
    );
}

#[test]
fn unsupported_corrupt_and_cancelled_images_return_errors() {
    assert!(
        ImageSource::Remote
            .decode(b"unrecognized", &AtomicBool::new(false))
            .is_err()
    );
    assert!(
        ImageSource::Remote
            .decode(b"GIF89a", &AtomicBool::new(false))
            .is_err()
    );
    assert!(
        ImageSource::Remote
            .decode(b"<html/>", &AtomicBool::new(false))
            .is_err()
    );
    assert!(
        ImageSource::Remote
            .decode(&raster(ImageFormat::Png), &AtomicBool::new(true))
            .unwrap_err()
            .contains("取消")
    );
}

#[test]
fn svg_keeps_bounded_geometry_effects_and_measures_transformed_pattern_tiles() {
    let active = AtomicBool::new(false);
    let effects = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">
        <defs>
        <linearGradient id="g"><stop offset="0" stop-color="white"/><stop offset="1" stop-color="white"/></linearGradient>
        <pattern id="p" width="2" height="2" patternUnits="userSpaceOnUse"><rect width="2" height="2" fill="url(#g)"/></pattern>
        <clipPath id="c"><rect width="16" height="16"/></clipPath>
        <mask id="m"><rect width="16" height="16" fill="white"/></mask></defs>
        <rect width="16" height="16" mask="url(#m)" clip-path="url(#c)" fill="url(#p)"/>
        </svg>"##;
    let image = ImageSource::Remote.decode(effects, &active).unwrap();
    assert_eq!(image.pixels[8 * 16 + 8], eframe::egui::Color32::WHITE);
    let tile = br##"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4"><defs>
        <pattern id="p" patternUnits="userSpaceOnUse" width="2" height="2" patternTransform="scale(2)">
        <rect width="2" height="2"/></pattern></defs><rect width="4" height="4" fill="url(#p)"/></svg>"##;
    assert_eq!(
        ImageSource::Remote
            .decode_with_limit(tile, &active, 32)
            .unwrap()
            .size,
        [4, 4]
    );
    assert_eq!(
        ImageSource::Remote
            .decode_with_limit(tile, &active, 31)
            .unwrap_err(),
        PIXEL_LIMIT
    );
    let filter = br##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><defs><filter id="b">
        <feGaussianBlur stdDeviation="1"/></filter></defs><rect width="8" height="8" filter="url(#b)"/></svg>"##;
    assert!(
        ImageSource::Remote
            .decode(filter, &active)
            .unwrap_err()
            .contains("效果")
    );
}
