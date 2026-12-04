use super::*;
use egui::{Event, PointerButton};
use std::fs;

const FORMAT: &str = "Format JSON";
const WINDOW: Vec2 = egui::vec2(900.0, 600.0);

/// 通过实际绘制的勾选标记和分隔线检查菜单，然后切换显示模式。
pub(super) fn toggle_format(ctx: &egui::Context, reader: &mut Reader, checked: bool) {
    click(
        ctx,
        reader,
        egui::pos2(120.0, 60.0),
        PointerButton::Secondary,
    );
    let labels = painted_text(ctx, reader);
    let position = |name| {
        labels
            .iter()
            .find(|(label, _)| label == name)
            .unwrap_or_else(|| panic!("缺少菜单项 {name}，当前显示 {labels:?}"))
            .1
    };
    let format = position(FORMAT);
    let open = position("Open File");
    assert!(format.y < open.y && open.y < position("New Window").y);
    let frame = scroll_frame(ctx, reader, WINDOW, vec![]);
    assert!(
        frame.shapes.iter().any(|item| matches!(
            &item.shape, egui::Shape::LineSegment { points: [a, b], .. }
                if a.y == b.y && format.y < a.y && a.y < open.y && a.x < format.x && b.x > format.x
        )),
        "JSON 选项与文件操作应有分隔线"
    );
    let checkmark = frame.shapes.iter().any(|item| match &item.shape {
        egui::Shape::Path(path) => matches!(path.points.as_slice(), [a, b, c]
            if a.x < b.x && b.x < c.x && a.y < b.y && b.y > c.y
            && c.x < format.x && (a.y - format.y).abs() < 4.0),
        _ => false,
    });
    assert_eq!(checkmark, checked);
    click(ctx, reader, format, PointerButton::Primary);
}

#[test]
fn moving_a_dirty_json_to_trash_preserves_source_undo_and_asks_for_a_new_save_path() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("草稿目录");
    fs::create_dir(&folder).unwrap();
    let path = folder.join("data.json");
    fs::write(&path, r#"{"n":1}"#).unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(path.clone()));
    // 在首帧前先改动已读入的文本，使默认格式化视图使用有修改的版本。
    let deadline = Instant::now() + Duration::from_secs(5);
    let source = reader.documents.source_mut().unwrap();
    while !source.is_editable() {
        source.poll();
        assert!(
            source.error().is_none() && Instant::now() < deadline,
            "{:?}",
            source.error()
        );
        thread::yield_now();
    }
    source.replace(5..6, "2").unwrap();
    markdown_modes::await_label(&ctx, &mut reader, r#"  "n": 2"#);
    // 用临时目录内的移动模拟系统回收成功的回调，正常测试不写入用户的回收站。
    fs::rename(&folder, dir.path().join("已移走")).unwrap();
    reader.on_tree_trashed(&ctx, &folder);
    let source = reader.documents.display_mut().unwrap();
    assert!(source.path().is_none() && source.is_editable() && source.is_dirty());
    assert_eq!(source.read_text(0..7).unwrap(), r#"{"n":2}"#);
    assert!(source.undo().unwrap().is_some());
    assert_eq!(source.read_text(0..7).unwrap(), r#"{"n":1}"#);
    assert!(source.is_dirty(), "失去原路径后，撤销仍要提示保存");
    assert!(source.redo().unwrap().is_some());
    reader.save_with_dialog(&ctx, || None);
    assert!(!path.exists());
    let new_path = dir.path().join("保留.txt");
    reader.save_with_dialog(&ctx, || Some(new_path.clone()));
    assert!(reader.has_write_under(&new_path));
    assert!(!reader.has_write_under(&folder));
    while reader.has_write_under(&new_path) {
        frame(&ctx, &mut reader, Default::default());
        assert!(Instant::now() < deadline);
        thread::yield_now();
    }
    assert_eq!(reader.documents.path(), Some(new_path.as_path()));
    assert!(!reader.has_write_under(&new_path));
    assert_eq!(fs::read_to_string(new_path).unwrap(), r#"{"n":2}"#);
    assert!(!path.exists());
}

#[test]
fn formatted_json_is_a_display_choice_and_save_as_writes_the_original_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("数据.JSON");
    let original = r#"{"z":[2,1],"a":"ok"}"#;
    fs::write(&path, original).unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(path.clone()));
    let row = markdown_modes::await_label(&ctx, &mut reader, r#"  "z": ["#);
    assert!(row.y < markdown_modes::await_label(&ctx, &mut reader, "    2,").y);
    assert!(!reader.documents.display().unwrap().is_editable());
    click(&ctx, &mut reader, row, PointerButton::Primary);
    find_input(&ctx, &mut reader, vec![Event::Paste("test".into())]);
    assert!(!reader.documents.source().unwrap().is_dirty());
    let labels = painted_text(&ctx, &mut reader);
    assert!(
        labels
            .iter()
            .any(|(label, _)| label == path.to_str().unwrap())
    );
    assert!(labels.iter().all(|(label, _)| label != original));
    toggle_format(&ctx, &mut reader, true);
    let source = markdown_modes::await_label(&ctx, &mut reader, original);
    assert!(!reader.documents.display().unwrap().is_dirty());
    assert_eq!(fs::read_to_string(&path).unwrap(), original);

    let edited = r#"{"b":2,"a":1}"#;
    click(&ctx, &mut reader, source, PointerButton::Primary);
    find_input(
        &ctx,
        &mut reader,
        vec![
            key_event(Key::A, Modifiers::COMMAND),
            Event::Paste(edited.into()),
        ],
    );
    markdown_modes::await_label(&ctx, &mut reader, edited);
    toggle_format(&ctx, &mut reader, false);
    markdown_modes::await_label(&ctx, &mut reader, r#"  "b": 2,"#);
    assert!(reader.documents.source().unwrap().is_dirty());
    reader.open(&ctx, dir.path().join("其他.txt"));
    let cancel = markdown_modes::await_label(&ctx, &mut reader, "Cancel");
    assert!(reader.files.has_dialog());
    click(&ctx, &mut reader, cancel, PointerButton::Primary);
    assert!(!reader.files.has_dialog());
    let copy = dir.path().join("副本.json");
    reader.save_as_with_dialog(&ctx, || Some(copy.clone()));
    markdown_modes::await_label(&ctx, &mut reader, copy.to_str().unwrap());
    assert_eq!(fs::read_to_string(&copy).unwrap(), edited);
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
}

#[test]
fn vertical_thumb_uses_formatted_json_rows_and_disappears_in_single_line_source() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rows.json");
    let raw = format!("[{}]", vec!["0"; 120].join(","));
    fs::write(&path, raw).unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(path));
    markdown_modes::await_label(&ctx, &mut reader, "  0,");
    let row_height = ctx
        .fonts_mut(|fonts| fonts.row_height(&FontId::monospace(FONT_SIZE)))
        .ceil()
        + ROW_PADDING;
    let size = egui::vec2(WINDOW.x, 16.0 * row_height + STATUS_BAR_HEIGHT);
    check_scrollbar_layout(&ctx, &mut reader, size, [false, true]);
    let output = scroll_frame(&ctx, &mut reader, size, vec![]);
    let track = painted_thumb_areas(&output)[1].unwrap();
    let height = thumb_in_area(&output, track).height();
    assert!((height - track.height() * 16.0 / 122.0).abs() < 0.01);

    toggle_format(&ctx, &mut reader, true);
    check_scrollbar_layout(&ctx, &mut reader, size, [true, false]);
}

#[test]
fn malformed_json_shows_the_problem_and_can_be_corrected_in_source() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("invalid.json");
    let invalid = r#"{"broken":]"#;
    fs::write(&path, invalid).unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(path.clone()));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let labels = painted_text(&ctx, &mut reader);
        if labels
            .iter()
            .any(|(label, _)| label.starts_with("无法格式化 JSON"))
            && labels.iter().any(|(label, _)| label == invalid)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "无效 JSON 应显示错误和原文，当前显示 {labels:?}"
        );
        thread::sleep(Duration::from_millis(1));
    }
    let source = markdown_modes::await_label(&ctx, &mut reader, invalid);
    click(&ctx, &mut reader, source, PointerButton::Primary);
    let valid = r#"{"fixed":true}"#;
    find_input(
        &ctx,
        &mut reader,
        vec![
            key_event(Key::A, Modifiers::COMMAND),
            Event::Paste(valid.into()),
        ],
    );
    markdown_modes::await_label(&ctx, &mut reader, valid);
    toggle_format(&ctx, &mut reader, false);
    markdown_modes::await_label(&ctx, &mut reader, r#"  "fixed": true"#);
    assert_eq!(fs::read_to_string(path).unwrap(), invalid);
}

#[test]
fn other_json_highlight_extensions_keep_their_source_menu() {
    let dir = tempfile::tempdir().unwrap();
    for name in [
        "rows.jsonl",
        "rows.ndjson",
        "comments.jsonc",
        "map.geojson",
        "code.ipynb",
    ] {
        let path = dir.path().join(name);
        let line = r#"{"name":"test"}"#;
        fs::write(&path, line).unwrap();
        let ctx = egui::Context::default();
        let mut reader = Reader::new(&ctx, Some(path));
        let source = markdown_modes::await_label(&ctx, &mut reader, line);
        click(&ctx, &mut reader, source, PointerButton::Secondary);
        let labels = painted_text(&ctx, &mut reader);
        assert!(labels.iter().any(|(label, _)| label == "Open File"));
        assert!(labels.iter().all(|(label, _)| label != FORMAT), "{name}");
    }
}

#[test]
fn opening_another_json_restores_its_default_formatted_view() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("first.json");
    let second = dir.path().join("second.json");
    let raw = r#"{"n":11}"#;
    fs::write(&first, raw).unwrap();
    fs::write(&second, r#"{"n":22}"#).unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(first));
    markdown_modes::await_label(&ctx, &mut reader, r#"  "n": 11"#);
    toggle_format(&ctx, &mut reader, true);
    markdown_modes::await_label(&ctx, &mut reader, raw);
    reader.open(&ctx, second);
    markdown_modes::await_label(&ctx, &mut reader, r#"  "n": 22"#);
}

#[test]
fn saving_from_formatted_utf16_json_keeps_source_encoding_bom_and_crlf() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("编码.json");
    let original = "{\r\n\"name\":\"名\",\r\n\"n\":1\r\n}\r\n";
    let utf16 = |text: &str| {
        [0xff, 0xfe]
            .into_iter()
            .chain(text.encode_utf16().flat_map(u16::to_le_bytes))
            .collect::<Vec<_>>()
    };
    fs::write(&path, utf16(original)).unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(path.clone()));
    markdown_modes::await_label(&ctx, &mut reader, r#"  "n": 1"#);
    let status = painted_text(&ctx, &mut reader);
    for field in ["UTF-16LE BOM", "CRLF"] {
        assert!(status.iter().any(|(label, _)| label == field), "{status:?}");
    }

    toggle_format(&ctx, &mut reader, true);
    markdown_modes::await_label(&ctx, &mut reader, r#""n":1"#);
    let at = original.split_once('1').unwrap().0.encode_utf16().count() as u64 * 2;
    reader
        .documents
        .display_mut()
        .unwrap()
        .replace(at..at + 2, "2")
        .unwrap();
    markdown_modes::await_label(&ctx, &mut reader, r#""n":2"#);
    toggle_format(&ctx, &mut reader, false);
    markdown_modes::await_label(&ctx, &mut reader, r#"  "n": 2"#);
    find_input(
        &ctx,
        &mut reader,
        vec![key_event(Key::S, Modifiers::COMMAND)],
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while reader.documents.source().unwrap().is_dirty() {
        painted_text(&ctx, &mut reader);
        assert!(
            Instant::now() < deadline,
            "保存原编码的源文档超时：{:?}",
            reader.notifications.message
        );
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(fs::read(path).unwrap(), utf16(&original.replace('1', "2")));
}

/// 在源码编辑区产生真实撤销记录，随后由测试切回格式化视图。
fn replace_json_source(ctx: &egui::Context, window: &mut Reader, original: &str, updated: &str) {
    markdown_modes::await_label(ctx, window, "JSON 预览");
    toggle_format(ctx, window, true);
    let source = markdown_modes::await_label(ctx, window, original);
    click(ctx, window, source, PointerButton::Primary);
    find_input(
        ctx,
        window,
        vec![
            key_event(Key::A, Modifiers::COMMAND),
            Event::Paste(updated.into()),
        ],
    );
    markdown_modes::await_label(ctx, window, updated);
}

#[test]
fn leaving_json_preview_restores_source_selection_direction_undo_and_display_preferences() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("selection.json");
    let original = r#"{"value":"old"}"#;
    let edited = r#"{"value":"updated"}"#;
    fs::write(&path, original).unwrap();
    let ctx = egui::Context::default();
    let mut window = Reader::new(&ctx, Some(path));
    replace_json_source(&ctx, &mut window, original, edited);
    find_input(
        &ctx,
        &mut window,
        vec![key_event(Key::ArrowLeft, Modifiers::SHIFT); 3],
    );
    let cursor = window.editor.cursor.clone();
    assert_eq!(
        (cursor.anchor, cursor.head),
        (edited.len() as u64, edited.len() as u64 - 3)
    );

    toggle_format(&ctx, &mut window, false);
    let preview = markdown_modes::await_label(&ctx, &mut window, r#"  "value": "updated""#);
    let cell = ctx.fonts_mut(|fonts| fonts.glyph_width(&editor_font(), '0'));
    drag_primary(
        &ctx,
        &mut window,
        preview - egui::vec2(cell * 3.0, 0.0),
        preview + egui::vec2(cell * 2.0, 0.0),
    );
    let display_selection = window.editor.cursor.selection();
    assert!(!display_selection.is_empty());
    assert_ne!(display_selection, cursor.selection());
    let previous_highlighting = window.documents.display().unwrap().is_highlight_enabled();
    for (label, point) in [
        ("Word Wrap", egui::pos2(330.0, 170.0)),
        ("Syntax Highlighting", egui::pos2(550.0, 170.0)),
    ] {
        click(&ctx, &mut window, point, PointerButton::Secondary);
        let toggle = markdown_modes::await_label(&ctx, &mut window, label);
        click(&ctx, &mut window, toggle, PointerButton::Primary);
        frame(&ctx, &mut window, Default::default());
    }
    toggle_format(&ctx, &mut window, true);
    markdown_modes::await_label(&ctx, &mut window, edited);
    assert_eq!(
        (window.editor.cursor.anchor, window.editor.cursor.head),
        (cursor.anchor, cursor.head)
    );
    let source = window.documents.source().unwrap();
    assert!(source.word_wrap());
    assert_ne!(source.is_highlight_enabled(), previous_highlighting);
    find_input(
        &ctx,
        &mut window,
        vec![key_event(Key::Z, Modifiers::COMMAND)],
    );
    markdown_modes::await_label(&ctx, &mut window, original);
    assert!(!window.documents.source().unwrap().is_dirty());
}

#[test]
fn native_window_close_saves_unformatted_source_after_cancelled_close_in_preview() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("close.json");
    let original = r#"{"n":1}"#;
    let edited = r#"{"n":2,"extra":true}"#;
    fs::write(&path, original).unwrap();
    let ctx = egui::Context::default();
    let mut window = Reader::new(&ctx, Some(path.clone()));
    replace_json_source(&ctx, &mut window, original, edited);
    toggle_format(&ctx, &mut window, false);
    markdown_modes::await_label(&ctx, &mut window, r#"  "extra": true"#);
    assert!(splits::window_close_is_intercepted(&ctx, &mut window));
    let cancel = markdown_modes::await_label(&ctx, &mut window, "Cancel");
    click(&ctx, &mut window, cancel, PointerButton::Primary);
    assert!(window.documents.is_formatted_json());
    assert!(window.documents.source().unwrap().is_dirty());
    assert_eq!(fs::read_to_string(&path).unwrap(), original);

    assert!(splits::window_close_is_intercepted(&ctx, &mut window));
    let save = markdown_modes::await_label(&ctx, &mut window, "Save");
    click(&ctx, &mut window, save, PointerButton::Primary);
    let deadline = Instant::now() + Duration::from_secs(5);
    while window.files.has_dialog() || window.documents.source().unwrap().is_dirty() {
        assert!(Instant::now() < deadline, "关闭前未完成原文保存");
        frame(&ctx, &mut window, Default::default());
        thread::yield_now();
    }
    assert_eq!(fs::read_to_string(&path).unwrap(), edited);
    assert!(!splits::window_close_is_intercepted(&ctx, &mut window));
}
