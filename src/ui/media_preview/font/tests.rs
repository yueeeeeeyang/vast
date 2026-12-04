use super::*;

const LATIN: &[u8] = include_bytes!("../../../../assets/fonts/JetBrainsMono-Regular.ttf");
const SYMBOLS: &[u8] = include_bytes!("../../../../assets/fonts/Seti.ttf");

#[test]
fn latin_and_private_use_fonts_show_their_own_ink() {
    let latin = FontPreview::decode(LATIN, &AtomicBool::default()).unwrap();
    assert!(latin.name.contains("JetBrains Mono"), "{}", latin.name);
    assert!(latin.collection_size.is_none());
    let symbols = FontPreview::decode(SYMBOLS, &AtomicBool::default()).unwrap();
    assert!(Face::parse(SYMBOLS, 0).unwrap().glyph_index('A').is_none());
    for preview in [latin, symbols] {
        assert!(preview.glyph_count > 30);
        let Specimen::Pixels(image) = preview.specimen else {
            panic!("应生成字形样张")
        };
        assert!(image.size[0] > 256 && image.size[0] <= 1280);
        assert!(image.size[1] > 100 && image.size[1] <= 640);
        assert!(image.pixels.iter().any(|pixel| pixel.a() == 255));
        assert!(image.pixels.iter().any(|pixel| pixel.a() == 0));
    }
}

#[test]
fn collection_uses_the_first_face_and_keeps_the_count() {
    // 两个字面共享同一套字体表；集合中的表偏移相对于整个文件。
    const HEADER: usize = 20;
    let mut ttc = b"ttcf\0\x01\0\0\0\0\0\x02\0\0\0\x14\0\0\0\x14".to_vec();
    ttc.extend_from_slice(LATIN);
    let count = usize::from(u16::from_be_bytes(LATIN[4..6].try_into().unwrap()));
    for table in &mut ttc[HEADER + 12..].as_chunks_mut::<16>().0[..count] {
        let offset = u32::from_be_bytes(table[8..12].try_into().unwrap()) + HEADER as u32;
        table[8..12].copy_from_slice(&offset.to_be_bytes());
    }
    let preview = FontPreview::decode(&ttc, &AtomicBool::default()).unwrap();
    assert_eq!(preview.collection_size, Some(2));
    assert!(preview.name.contains("JetBrains Mono"));
    assert!(matches!(preview.specimen, Specimen::Pixels(_)));
}

#[test]
fn corrupt_fonts_are_reported_and_extensions_match_case_insensitively() {
    for bytes in [&[][..], &b"ttcf"[..], &b"OTTO"[..], &LATIN[..12]] {
        let Some(error) = FontPreview::decode(bytes, &AtomicBool::default()).err() else {
            panic!("应拒绝截断的字体")
        };
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }
    for extension in ["TTF", "OtF", "TtC", "otc"] {
        assert!(supports_extension(extension));
    }
    assert!(!supports_extension("woff2"));
}

#[test]
fn closing_a_font_stops_character_and_symbol_samples() {
    for bytes in [LATIN, SYMBOLS] {
        let err = FontPreview::decode(bytes, &AtomicBool::new(true))
            .err()
            .expect("应终止字形采样");
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    }
}
