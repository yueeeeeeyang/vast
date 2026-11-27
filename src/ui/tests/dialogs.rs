use super::*;

/// 从实际绘制中取得搜索风格的浮层，避免测试只验证样式配置本身。
fn panel_bounds(ctx: &egui::Context, output: egui::FullOutput) -> Rect {
    let visuals = &ctx.style().visuals;
    output
        .shapes
        .iter()
        .find_map(|shape| {
            let egui::Shape::Vec(layers) = &shape.shape else {
                return None;
            };
            layers.iter().find_map(|layer| match layer {
                egui::Shape::Rect(rect)
                    if rect.fill == visuals.panel_fill
                        && rect.corner_radius == egui::CornerRadius::same(9)
                        && rect.stroke == visuals.widgets.noninteractive.bg_stroke =>
                {
                    Some(rect.rect)
                }
                _ => None,
            })
        })
        .expect("浮层应使用查找框的圆角和边线")
}

#[test]
fn jump_and_save_use_the_find_surface_in_both_themes() {
    for visuals in [egui::Visuals::light(), egui::Visuals::dark()] {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(b"first\nsecond").unwrap();
        let ctx = egui::Context::default();
        ctx.set_visuals(visuals);
        ctx.style_mut(|style| style.animation_time = 0.0);
        let mut reader = Reader::default();
        reader.open(&ctx, file.path().to_owned());
        ready(&ctx, &mut reader);
        let size = egui::vec2(700.0, 400.0);
        reader.open_find(&ctx);
        scroll_frame(&ctx, &mut reader, size, vec![]);
        let find = panel_bounds(&ctx, scroll_frame(&ctx, &mut reader, size, vec![]));
        reader.open_jump(&ctx);
        scroll_frame(&ctx, &mut reader, size, vec![]);
        let jump = panel_bounds(&ctx, scroll_frame(&ctx, &mut reader, size, vec![]));
        assert!(
            (find.right_top() - jump.right_top()).length() < 1.0,
            "{find:?} {jump:?}"
        );
        assert!(
            (find.height() - jump.height()).abs() < 1.0,
            "{find:?} {jump:?}"
        );
        let labels = painted_text(&ctx, &mut reader);
        for expected in ["Byte offset, %, or :line", "Go"] {
            assert!(
                labels.iter().any(|(text, _)| text == expected),
                "{labels:?}"
            );
        }
        click(
            &ctx,
            &mut reader,
            Pos2::new(20.0, 200.0),
            egui::PointerButton::Primary,
        );
        assert!(!reader.jump_open);

        find_input(&ctx, &mut reader, vec![egui::Event::Text("新".into())]);
        reader.open(&ctx, file.path().to_owned());
        scroll_frame(&ctx, &mut reader, size, vec![]);
        let save = panel_bounds(&ctx, scroll_frame(&ctx, &mut reader, size, vec![]));
        assert!((save.center() - ctx.content_rect().center()).length() < 1.0);
        let labels = painted_text(&ctx, &mut reader);
        assert!(labels.iter().any(|(text, _)| text == "Save changes?"));
        let x = |label: &str| labels.iter().find(|(text, _)| text == label).unwrap().1.x;
        assert!(x("Discard Changes") < x("Cancel") && x("Cancel") < x("Save"));
        find_input(
            &ctx,
            &mut reader,
            vec![key_event(Key::Escape, Modifiers::NONE)],
        );
        assert!(!reader.files.has_dialog());
        assert!(reader.session.as_ref().unwrap().is_dirty());
        assert_eq!(std::fs::read(file.path()).unwrap(), b"first\nsecond");
    }
}
