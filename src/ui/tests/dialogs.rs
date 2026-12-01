use super::*;

fn painted_label(output: &egui::FullOutput, label: &str) -> Rect {
    output
        .shapes
        .iter()
        .find_map(|item| match &item.shape {
            egui::Shape::Text(text) if text.galley.job.text == label => {
                Some(text.visual_bounding_rect())
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("浮层应显示 {label}"))
}

/// 用浮层内的文字定位外框，确保取到当前菜单或对话框实际绘制的背景和阴影。
fn painted_panel<'a>(
    output: &'a egui::FullOutput,
    label: &str,
) -> (&'a egui::epaint::RectShape, &'a egui::epaint::RectShape) {
    let center = painted_label(output, label).center();
    output
        .shapes
        .iter()
        .find_map(|item| {
            if let egui::Shape::Vec(layers) = &item.shape
                && let [egui::Shape::Rect(shadow), egui::Shape::Rect(panel)] = layers.as_slice()
                && panel.rect.contains(center)
            {
                return Some((panel, shadow));
            }
            None
        })
        .unwrap_or_else(|| panic!("缺少 {label} 浮层的背景和阴影"))
}

fn open_dialog_document(
    visuals: egui::Visuals,
) -> (egui::Context, Reader, tempfile::NamedTempFile) {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(b"first\nsecond").unwrap();
    let ctx = egui::Context::default();
    ctx.set_visuals(visuals);
    ctx.style_mut(|style| style.animation_time = 0.0);
    let mut reader = Reader::new(&ctx, Some(file.path().to_owned()));
    ready(&ctx, &mut reader);
    (ctx, reader, file)
}

#[test]
fn find_and_jump_use_compact_context_menu_rows_in_both_themes() {
    for (visuals, taller_menu) in [
        (egui::Visuals::light(), false),
        (egui::Visuals::dark(), false),
        (egui::Visuals::light(), true),
    ] {
        let (ctx, mut reader, _file) = open_dialog_document(visuals);
        if taller_menu {
            ctx.style_mut(|style| {
                style.spacing.interact_size.y = 24.0;
                style.spacing.menu_margin = egui::Margin::same(4);
            });
        }
        let size = egui::vec2(700.0, 400.0);
        let menu = egui::Frame::menu(&ctx.style());
        let menu_bounds = |output: &egui::FullOutput, label: &str| {
            let (panel, shadow) = painted_panel(output, label);
            assert_eq!(panel.fill, menu.fill, "{label} 的底色");
            assert_eq!(panel.stroke, menu.stroke, "{label} 的边框");
            assert_eq!(panel.corner_radius, menu.corner_radius, "{label} 的圆角");
            assert_eq!(
                shadow,
                &menu.shadow.as_shape(panel.rect, menu.corner_radius)
            );
            panel.rect
        };
        click(
            &ctx,
            &mut reader,
            Pos2::new(40.0, 30.0),
            egui::PointerButton::Secondary,
        );
        let output = scroll_frame(&ctx, &mut reader, size, vec![]);
        menu_bounds(&output, "Find…");
        let row_height = painted_label(&output, "Go to…").center().y
            - painted_label(&output, "Find…").center().y
            - ctx.style().spacing.item_spacing.y;
        let dialog_bounds = |output: &egui::FullOutput, label: &str| {
            let panel = menu_bounds(output, label);
            assert!(
                (panel.height() - row_height - menu.total_margin().sum().y).abs() <= 1.0,
                "{label} 的可见高度应为一行菜单加上下边距，实际为 {panel:?}，菜单行高 {row_height}"
            );
            assert!(
                panel.width() <= 235.0,
                "{label} 的紧凑宽度超出预期 {panel:?}"
            );
            assert!(
                output.shapes.iter().any(|item| matches!(&item.shape,
                    egui::Shape::Rect(field) if panel.contains_rect(field.rect)
                        && (field.rect.height() - row_height).abs() <= 1.0
                        && field.stroke == ctx.style().visuals.selection.stroke
                )),
                "{label} 输入框应按菜单行高绘制焦点边线"
            );
            panel
        };
        find_input(
            &ctx,
            &mut reader,
            vec![key_event(Key::Escape, Modifiers::NONE)],
        );
        reader.open_find(&ctx);
        scroll_frame(&ctx, &mut reader, size, vec![]);
        let output = scroll_frame(&ctx, &mut reader, size, vec![]);
        let find = dialog_bounds(&output, "Find");
        let fields = ["Find", "Aa", ".*", "— / —"].map(|label| painted_label(&output, label));
        assert!(fields.iter().all(|field| find.contains_rect(*field)));
        assert!(
            fields
                .windows(2)
                .all(|pair| pair[0].right() < pair[1].left())
        );
        reader.open_jump(&ctx);
        scroll_frame(&ctx, &mut reader, size, vec![]);
        let output = scroll_frame(&ctx, &mut reader, size, vec![]);
        let jump = dialog_bounds(&output, "Go");
        let anchor = Pos2::new(size.x - 16.0, 10.0);
        assert!((find.right_top() - anchor).length() <= 0.5 / ctx.pixels_per_point());
        assert!(
            (find.right_top() - jump.right_top()).length() < 1.0,
            "{find:?} {jump:?}"
        );
        assert!(
            (find.height() - jump.height()).abs() < 1.0,
            "{find:?} {jump:?}"
        );
        let hint = painted_label(&output, "Byte offset, %, or :line");
        let go = painted_label(&output, "Go");
        assert!(jump.contains_rect(hint) && jump.contains_rect(go) && hint.right() < go.left());
        find_input(
            &ctx,
            &mut reader,
            vec![
                egui::Event::Text("invalid".into()),
                key_event(Key::Enter, Modifiers::NONE),
            ],
        );
        scroll_frame(&ctx, &mut reader, size, vec![]);
        let output = scroll_frame(&ctx, &mut reader, size, vec![]);
        let error = painted_label(
            &output,
            "Enter a byte offset, percentage, or line number prefixed with a colon.",
        );
        let expanded = menu_bounds(&output, "Go");
        assert!((expanded.width() - jump.width()).abs() < 1.0);
        assert!(expanded.height() > jump.height() && expanded.contains_rect(error));
        assert!(error.top() > go.bottom() && error.height() > row_height);
        click(
            &ctx,
            &mut reader,
            Pos2::new(20.0, 200.0),
            egui::PointerButton::Primary,
        );
        assert!(!reader.jump_open);
    }
}

#[test]
fn save_confirmation_keeps_its_centered_modal_style_in_both_themes() {
    for visuals in [egui::Visuals::light(), egui::Visuals::dark()] {
        let (ctx, mut reader, file) = open_dialog_document(visuals);
        let size = egui::vec2(700.0, 400.0);
        find_input(&ctx, &mut reader, vec![egui::Event::Text("新".into())]);
        reader.open(&ctx, file.path().to_owned());
        scroll_frame(&ctx, &mut reader, size, vec![]);
        let output = scroll_frame(&ctx, &mut reader, size, vec![]);
        let (save, _) = painted_panel(&output, "Save changes?");
        let visuals = &ctx.style().visuals;
        assert_eq!(save.fill, visuals.panel_fill);
        assert_eq!(save.corner_radius, egui::CornerRadius::same(9));
        assert_eq!(save.stroke, visuals.widgets.noninteractive.bg_stroke);
        assert!((save.rect.center() - ctx.content_rect().center()).length() < 1.0);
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
