use super::*;
use ab_glyph::{Font, FontRef};

const JETBRAINS_MONO: &[u8] = include_bytes!("../../../assets/fonts/JetBrainsMono-Regular.ttf");

#[test]
fn editor_uses_bundled_jetbrains_mono_first_and_preserves_proportional_ui_fonts() {
    let fonts = editor_font_definitions();
    assert_eq!(fonts.families[&FontFamily::Monospace][0], "JetBrains Mono");
    let bundled = &fonts.font_data["JetBrains Mono"];
    assert!(bundled.font.as_ref() == JETBRAINS_MONO);
    assert!(
        ttf_parser::Face::parse(bundled.font.as_ref(), bundled.index)
            .unwrap()
            .names()
            .into_iter()
            .any(|name| name.name_id == ttf_parser::name_id::POST_SCRIPT_NAME
                && name.to_string().as_deref() == Some("JetBrainsMono-Regular"))
    );
    let face = FontRef::try_from_slice_and_index(&bundled.font, bundled.index).unwrap();
    let cell_width = face.h_advance_unscaled(face.glyph_id('0'));
    assert!(cell_width > 0.0);
    for character in ['i', 'W', '0', '{', ' '] {
        let glyph = face.glyph_id(character);
        assert_ne!(glyph.0, 0);
        assert_eq!(face.h_advance_unscaled(glyph), cell_width);
    }
    let mut expected = FontDefinitions::default().families[&FontFamily::Proportional].clone();
    expected.insert(1, SARASA_MONO_SC.to_owned());
    assert_eq!(fonts.families[&FontFamily::Proportional], expected);
    let icons = FontFamily::Name(TREE_ICON_FONT.into());
    assert_eq!(fonts.families[&icons], [TREE_ICON_FONT]);
    assert!(
        !fonts.families[&FontFamily::Monospace]
            .iter()
            .any(|name| name == TREE_ICON_FONT)
    );
}

#[test]
fn chinese_glyphs_in_both_families_are_drawn_from_sarasa() {
    let mut definitions = editor_font_definitions();
    let reference = FontFamily::Name("仅更纱".into());
    definitions
        .families
        .insert(reference.clone(), vec![SARASA_MONO_SC.to_owned()]);
    let ctx = egui::Context::default();
    ctx.set_fonts(definitions);
    let _ = ctx.run(egui::RawInput::default(), |ctx| {
        ctx.fonts_mut(|fonts| {
            for ch in ['汉', '語', '，', '。'] {
                let mut glyph = |family| {
                    let font = egui::FontId::new(14.0, family);
                    assert!(fonts.has_glyph(&font, ch));
                    let galley = fonts.layout_no_wrap(ch.to_string(), font, egui::Color32::BLACK);
                    galley.rows[0].glyphs[0].uv_rect
                };
                let sarasa = glyph(reference.clone());
                assert!(!sarasa.is_nothing());
                for family in [FontFamily::Monospace, FontFamily::Proportional] {
                    assert_eq!(glyph(family), sarasa, "字符 {ch}");
                }
            }
        });
    });
}

#[test]
fn bundled_chinese_ink_fits_the_first_row_at_standard_and_retina_scales() {
    for scale in [1.0, 2.0] {
        let ctx = egui::Context::default();
        install_fonts_with_override(&ctx, None).unwrap();
        let mut input = egui::RawInput::default();
        input
            .viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .native_pixels_per_point = Some(scale);
        let _ = ctx.run(input, |ctx| {
            ctx.fonts_mut(|fonts| {
                for size in [13.0, folder_tree_font().size, 20.0] {
                    for font in [
                        egui::FontId::monospace(size),
                        egui::FontId::proportional(size),
                    ] {
                        let galley = fonts.layout_no_wrap(
                            "INFO 读取國字，完成。".into(),
                            font.clone(),
                            egui::Color32::BLACK,
                        );
                        assert!(
                            galley.mesh_bounds.top() >= 0.0
                                && galley.mesh_bounds.bottom() <= galley.rect.bottom(),
                            "{font:?}，倍率 {scale}，字形 {:?} 超出行框 {:?}",
                            galley.mesh_bounds,
                            galley.rect
                        );
                    }
                }
            });
        });
    }
}

#[test]
fn valid_override_precedes_sarasa_and_missing_glyphs_still_fall_back() {
    let ctx = egui::Context::default();
    let custom =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/fonts/JetBrainsMono-Regular.ttf");
    install_fonts_with_override(&ctx, Some(&custom)).unwrap();
    let _ = ctx.run(egui::RawInput::default(), |ctx| {
        ctx.fonts_mut(|fonts| {
            for family in [FontFamily::Monospace, FontFamily::Proportional] {
                let order = &fonts.definitions().families[&family];
                assert_eq!(&order[1..3], ["Vast CJK", SARASA_MONO_SC]);
                assert!(fonts.has_glyphs(&egui::FontId::new(14.0, family), "中文"));
            }
        });
    });
}

#[test]
fn missing_or_invalid_override_still_renders_with_both_bundled_fonts() {
    let directory = tempfile::tempdir().unwrap();
    let invalid = directory.path().join("invalid.ttf");
    std::fs::write(&invalid, b"invalid").unwrap();
    let face = FontRef::try_from_slice(JETBRAINS_MONO).unwrap();
    let editor = egui::FontId::monospace(14.0);
    let scale = editor.size / face.units_per_em().unwrap();

    for (path, error) in [
        (
            directory.path().join("missing.ttf"),
            io::ErrorKind::NotFound,
        ),
        (invalid, io::ErrorKind::InvalidData),
    ] {
        let ctx = egui::Context::default();
        let result = install_fonts_with_override(&ctx, Some(&path));
        assert_eq!(result.unwrap_err().kind(), error);

        // 在下一帧读取实际字体度量，捕获中文加载失败时没有应用默认字体的情况。
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            ctx.fonts_mut(|fonts| {
                assert_eq!(
                    fonts.definitions().families[&FontFamily::Monospace][0],
                    "JetBrains Mono"
                );
                assert!(fonts.has_glyphs(&editor, "更纱黑体"));
                for letter in ['i', 'W', '0'] {
                    let glyph = face.glyph_id(letter);
                    assert_ne!(glyph.0, 0);
                    let expected = face.h_advance_unscaled(glyph) * scale;
                    assert!((fonts.glyph_width(&editor, letter) - expected).abs() < 0.001);
                }
            });
        });
    }
}
