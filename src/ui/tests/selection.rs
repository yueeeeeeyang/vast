use super::*;
use egui::{Event, PointerButton};
use std::{
    io::{Seek, SeekFrom},
    ops::Range,
    path::Path,
};

const WINDOW: Vec2 = Vec2::new(900.0, 600.0);

fn open_path(path: &Path) -> (egui::Context, Reader) {
    let ctx = egui::Context::default();
    let mut reader = Reader::default();
    reader.open(&ctx, path.to_owned());
    ready(&ctx, &mut reader);
    (ctx, reader)
}

fn open(contents: &str, read_only: bool) -> (tempfile::NamedTempFile, egui::Context, Reader) {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(contents.as_bytes()).unwrap();
    if read_only {
        // 使用含非法字节的日志，验证目标行临近编码错误时也能正常选择。
        file.write_all(b"\n\xff").unwrap();
    }
    let (ctx, reader) = open_path(file.path());
    assert_eq!(
        reader.documents.display().unwrap().is_editable(),
        !read_only
    );
    (file, ctx, reader)
}

fn button(pos: Pos2, pressed: bool) -> Event {
    Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    }
}

/// 单词命中按实际绘出的字符格定位，覆盖点在末字右半格时仍应选中那个单词。
fn point_on_column(ctx: &egui::Context, reader: &mut Reader, row: &str, column: f32) -> Pos2 {
    let (_, middle) = painted_text(ctx, reader)
        .into_iter()
        .find(|(text, _)| text == row)
        .unwrap_or_else(|| panic!("指定的正文行未绘制：{row}"));
    let cell = ctx.fonts_mut(|fonts| fonts.glyph_width(&FontId::monospace(FONT_SIZE), '0'));
    middle + egui::vec2((column - row.len() as f32 / 2.0) * cell, 0.0)
}

fn wait_for(ctx: &egui::Context, reader: &mut Reader, condition: impl Fn(&Reader) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !condition(reader) {
        assert!(
            Instant::now() < deadline,
            "等待选区或视口更新超时，选区 {:?}，视口 {:?}，提示 {:?}",
            reader.editor.cursor.selection(),
            reader
                .documents
                .display()
                .and_then(Session::view)
                .map(|v| (v.anchor, v.horizontal_offset)),
            reader.notifications.message
        );
        scroll_frame(ctx, reader, WINDOW, vec![]);
        thread::sleep(Duration::from_millis(1));
    }
}

fn await_range(ctx: &egui::Context, reader: &mut Reader, range: Range<u64>) {
    wait_for(ctx, reader, |r| r.editor.cursor.selection() == range);
}

fn assert_clipboard(output: &egui::FullOutput, expected: &str) {
    assert!(
        output
            .platform_output
            .commands
            .iter()
            .any(|c| matches!(c, egui::OutputCommand::CopyText(text) if text == expected)),
        "剪贴板缺少预期文本 {expected:?}"
    );
}

#[test]
fn find_shortcut_uses_the_original_selected_text_in_editable_and_read_only_views() {
    let selected = "\t路线e\u{301}";
    let text = format!("begin{selected} end");
    for read_only in [false, true] {
        let (_file, ctx, mut reader) = open(&text, read_only);
        // 制表符在格中展开为三个空格，反向拖选后查找必须使用原文中的单个制表符。
        let start = point_on_column(&ctx, &mut reader, "begin   ", 5.1);
        let end = point_on_column(&ctx, &mut reader, "begin   ", 13.1);
        drag_primary(&ctx, &mut reader, end, start);
        let range = 5..5 + selected.len() as u64;
        await_range(&ctx, &mut reader, range.clone());
        find_input(
            &ctx,
            &mut reader,
            vec![key_event(Key::F, Modifiers::COMMAND)],
        );
        await_find(&ctx, &mut reader, vast::SearchStatus::Found(range));
        assert!(
            painted_text(&ctx, &mut reader)
                .iter()
                .any(|(label, _)| label == selected)
        );
    }
}

#[test]
fn find_shortcut_starts_at_the_selected_multiline_occurrence_in_utf16() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let selected = "路\r\n终";
    let text = format!("one {selected} old\r\ntwo {selected} end");
    let bytes: Vec<_> = std::iter::once(0xfeff)
        .chain(text.encode_utf16())
        .flat_map(u16::to_be_bytes)
        .collect();
    std::fs::write(file.path(), bytes).unwrap();
    let (ctx, mut reader) = open_path(file.path());
    let start = point_on_column(&ctx, &mut reader, "two ", 4.0);
    let end = point_on_column(&ctx, &mut reader, " end", 0.0);
    drag_primary(&ctx, &mut reader, start, end);
    let offset = 2 * text[..text.rfind(selected).unwrap()].encode_utf16().count() as u64;
    let range = offset..offset + 2 * selected.encode_utf16().count() as u64;
    await_range(&ctx, &mut reader, range.clone());
    find_input(
        &ctx,
        &mut reader,
        vec![key_event(Key::F, Modifiers::COMMAND)],
    );
    await_find(&ctx, &mut reader, vast::SearchStatus::Found(range));
    await_counter(&ctx, &mut reader, "2 / 2");
    // 预填的文字可直接键入替换，再次聚焦查找框后继续使用新查询。
    find_input(&ctx, &mut reader, vec![Event::Text("end".into())]);
    find_input(
        &ctx,
        &mut reader,
        vec![key_event(Key::F, Modifiers::COMMAND)],
    );
    let end = text.encode_utf16().count() as u64 * 2;
    await_find(&ctx, &mut reader, vast::SearchStatus::Found(end - 6..end));
}

#[test]
fn find_shortcut_with_no_selection_opens_an_empty_editable_query() {
    let (_file, ctx, mut reader) = open("some editable text", false);
    find_input(
        &ctx,
        &mut reader,
        vec![key_event(Key::F, Modifiers::COMMAND)],
    );
    assert!(
        painted_text(&ctx, &mut reader)
            .iter()
            .any(|(label, _)| label == "Find")
    );
    assert_eq!(
        reader.documents.display().unwrap().search_status(),
        vast::SearchStatus::Idle
    );
    find_input(&ctx, &mut reader, vec![Event::Text("editable".into())]);
    await_find(&ctx, &mut reader, vast::SearchStatus::Found(5..13));
}

#[test]
fn word_and_line_clicks_select_the_same_document_bytes_in_both_modes() {
    let row = "rust alpha_beta next";
    let content = format!("head\r\n{row}\r\nlast");
    for read_only in [false, true] {
        let (_file, ctx, mut reader) = open(&content, read_only);
        let position = point_on_column(&ctx, &mut reader, row, 14.8);
        for _ in 0..2 {
            click(&ctx, &mut reader, position, PointerButton::Primary);
        }
        await_range(&ctx, &mut reader, 11..21);
        let output = scroll_frame(&ctx, &mut reader, WINDOW, vec![Event::Copy]);
        assert_clipboard(&output, "alpha_beta");
        assert!(output.shapes.iter().any(|shape|
            matches!(&shape.shape, egui::Shape::Rect(rect) if rect.fill == ctx.style().visuals.selection.bg_fill && rect.rect.contains(position))
        ));

        click(&ctx, &mut reader, position, PointerButton::Primary);
        await_range(&ctx, &mut reader, 6..28);
        let output = scroll_frame(&ctx, &mut reader, WINDOW, vec![Event::Copy]);
        assert_clipboard(&output, "rust alpha_beta next\r\n");

        if read_only {
            find_input(
                &ctx,
                &mut reader,
                vec![
                    Event::Text("修改".into()),
                    Event::Paste("粘贴".into()),
                    key_event(Key::Backspace, Modifiers::NONE),
                    Event::Cut,
                ],
            );
            let session = reader.documents.display().unwrap();
            assert_eq!(session.revision(), 0);
            assert_eq!(session.read_text(0..content.len() as u64).unwrap(), content);

            let (_, invalid) = painted_text(&ctx, &mut reader)
                .into_iter()
                .find(|(text, _)| text == "�")
                .expect("正文应显示非法 UTF-8 字节");
            for _ in 0..2 {
                click(&ctx, &mut reader, invalid, PointerButton::Primary);
            }
            let start = content.len() as u64 + 1;
            await_range(&ctx, &mut reader, start..start + 1);
            assert_clipboard(
                &scroll_frame(&ctx, &mut reader, WINDOW, vec![Event::Copy]),
                "�",
            );
            assert_eq!(
                reader
                    .documents
                    .display()
                    .unwrap()
                    .read_bytes(start..start + 1)
                    .unwrap(),
                [0xff]
            );
        }
    }
}

fn position(reader: &Reader) -> (u64, u64) {
    let view = reader.documents.display().unwrap().view().unwrap();
    (view.anchor, view.horizontal_offset)
}

#[test]
fn edge_drag_paints_partial_rows_and_stops_on_release_in_both_modes() {
    let first = "first visible row";
    let content = format!("{first}\n{}", "another row\n".repeat(90));
    for read_only in [false, true] {
        let (_file, ctx, mut reader) = open(&content, read_only);
        let start = point_on_column(&ctx, &mut reader, first, 3.0);
        let below = egui::pos2(start.x, WINDOW.y - STATUS_BAR_HEIGHT - 1.0);
        let above = egui::pos2(start.x, -30.0);
        let y_of_first = |output: &egui::FullOutput| {
            output
                .shapes
                .iter()
                .find_map(|clipped| match &clipped.shape {
                    egui::Shape::Text(shape) if shape.galley.text() == first => Some(shape.pos.y),
                    _ => None,
                })
                .unwrap()
        };
        let initial = scroll_frame(
            &ctx,
            &mut reader,
            WINDOW,
            vec![Event::PointerMoved(start), button(start, true)],
        );
        let anchor = reader.editor.cursor.anchor;
        // 文件起点停住；从下边缘进入后，首行要先发生可见的像素位移，再交给后台翻至下一行。
        scroll_frame(&ctx, &mut reader, WINDOW, vec![Event::PointerMoved(above)]);
        assert_eq!(reader.scroll.wheel_remainder.y, 0.0);
        scroll_frame(&ctx, &mut reader, WINDOW, vec![Event::PointerMoved(below)]);
        let held = scroll_frame(&ctx, &mut reader, WINDOW, vec![]);
        assert_eq!(position(&reader).0, 0);
        let row_height = ctx
            .fonts_mut(|fonts| fonts.row_height(&FontId::monospace(FONT_SIZE)))
            .ceil()
            + ROW_PADDING;
        let moved = y_of_first(&initial) - y_of_first(&held);
        assert!(
            moved > 0.0 && moved < row_height,
            "实际移动 {moved}，行高 {row_height}"
        );
        assert_eq!(reader.editor.cursor.anchor, anchor);
        assert!(reader.editor.cursor.head > anchor);
        scroll_frame(&ctx, &mut reader, WINDOW, vec![button(below, false)]);
        let inset = reader.scroll.displayed_inset;
        scroll_frame(&ctx, &mut reader, WINDOW, vec![]);
        assert_eq!(reader.scroll.displayed_inset, inset);
    }
}

#[test]
fn held_drag_aligns_the_last_row_with_the_bottom_of_the_viewport() {
    let (_file, ctx, mut reader) = open(&"line\n".repeat(32), false);
    let row_height = ctx
        .fonts_mut(|fonts| fonts.row_height(&FontId::monospace(FONT_SIZE)))
        .ceil()
        + ROW_PADDING;
    let view_height = WINDOW.y - STATUS_BAR_HEIGHT;
    let start = egui::pos2(130.0, 100.0);
    let below = egui::pos2(start.x, WINDOW.y + row_height * 4.0);
    scroll_frame(
        &ctx,
        &mut reader,
        WINDOW,
        vec![Event::PointerMoved(start), button(start, true)],
    );
    scroll_frame(&ctx, &mut reader, WINDOW, vec![Event::PointerMoved(below)]);
    wait_for(&ctx, &mut reader, |r| {
        let session = r.documents.display().unwrap();
        let rows_left =
            session.line_count().unwrap() - session.view().unwrap().first_line_number.unwrap() + 1;
        (rows_left as f32 * row_height - r.scroll.displayed_inset - view_height).abs() < 0.01
    });
    let settled = (position(&reader), reader.scroll.displayed_inset);
    for _ in 0..12 {
        scroll_frame(&ctx, &mut reader, WINDOW, vec![]);
        assert!(!reader.documents.display().unwrap().is_loading());
        assert_eq!((position(&reader), reader.scroll.displayed_inset), settled);
    }
}

#[test]
fn gutter_clicks_leave_the_view_and_selection_in_place_and_wheel_still_scrolls() {
    let row = "start word end";
    let contents = format!("{row}\n").repeat(120);
    for read_only in [false, true] {
        let (_file, ctx, mut reader) = open(&contents, read_only);
        reader.show_line_numbers = true;
        reader.navigate(Navigation::Line(40));
        ready(&ctx, &mut reader);
        let text = point_on_column(&ctx, &mut reader, row, 7.0);
        for _ in 0..2 {
            click(&ctx, &mut reader, text, PointerButton::Primary);
        }
        let original = position(&reader);
        let selected = reader.editor.cursor.selection();
        let focus = ctx.memory(|m| m.focused()).expect("正文应已获得焦点");
        assert_eq!(
            reader
                .documents
                .display()
                .unwrap()
                .read_text(selected.clone())
                .unwrap(),
            "word"
        );
        let gutter = painted_text(&ctx, &mut reader)
            .into_iter()
            .find(|(text, _)| text == "44")
            .expect("第 44 行应在当前视口")
            .1;
        for button in [
            PointerButton::Primary,
            PointerButton::Primary,
            PointerButton::Primary,
            PointerButton::Secondary,
        ] {
            click(&ctx, &mut reader, gutter, button);
            ready(&ctx, &mut reader);
            assert_eq!(position(&reader), original);
            assert_eq!(reader.editor.cursor.selection(), selected);
            assert!(ctx.memory(|m| m.has_focus(focus)), "点击行号应保留正文焦点");
            assert!(reader.marked_byte().is_none());
            assert!(
                !painted_text(&ctx, &mut reader)
                    .iter()
                    .any(|(text, _)| text == "Open File")
            );
        }
        scroll_frame(
            &ctx,
            &mut reader,
            WINDOW,
            vec![
                Event::PointerMoved(gutter),
                Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, -90.0),
                    modifiers: Modifiers::NONE,
                },
            ],
        );
        ready(&ctx, &mut reader);
        assert!(position(&reader).0 > original.0);
        assert_eq!(reader.editor.cursor.selection(), selected);
    }
}

#[test]
fn holding_and_reversing_a_vertical_drag_scrolls_and_extends_in_both_modes() {
    let content = "abcdefghij ".repeat(6) + "\n";
    for read_only in [false, true] {
        let (_file, ctx, mut reader) = open(&content.repeat(240), read_only);
        reader.navigate(Navigation::Line(60));
        ready(&ctx, &mut reader);
        let top = position(&reader).0;
        let start = egui::pos2(210.0, 150.0);
        let below = egui::pos2(start.x, WINDOW.y - STATUS_BAR_HEIGHT - 1.0);
        let above = egui::pos2(start.x, -28.0);
        scroll_frame(
            &ctx,
            &mut reader,
            WINDOW,
            vec![Event::PointerMoved(start), button(start, true)],
        );
        let anchor = reader.editor.cursor.anchor;
        assert!(anchor > top);
        scroll_frame(&ctx, &mut reader, WINDOW, vec![Event::PointerMoved(below)]);
        wait_for(&ctx, &mut reader, |r| position(r).0 > top);
        let scrolled = position(&reader).0;
        let selected = reader.editor.cursor.head;
        wait_for(&ctx, &mut reader, |r| {
            position(r).0 > scrolled && r.editor.cursor.head > selected
        });
        assert_eq!(reader.editor.cursor.anchor, anchor);

        scroll_frame(&ctx, &mut reader, WINDOW, vec![Event::PointerMoved(above)]);
        // 离开系统窗口后可以先收到 PointerGone，主键松开前目标仍是最后看到的边缘。
        scroll_frame(&ctx, &mut reader, WINDOW, vec![Event::PointerGone]);
        wait_for(&ctx, &mut reader, |r| {
            position(r).0 < top && r.editor.cursor.head < anchor
        });
        assert_eq!(reader.editor.cursor.anchor, anchor);
        scroll_frame(&ctx, &mut reader, WINDOW, vec![button(above, false)]);
        ready(&ctx, &mut reader);
        let settled = (position(&reader), reader.editor.cursor.selection());
        for _ in 0..16 {
            scroll_frame(&ctx, &mut reader, WINDOW, vec![]);
        }
        assert_eq!(
            (position(&reader), reader.editor.cursor.selection()),
            settled
        );
        assert!(!reader.documents.display().unwrap().is_dirty());
    }
}

#[test]
fn dragging_beyond_horizontal_text_edges_extends_the_range_of_a_long_line() {
    let text = "0123456789".repeat(500);
    for read_only in [false, true] {
        let (_file, ctx, mut reader) = open(&text, read_only);
        let start = egui::pos2(160.0, 8.0);
        let right = egui::pos2(WINDOW.x + 30.0, start.y);
        scroll_frame(
            &ctx,
            &mut reader,
            WINDOW,
            vec![Event::PointerMoved(start), button(start, true)],
        );
        let anchor = reader.editor.cursor.anchor;
        scroll_frame(&ctx, &mut reader, WINDOW, vec![Event::PointerMoved(right)]);
        wait_for(&ctx, &mut reader, |r| position(r).1 > 6);
        let first = reader.editor.cursor.head;
        wait_for(&ctx, &mut reader, |r| r.editor.cursor.head > first);
        assert!(reader.editor.cursor.head > anchor);
        let left = egui::pos2(-30.0, start.y);
        scroll_frame(&ctx, &mut reader, WINDOW, vec![Event::PointerMoved(left)]);
        wait_for(&ctx, &mut reader, |r| {
            position(r).1 == 0 && r.editor.cursor.head == 0
        });
        scroll_frame(&ctx, &mut reader, WINDOW, vec![button(left, false)]);
        assert_eq!(reader.editor.cursor.selection(), 0..anchor);
    }
}

#[test]
fn triple_click_after_a_far_jump_selects_a_full_line_at_its_u64_offset() {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    crate::test_support::mark_sparse(file.as_file());
    let start = 100u64 << 30;
    let row = "stream word boundary";
    file.as_file().set_len(start + 4096).unwrap();
    file.write_all("start\n".repeat(96).as_bytes()).unwrap();
    file.seek(SeekFrom::Start(start - 1)).unwrap();
    write!(file, "\n{row}\r\nend\n").unwrap();
    let (ctx, mut reader) = open_path(file.path());
    assert!(!reader.documents.display().unwrap().is_editable());
    reader.navigate(Navigation::ScrollToByte(start + 7));
    ready(&ctx, &mut reader);
    let point = point_on_column(&ctx, &mut reader, row, 8.0);
    for _ in 0..3 {
        click(&ctx, &mut reader, point, PointerButton::Primary);
    }
    await_range(&ctx, &mut reader, start..start + row.len() as u64 + 2);
    let output = scroll_frame(&ctx, &mut reader, WINDOW, vec![Event::Copy]);
    assert_clipboard(&output, &format!("{row}\r\n"));
}

#[test]
fn an_immediate_edit_and_save_after_double_click_replace_the_whole_clipped_word() {
    let word = "abcdefgh".repeat(32 * 1024);
    let text = format!("left {word} right\n");
    let (file, ctx, mut reader) = open(&text, false);
    reader.navigate(Navigation::HorizontalTo(200));
    ready(&ctx, &mut reader);
    assert_eq!(position(&reader).1, 200);
    let pos = egui::pos2(220.0, 8.0);
    click(&ctx, &mut reader, pos, PointerButton::Primary);
    scroll_frame(
        &ctx,
        &mut reader,
        WINDOW,
        vec![
            button(pos, true),
            button(pos, false),
            Event::Text("X".into()),
            key_event(Key::S, Modifiers::COMMAND),
        ],
    );
    // 用户可以马上点击别处；已交付的文字和保存请求都应作用于刚才双击的完整单词。
    click(
        &ctx,
        &mut reader,
        egui::pos2(125.0, 8.0),
        PointerButton::Primary,
    );
    wait_for(&ctx, &mut reader, |r| {
        let session = r.documents.display().unwrap();
        session.revision() > 0 && !session.is_dirty()
    });
    let session = reader.documents.display().unwrap();
    let length = session.length().unwrap();
    assert_eq!(session.read_text(0..length).unwrap(), "left X right\n");
    assert_eq!(
        std::fs::read_to_string(file.path()).unwrap(),
        "left X right\n"
    );
    find_input(
        &ctx,
        &mut reader,
        vec![key_event(Key::Z, Modifiers::COMMAND)],
    );
    let session = reader.documents.display().unwrap();
    assert!(session.is_dirty());
    assert_eq!(
        session.read_text(0..session.length().unwrap()).unwrap(),
        text
    );
}

#[test]
fn a_new_click_cancels_the_pending_selection_of_a_giant_line() {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    crate::test_support::mark_sparse(file.as_file());
    file.write_all(b"header\nlong line").unwrap();
    file.as_file().set_len(100_u64 << 30).unwrap();
    let (ctx, mut reader) = open_path(file.path());
    reader.show_line_numbers = true;
    let first = point_on_column(&ctx, &mut reader, "header", 1.0);
    let height = ctx
        .fonts_mut(|fonts| fonts.row_height(&FontId::monospace(FONT_SIZE)))
        .ceil()
        + ROW_PADDING;
    let second = first + egui::vec2(0.0, height);
    for _ in 0..3 {
        click(&ctx, &mut reader, second, PointerButton::Primary);
    }
    assert!(reader.editor.selection_pending());
    let gutter = painted_text(&ctx, &mut reader)
        .into_iter()
        .find(|(text, _)| text == "2")
        .expect("巨行的行号应当可见")
        .1;
    click(&ctx, &mut reader, gutter, PointerButton::Primary);
    assert!(
        reader.editor.selection_pending(),
        "点击行号应保留尚在定位的选区"
    );
    // 把界面时钟推进到提示延迟之后，保留后台的真实文件读取与释放行为。
    let now = ctx.input(|input| input.time);
    frame(
        &ctx,
        &mut reader,
        egui::RawInput {
            time: Some(now + 0.5),
            ..Default::default()
        },
    );
    assert!(
        painted_text(&ctx, &mut reader)
            .into_iter()
            .any(|(text, _)| text == "Resolving selection…")
    );
    click(&ctx, &mut reader, first, PointerButton::Primary);
    assert!(!reader.editor.selection_pending());
    assert!(reader.editor.cursor.selection().is_empty());
    assert!(
        painted_text(&ctx, &mut reader)
            .into_iter()
            .all(|(text, _)| text != "Resolving selection…")
    );
}

#[test]
fn oversized_copy_keeps_the_clipboard_and_starts_no_background_read() {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(b"first\n").unwrap();
    let length = (64 << 20) + 1;
    file.as_file().set_len(length).unwrap();
    for encoding in [TextEncoding::Utf8, TextEncoding::Gb18030] {
        let ctx = egui::Context::default();
        let mut reader = Reader::default();
        reader.load_file(&ctx, file.path().to_owned(), Some(encoding));
        ready(&ctx, &mut reader);
        assert!(!reader.documents.display().unwrap().is_editable());
        reader.editor.cursor.place(0, false);
        reader.editor.cursor.place(length, true);
        reader.editor.active = true;
        let output = scroll_frame(&ctx, &mut reader, WINDOW, vec![Event::Copy]);
        assert!(
            reader
                .notifications
                .message
                .as_deref()
                .unwrap()
                .contains("64 MiB")
        );
        assert_eq!(reader.editor.cursor.selection(), 0..length);
        assert!(!reader.editor.clipboard_read_pending());
        assert!(
            !output
                .platform_output
                .commands
                .iter()
                .any(|c| matches!(c, egui::OutputCommand::CopyText(_)))
        );
    }
}

#[test]
fn copying_an_unindexed_gb_range_leaves_the_ui_free_and_only_delivers_the_latest_copy() {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    crate::test_support::mark_sparse(file.as_file());
    let far = 100_u64 << 30;
    file.write_all(b"fresh\n").unwrap();
    file.seek(SeekFrom::Start(far - 2 * 1024 * 1024)).unwrap();
    // 附近所有高位字节均可当双字节首字节或尾字节，单靠视口窗口无法确认这两个端点。
    file.write_all(&vec![0xc4; 2 * 1024 * 1024 + 128]).unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::default();
    reader.load_file(&ctx, file.path().to_owned(), Some(TextEncoding::Gb18030));
    ready(&ctx, &mut reader);
    let select = |reader: &mut Reader, range: Range<u64>| {
        reader.editor.cursor.place(range.start, false);
        reader.editor.cursor.place(range.end, true);
        reader.editor.active = true;
    };
    select(&mut reader, far..far + 2);
    let output = scroll_frame(&ctx, &mut reader, WINDOW, vec![Event::Copy]);
    assert!(
        !output
            .platform_output
            .commands
            .iter()
            .any(|c| matches!(c, egui::OutputCommand::CopyText(_)))
    );
    assert!(reader.editor.clipboard_read_pending());
    // 旧复制正在远端等边界时，下一次选择和复制当帧就能接收。
    select(&mut reader, 0..5);
    let mut output = scroll_frame(&ctx, &mut reader, WINDOW, vec![Event::Copy]);
    let deadline = Instant::now() + Duration::from_secs(3);
    while reader.editor.clipboard_read_pending() {
        assert!(Instant::now() < deadline);
        assert!(
            !output
                .platform_output
                .commands
                .iter()
                .any(|c| matches!(c, egui::OutputCommand::CopyText(_)))
        );
        output = scroll_frame(&ctx, &mut reader, WINDOW, vec![]);
        thread::yield_now();
    }
    assert_clipboard(&output, "fresh");
    select(&mut reader, far..far + 2);
    scroll_frame(&ctx, &mut reader, WINDOW, vec![Event::Copy]);
    assert!(reader.editor.clipboard_read_pending());
    let other = tempfile::NamedTempFile::new().unwrap();
    reader.open(&ctx, other.path().to_owned());
    assert!(!reader.editor.clipboard_read_pending());
    ready(&ctx, &mut reader);
    let output = scroll_frame(&ctx, &mut reader, WINDOW, vec![]);
    assert!(
        !output
            .platform_output
            .commands
            .iter()
            .any(|c| matches!(c, egui::OutputCommand::CopyText(_)))
    );
    assert!(
        reader.notifications.message.is_none(),
        "{:?}",
        reader.notifications.message
    );
}

#[test]
fn oversized_find_selection_keeps_the_field_empty_and_accepts_manual_input() {
    let needle = "needle";
    let text = format!("{}\n{needle}", "x".repeat(vast::MAX_QUERY_BYTES));
    let (_file, ctx, mut reader) = open(&text, false);
    find_input(
        &ctx,
        &mut reader,
        vec![key_event(Key::A, Modifiers::COMMAND)],
    );
    assert_eq!(reader.editor.cursor.selection(), 0..text.len() as u64);
    find_input(
        &ctx,
        &mut reader,
        vec![key_event(Key::F, Modifiers::COMMAND)],
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let labels = painted_text(&ctx, &mut reader);
        assert!(labels.iter().all(|(label, _)| label != &text));
        if labels
            .iter()
            .any(|(label, _)| label.contains("选区超过查找上限"))
        {
            assert!(labels.iter().any(|(label, _)| label == "Find"));
            break;
        }
        assert!(Instant::now() < deadline, "超长选区未显示查找上限提示");
        thread::sleep(Duration::from_millis(1));
    }
    find_input(&ctx, &mut reader, vec![Event::Text(needle.into())]);
    let end = text.len() as u64;
    await_find(
        &ctx,
        &mut reader,
        vast::SearchStatus::Found(end - needle.len() as u64..end),
    );
    assert!(
        painted_text(&ctx, &mut reader)
            .iter()
            .all(|(label, _)| !label.contains("选区超过查找上限"))
    );
}

#[test]
fn typing_in_the_same_frame_as_find_overrides_the_selection() {
    let (_file, ctx, mut reader) = open("chosen manual", true);
    let start = point_on_column(&ctx, &mut reader, "chosen manual", 0.2);
    let end = point_on_column(&ctx, &mut reader, "chosen manual", 6.2);
    drag_primary(&ctx, &mut reader, start, end);
    await_range(&ctx, &mut reader, 0..6);
    find_input(
        &ctx,
        &mut reader,
        vec![
            key_event(Key::F, Modifiers::COMMAND),
            Event::Text("manual".into()),
        ],
    );
    await_find(&ctx, &mut reader, vast::SearchStatus::Found(7..13));
    assert!(
        painted_text(&ctx, &mut reader)
            .iter()
            .any(|(label, _)| label == "manual")
    );
}
