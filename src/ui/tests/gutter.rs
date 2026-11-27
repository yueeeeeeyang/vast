use super::*;

#[test]
fn bottom_line_number_uses_the_space_beside_the_horizontal_scrollbar() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let mut contents = "a".repeat(512);
    for number in 2..=8 {
        contents.push_str(&format!("\nrow {number}"));
    }
    std::fs::write(file.path(), contents).unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(file.path().into()));
    ready(&ctx, &mut reader);
    let font_height = ctx.fonts_mut(|fonts| fonts.row_height(&FontId::monospace(FONT_SIZE)));
    let row_height = font_height.ceil() + ROW_PADDING;

    // 前两种尺寸让轨道上缘分别落在字形中部和行首；行内滚动后，轨道旁还要能看到文件末行。
    for (body_overlap, inset, number, body) in [
        ((font_height / 2.0).floor(), 0.0, "7", "row 7"),
        (0.0, 0.0, "7", "row 7"),
        (0.0, row_height - 4.0, "8", "row 8"),
    ] {
        let body_bottom = row_height * 6.0 + body_overlap;
        let status_top = body_bottom + RAIL_WIDTH;
        let size = egui::vec2(600.0, status_top + FALLBACK_STATUS_HEIGHT);
        check_scrollbar_layout(&ctx, &mut reader, size);
        if inset > 0.0 {
            scroll_frame(
                &ctx,
                &mut reader,
                size,
                vec![
                    egui::Event::PointerMoved(egui::pos2(160.0, 40.0)),
                    egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: egui::vec2(0.0, -inset),
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
        }
        let frame = scroll_frame(&ctx, &mut reader, size, vec![]);
        let glyph_bounds = |label: &str| {
            frame.shapes.iter().find_map(|item| match &item.shape {
                egui::Shape::Text(text) if text.galley.text() == label => {
                    let bounds = text.galley.rect.translate(text.pos.to_vec2());
                    Some((bounds, bounds.intersect(item.clip_rect)))
                }
                _ => None,
            })
        };
        let (glyph, visible) = glyph_bounds(number).expect("轨道旁应绘制底部行号");
        assert!(visible.bottom() > body_bottom);
        assert_eq!(visible.bottom(), glyph.bottom().min(status_top));

        if body_overlap > 0.0 {
            let (_, text) = glyph_bounds(body).expect("正文应保留横条上方的可见部分");
            assert!(text.is_positive());
            assert_eq!(text.bottom(), body_bottom);
        } else if let Some((_, text)) = glyph_bounds(body) {
            assert!(!text.is_positive(), "横向轨道内不应显示正文");
        }
    }
    reader.navigate(Navigation::Line(8));
    ready(&ctx, &mut reader);
    let labels = painted_text(&ctx, &mut reader);
    assert!(labels.iter().any(|(text, _)| text == "8"));
    assert!(
        !labels.iter().any(|(text, _)| text == "9"),
        "文件末尾不应凭空多出行号"
    );
}

#[test]
fn clicking_the_gutter_beside_an_active_horizontal_scrollbar_keeps_the_column() {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        file.path(),
        format!("{}\n", "abcdef".repeat(100)).repeat(64),
    )
    .unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(file.path().into()));
    ready(&ctx, &mut reader);
    reader.navigate(Navigation::HorizontalTo(40));
    ready(&ctx, &mut reader);
    let y = ctx.content_rect().bottom() - FALLBACK_STATUS_HEIGHT - RAIL_WIDTH / 2.0;
    for (x, expect_same_column) in [(10.0, true), (700.0, false)] {
        click(
            &ctx,
            &mut reader,
            egui::pos2(x, y),
            egui::PointerButton::Primary,
        );
        ready(&ctx, &mut reader);
        let view = reader.session.as_ref().unwrap().view().unwrap();
        assert_eq!(view.horizontal_offset == 40, expect_same_column);
    }
}
