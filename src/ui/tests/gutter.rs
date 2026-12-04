use super::*;

#[test]
fn first_row_hit_and_glyphs_start_at_the_pane_edge() {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), "abcd\nefgh").unwrap();
    for show_line_numbers in [false, true] {
        let ctx = egui::Context::default();
        let mut reader = Reader::new(&ctx, Some(file.path().into()));
        reader.show_line_numbers = show_line_numbers;
        ready(&ctx, &mut reader);
        let frame = scroll_frame(&ctx, &mut reader, ctx.content_rect().size(), vec![]);
        let (clip, origin) = frame
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == "abcd" => {
                    Some((shape.clip_rect, text.pos))
                }
                _ => None,
            })
            .unwrap();
        assert_eq!(origin, clip.min);
        assert_eq!(origin.y, ctx.content_rect().top());
        let (cell, row_height) = ctx.fonts_mut(|fonts| {
            let font = editor_font();
            (
                fonts.glyph_width(&font, '0'),
                fonts.row_height(&font).ceil() + ROW_PADDING,
            )
        });
        // 点击首行底部、第二个字符中点左侧，检查命中与字形边界一致。
        let target = origin + egui::vec2(1.5 * cell - 0.5, row_height - 0.5);
        click(&ctx, &mut reader, target, egui::PointerButton::Primary);
        assert_eq!(reader.editor.cursor.selection(), 1..1);
    }
}

#[test]
fn line_numbers_default_to_visible_and_follow_the_window_menu_across_files() {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), "first\nsecond").unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new_window(&ctx, None, Default::default());
    ready(&ctx, &mut reader);
    let toggle = |reader: &mut Reader| {
        click(
            &ctx,
            reader,
            egui::pos2(240.0, 90.0),
            egui::PointerButton::Secondary,
        );
        let item = painted_text(&ctx, reader)
            .into_iter()
            .find(|(label, _)| label == "Show Line Numbers")
            .expect("正文菜单缺少行号选项");
        click(&ctx, reader, item.1, egui::PointerButton::Primary);
        ready(&ctx, reader);
    };
    let line_numbers = |reader: &mut Reader| {
        painted_text(&ctx, reader)
            .into_iter()
            .map(|(text, _)| text)
            .filter(|text| text == "1" || text == "2")
            .collect::<Vec<_>>()
    };
    assert!(reader.show_line_numbers);
    assert_eq!(line_numbers(&mut reader), ["1"]);
    toggle(&mut reader);
    assert!(line_numbers(&mut reader).is_empty());

    reader.open(&ctx, file.path().into());
    ready(&ctx, &mut reader);
    let body_left = |reader: &mut Reader| {
        scroll_frame(&ctx, reader, ctx.content_rect().size(), vec![])
            .shapes
            .into_iter()
            .find_map(|item| match item.shape {
                egui::Shape::Text(text) if text.galley.text() == "first" => {
                    Some(item.clip_rect.left())
                }
                _ => None,
            })
            .expect("缺少首行正文")
    };
    assert!(line_numbers(&mut reader).is_empty());
    assert_eq!(body_left(&mut reader), ctx.content_rect().left());
    let mut next = Reader::new_window(&ctx, Some(file.path().into()), Default::default());
    ready(&ctx, &mut next);
    assert_eq!(line_numbers(&mut next), ["1", "2"]);
    assert!(body_left(&mut next) > ctx.content_rect().left());
    toggle(&mut reader);
    assert_eq!(line_numbers(&mut reader), ["1", "2"]);
    assert!(body_left(&mut reader) > ctx.content_rect().left());

    toggle(&mut reader);
    splits::choose_split(&ctx, &mut reader, egui::pos2(240.0, 90.0), "Right");
    assert!(reader.show_line_numbers);
    assert_eq!(line_numbers(&mut reader), ["1"]);
}

#[test]
fn horizontally_scrolled_text_can_be_selected_at_the_gutter_edge() {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        file.path(),
        format!("{}\nabcdefghijkl‹", "abcdef".repeat(100)),
    )
    .unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(file.path().into()));
    reader.show_line_numbers = true;
    ready(&ctx, &mut reader);
    reader.navigate(Navigation::HorizontalTo(12));
    ready(&ctx, &mut reader);

    let frame = scroll_frame(&ctx, &mut reader, ctx.content_rect().size(), vec![]);
    let glyph = |label: &str| {
        frame
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == label => Some((
                    text.galley.rect.translate(text.pos.to_vec2()),
                    shape.clip_rect,
                )),
                _ => None,
            })
            .unwrap()
    };
    let (number, gutter) = glyph("1");
    let gutter_labels: Vec<_> = frame
        .shapes
        .iter()
        .filter_map(|item| match &item.shape {
            egui::Shape::Text(text) if item.clip_rect == gutter => Some(text.galley.text()),
            _ => None,
        })
        .collect();
    assert_eq!(gutter_labels, ["1", "2"]);
    // 第二行的首个可见字符来自文件，可区分正文中的箭头与阅读器附加的标记。
    let (body_glyph, body_clip) = glyph("‹");
    assert_eq!(body_clip.left(), gutter.right());
    assert!(body_glyph.intersect(body_clip).is_positive());

    let cell = ctx.fonts_mut(|fonts| fonts.glyph_width(&FontId::monospace(FONT_SIZE), '0'));
    let start = egui::pos2(body_clip.left() + cell / 4.0, number.center().y);
    drag_primary(
        &ctx,
        &mut reader,
        start,
        start + egui::vec2(2.0 * cell, 0.0),
    );
    assert_eq!(reader.editor.cursor.selection(), 12..14);
}

#[test]
fn bottom_line_number_and_text_share_the_height_under_the_horizontal_thumb() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let mut contents = "a".repeat(512);
    for number in 2..=8 {
        contents.push_str(&format!("\nrow {number}"));
    }
    std::fs::write(file.path(), contents).unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(file.path().into()));
    reader.show_line_numbers = true;
    ready(&ctx, &mut reader);
    let font_height = ctx.fonts_mut(|fonts| fonts.row_height(&FontId::monospace(FONT_SIZE)));
    let row_height = font_height.ceil() + ROW_PADDING;

    // 分别显示完整和部分末行字形；行间留白本身不属于文字。
    for (last_row_height, inset, number, body) in [
        (font_height.ceil(), 0.0, "7", "row 7"),
        (RAIL_WIDTH, 0.0, "7", "row 7"),
        (RAIL_WIDTH, row_height - ROW_PADDING, "8", "row 8"),
    ] {
        let status_top = row_height * 6.0 + last_row_height;
        let overlay_top = status_top - RAIL_WIDTH;
        let size = egui::vec2(600.0, status_top + STATUS_BAR_HEIGHT);
        check_scrollbar_layout(&ctx, &mut reader, size, [true, true]);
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
            frame
                .shapes
                .iter()
                .enumerate()
                .find_map(|(index, item)| match &item.shape {
                    egui::Shape::Text(text) if text.galley.text() == label => {
                        let bounds = text.galley.rect.translate(text.pos.to_vec2());
                        Some((index, bounds, bounds.intersect(item.clip_rect)))
                    }
                    _ => None,
                })
        };
        let (_, glyph, visible) = glyph_bounds(number).expect("滑块旁应绘制底部行号");
        assert!(visible.bottom() > overlay_top);
        assert_eq!(visible.bottom(), glyph.bottom().min(status_top));

        let (body_index, glyph, visible) = glyph_bounds(body).expect("滑块下方应有正文");
        assert!(visible.bottom() > overlay_top);
        assert_eq!(visible.bottom(), glyph.bottom().min(status_top));
        let horizontal = painted_thumb_areas(&frame)[0].unwrap();
        let thumb = thumb_in_area(&frame, horizontal);
        assert!(
            thumb.intersect(visible).is_positive(),
            "末行高度 {last_row_height}、滚动 {inset} 时，底部文字 {visible:?} 应与滑块 {thumb:?} 重叠"
        );
        assert!(
            frame.shapes[body_index + 1..]
                .iter()
                .any(|shape| shape.clip_rect == horizontal),
            "滑块应绘制在重叠的正文上方"
        );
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
fn uncovered_edges_select_text_and_the_gutter_keeps_the_column() {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        file.path(),
        format!("{}\n", "abcdef".repeat(100)).repeat(64),
    )
    .unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(file.path().into()));
    reader.show_line_numbers = true;
    ready(&ctx, &mut reader);
    reader.navigate(Navigation::HorizontalTo(40));
    ready(&ctx, &mut reader);
    let y = ctx.content_rect().bottom() - STATUS_BAR_HEIGHT - RAIL_WIDTH / 2.0;
    click(
        &ctx,
        &mut reader,
        egui::pos2(10.0, y),
        egui::PointerButton::Primary,
    );
    assert!(!reader.editor.active);
    let size = ctx.content_rect().size();
    for start in [
        egui::pos2(700.0, y),
        egui::pos2(size.x - RAIL_WIDTH / 2.0, 200.0),
    ] {
        let middle = egui::pos2(580.0, start.y - 2.0 * RAIL_WIDTH);
        let previous = reader.editor.cursor.selection();
        drag_primary(&ctx, &mut reader, start, middle);
        let selected = reader.editor.cursor.selection();
        assert_ne!(selected, previous);
        assert!(!selected.is_empty(), "滑块以外的正文应可拖选");
        let view = reader.documents.display().unwrap().view().unwrap();
        assert_eq!(view.horizontal_offset, 40);
        assert_eq!(view.anchor, 0);
    }
}

#[test]
fn overlapping_thumbs_keep_the_drag_on_the_axis_pressed() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let line = "x".repeat(600);
    std::fs::write(file.path(), vec![line.as_str(); 64].join("\n")).unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(file.path().into()));
    ready(&ctx, &mut reader);
    drag_primary(
        &ctx,
        &mut reader,
        egui::pos2(100.0, 30.0),
        egui::pos2(180.0, 30.0),
    );
    let selection = reader.editor.cursor.selection();
    assert!(!selection.is_empty());
    let session = reader.documents.display().unwrap();
    let last = session.line_count().unwrap();
    let maximum = session.view().unwrap().horizontal_max;
    reader.navigate(Navigation::ScrollToLine(last));
    reader.navigate(Navigation::HorizontalTo(maximum));
    ready(&ctx, &mut reader);

    let frame = scroll_frame(&ctx, &mut reader, ctx.content_rect().size(), vec![]);
    let [horizontal_area, vertical_area] = painted_thumb_areas(&frame).map(Option::unwrap);
    let horizontal = thumb_in_area(&frame, horizontal_area);
    let vertical = thumb_in_area(&frame, vertical_area);
    let overlap = horizontal.intersect(vertical);
    assert!(overlap.is_positive(), "两轴到达末端时滑块应在右下角交叠");
    let paint_order = |area| {
        frame
            .shapes
            .iter()
            .position(|item| item.clip_rect == area)
            .unwrap()
    };
    assert!(paint_order(vertical_area) > paint_order(horizontal_area));
    let corner = overlap.center();
    let end = horizontal.center() - egui::vec2(100.0, 120.0);
    drag_primary(&ctx, &mut reader, corner, end);
    ready(&ctx, &mut reader);
    let view = reader.documents.display().unwrap().view().unwrap();
    assert!(view.first_line_number.unwrap() < last);
    assert_eq!(view.horizontal_offset, maximum);
    assert_eq!(reader.editor.cursor.selection(), selection);

    reader.navigate(Navigation::ScrollToLine(last));
    ready(&ctx, &mut reader);
    // 从横向滑块露出的部分出发，经过交叠处再向左上方拖回。
    let start = horizontal.center();
    assert!(!vertical.contains(start));
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    find_input(
        &ctx,
        &mut reader,
        vec![egui::Event::PointerMoved(start), button(start, true)],
    );
    find_input(&ctx, &mut reader, vec![egui::Event::PointerMoved(corner)]);
    find_input(
        &ctx,
        &mut reader,
        vec![egui::Event::PointerMoved(end), button(end, false)],
    );
    ready(&ctx, &mut reader);
    let view = reader.documents.display().unwrap().view().unwrap();
    assert!(view.horizontal_offset < maximum);
    assert_eq!(view.first_line_number, Some(last));
    assert_eq!(reader.editor.cursor.selection(), selection);

    reader.navigate(Navigation::HorizontalTo(maximum));
    ready(&ctx, &mut reader);
    // 低帧率时一次拖动可能在一帧内结束，松手时滑块已隐藏，按下仍归原来最上层的滑块。
    let outside = egui::pos2(-5.0, end.y);
    let released = scroll_frame(
        &ctx,
        &mut reader,
        ctx.content_rect().size(),
        vec![
            egui::Event::PointerMoved(corner),
            button(corner, true),
            egui::Event::PointerMoved(outside),
            button(outside, false),
        ],
    );
    assert_eq!(painted_thumb_areas(&released), [None; 2]);
    ready(&ctx, &mut reader);
    let view = reader.documents.display().unwrap().view().unwrap();
    assert!(view.first_line_number.unwrap() < last);
    assert_eq!(view.horizontal_offset, maximum);
    assert_eq!(reader.editor.cursor.selection(), selection);
}
