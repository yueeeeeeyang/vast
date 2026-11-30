use super::*;
use egui::{Event, ImeEvent};
use std::{fs, path::Path};

fn opened(contents: &[u8]) -> (tempfile::TempDir, PathBuf, egui::Context, Reader) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("正文.txt");
    fs::write(&path, contents).unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::default();
    reader.open(&ctx, path.clone());
    ready(&ctx, &mut reader);
    (directory, path, ctx, reader)
}

fn contents(reader: &Reader) -> String {
    let session = reader.session.as_ref().unwrap();
    session.read_text(0..session.length().unwrap()).unwrap()
}

fn wait_for(ctx: &egui::Context, reader: &mut Reader, condition: impl Fn(&Reader) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !condition(reader) {
        assert!(
            Instant::now() < deadline,
            "等待编辑或保存完成超时，提示 {:?}",
            reader.notice
        );
        frame(ctx, reader, egui::RawInput::default());
        thread::sleep(Duration::from_millis(1));
    }
}

fn drop_file(ctx: &egui::Context, reader: &mut Reader, path: &Path) {
    frame(
        ctx,
        reader,
        egui::RawInput {
            dropped_files: vec![egui::DroppedFile {
                path: Some(path.to_owned()),
                ..Default::default()
            }],
            ..Default::default()
        },
    );
}

fn button(ctx: &egui::Context, reader: &mut Reader, label: &str) {
    let (_, position) = painted_text(ctx, reader)
        .into_iter()
        .find(|(text, _)| text == label)
        .unwrap_or_else(|| panic!("缺少按钮 {label}"));
    click(ctx, reader, position, egui::PointerButton::Primary);
}

#[test]
fn horizontal_thumb_tracks_text_insertions_and_undo() {
    let (_directory, _path, ctx, mut reader) = opened(b"x");
    let size = ctx.content_rect().size();
    check_scrollbar_layout(&ctx, &mut reader, size, [false; 2]);
    let input = "y".repeat(reader.dimensions.1);
    find_input(&ctx, &mut reader, vec![Event::Text(input)]);
    check_scrollbar_layout(&ctx, &mut reader, size, [true, false]);
    find_input(
        &ctx,
        &mut reader,
        vec![key_event(Key::Z, Modifiers::COMMAND)],
    );
    assert_eq!(contents(&reader), "x");
    check_scrollbar_layout(&ctx, &mut reader, size, [false; 2]);
}

#[test]
fn composition_selection_history_and_save_use_the_current_document() {
    let (_directory, path, ctx, mut reader) = opened("\u{feff}abc\r\n二".as_bytes());
    let (_, center) = painted_text(&ctx, &mut reader)
        .into_iter()
        .find(|(text, _)| text == "abc")
        .unwrap();
    click(
        &ctx,
        &mut reader,
        center + egui::vec2(20.0, 0.0),
        egui::PointerButton::Primary,
    );
    assert_eq!(reader.editor.cursor.head, 3);
    find_input(
        &ctx,
        &mut reader,
        vec![
            key_event(Key::ArrowLeft, Modifiers::SHIFT),
            Event::Ime(ImeEvent::Enabled),
            Event::Ime(ImeEvent::Preedit("he".into())),
            key_event(Key::Enter, Modifiers::NONE),
        ],
    );
    assert_eq!(reader.editor.cursor.selection(), 2..3);
    assert_eq!(contents(&reader), "abc\r\n二");
    let output = scroll_frame(&ctx, &mut reader, egui::vec2(900.0, 600.0), vec![]);
    assert!(output.platform_output.ime.is_some());
    assert!(
        output.shapes.iter().any(
            |item| matches!(&item.shape, egui::Shape::Text(run) if run.galley.job.text == "he")
        )
    );
    find_input(
        &ctx,
        &mut reader,
        vec![
            Event::Ime(ImeEvent::Commit("河".into())),
            Event::Ime(ImeEvent::Disabled),
            key_event(Key::Enter, Modifiers::NONE),
            Event::Paste("海".into()),
            key_event(Key::Z, Modifiers::COMMAND),
        ],
    );
    assert_eq!(contents(&reader), "ab河\r\n\r\n二");
    find_input(
        &ctx,
        &mut reader,
        vec![
            key_event(Key::Z, Modifiers::COMMAND | Modifiers::SHIFT),
            Event::Text("边".into()),
            key_event(Key::S, Modifiers::COMMAND),
        ],
    );
    wait_for(&ctx, &mut reader, |r| {
        !r.session.as_ref().unwrap().is_dirty()
    });
    assert_eq!(
        fs::read(&path).unwrap(),
        "\u{feff}ab河\r\n海边\r\n二".as_bytes()
    );
}

#[test]
fn native_close_and_file_drop_allow_cancel_and_save_before_leaving() {
    let (directory, path, ctx, mut reader) = opened(b"abc");
    let other = directory.path().join("另一个.txt");
    fs::write(&other, "另一个").unwrap();
    let mut input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(900.0, 600.0))),
        events: vec![Event::Text("河".into())],
        ..Default::default()
    };
    input
        .viewports
        .get_mut(&egui::ViewportId::ROOT)
        .unwrap()
        .events
        .push(egui::ViewportEvent::Close);
    let output = ctx.run(input, |ctx| reader.show(ctx));
    assert!(
        output.viewport_output[&egui::ViewportId::ROOT]
            .commands
            .iter()
            .any(|c| matches!(c, egui::ViewportCommand::CancelClose))
    );
    assert!(reader.files.has_dialog());
    assert_eq!(fs::read(&path).unwrap(), b"abc");
    button(&ctx, &mut reader, "Cancel");
    assert!(!reader.files.has_dialog());
    find_input(&ctx, &mut reader, vec![Event::Text("流".into())]);
    assert_eq!(contents(&reader), "河流abc");
    drop_file(&ctx, &mut reader, &other);
    assert!(reader.files.has_dialog());
    button(&ctx, &mut reader, "Save");
    wait_for(&ctx, &mut reader, |r| !r.files.has_dialog());
    ready(&ctx, &mut reader);
    assert_eq!(contents(&reader), "另一个");
    assert_eq!(fs::read_to_string(path).unwrap(), "河流abc");
}

#[test]
fn rejected_paste_preserves_drag_selection_and_cut_returns_the_original_bytes() {
    let (_directory, _path, ctx, mut reader) = opened("a中bc".as_bytes());
    let (_, center) = painted_text(&ctx, &mut reader)
        .into_iter()
        .find(|(text, _)| text == "中")
        .unwrap();
    let cell = ctx.fonts_mut(|fonts| fonts.glyph_width(&FontId::monospace(FONT_SIZE), '0'));
    let left = center - egui::vec2(cell * 0.6, 0.0);
    let right = center + egui::vec2(cell * 0.6, 0.0);
    let press = |pos, pressed| Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    for events in [
        vec![Event::PointerMoved(left), press(left, true)],
        vec![Event::PointerMoved(right)],
        vec![press(right, false)],
    ] {
        scroll_frame(&ctx, &mut reader, egui::vec2(900.0, 600.0), events);
    }
    assert_eq!(reader.editor.cursor.selection(), 1..4);
    let rejected = scroll_frame(
        &ctx,
        &mut reader,
        egui::vec2(900.0, 600.0),
        vec![
            Event::Paste("x".repeat(vast::EDIT_LIMIT_BYTES as usize)),
            Event::Copy,
        ],
    );
    assert!(
        rejected.platform_output.commands.iter().any(
            |command| matches!(command, egui::OutputCommand::CopyText(value) if value == "中")
        )
    );
    assert_eq!(reader.editor.cursor.selection(), 1..4);
    assert!(!reader.session.as_ref().unwrap().is_dirty());
    assert!(reader.notice.as_ref().unwrap().contains("64 MiB"));
    let cut = scroll_frame(
        &ctx,
        &mut reader,
        egui::vec2(900.0, 600.0),
        vec![Event::Cut],
    );
    assert!(
        cut.platform_output.commands.iter().any(
            |command| matches!(command, egui::OutputCommand::CopyText(value) if value == "中")
        )
    );
    assert_eq!(contents(&reader), "abc");
    find_input(
        &ctx,
        &mut reader,
        vec![key_event(Key::Z, Modifiers::COMMAND)],
    );
    assert_eq!(contents(&reader), "a中bc");
}

#[test]
fn typing_next_to_a_combining_mark_keeps_backspace_on_a_grapheme_boundary() {
    let (_directory, _path, ctx, mut reader) = opened("\u{301}x".as_bytes());
    find_input(
        &ctx,
        &mut reader,
        vec![
            Event::Text("e".into()),
            key_event(Key::Backspace, Modifiers::NONE),
        ],
    );
    assert_eq!(contents(&reader), "x");
    assert_eq!(reader.editor.cursor.head, 0);
}

#[test]
fn conflicted_save_keeps_the_draft_and_pending_open_can_be_discarded() {
    let (directory, path, ctx, mut reader) = opened(b"abc");
    let other = directory.path().join("其他.txt");
    fs::write(&other, b"xyz").unwrap();
    find_input(&ctx, &mut reader, vec![Event::Text("草稿".into())]);
    fs::write(&path, "外部修改").unwrap();
    drop_file(&ctx, &mut reader, &other);
    button(&ctx, &mut reader, "Save");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if painted_text(&ctx, &mut reader)
            .iter()
            .any(|(t, _)| t.contains("Could not save the file"))
        {
            break;
        }
        assert!(Instant::now() < deadline, "未显示保存错误");
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(contents(&reader), "草稿abc");
    assert!(reader.files.has_dialog());
    button(&ctx, &mut reader, "Discard Changes");
    ready(&ctx, &mut reader);
    assert_eq!(contents(&reader), "xyz");
    assert_eq!(fs::read_to_string(path).unwrap(), "外部修改");
}

/// 通过正常窗口输出取得原生标题，覆盖打开结果异步到达的情况。
fn expect_title(ctx: &egui::Context, reader: &mut Reader, expected: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let out = scroll_frame(ctx, reader, egui::vec2(900.0, 600.0), vec![]);
        if let Some(title) = out.viewport_output[&egui::ViewportId::ROOT]
            .commands
            .iter()
            .find_map(|c| match c {
                egui::ViewportCommand::Title(title) => Some(title),
                _ => None,
            })
        {
            assert_eq!(title, expected);
            return;
        }
        assert!(Instant::now() < deadline, "窗口标题未更新为 {expected}");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn oversized_file_uses_its_basename_as_title_and_stays_read_only() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("大文件.txt");
    let length = vast::EDIT_LIMIT_BYTES + 1;
    fs::File::create(&path).unwrap().set_len(length).unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::default();
    reader.open(&ctx, path.clone());
    expect_title(&ctx, &mut reader, "大文件.txt");
    assert_eq!(
        reader.session.as_ref().unwrap().read_only_reason(),
        Some("File exceeds 64 MiB")
    );
    find_input(
        &ctx,
        &mut reader,
        vec![
            Event::Text("修改".into()),
            Event::Paste("粘贴".into()),
            key_event(Key::S, Modifiers::COMMAND),
        ],
    );
    assert!(!reader.session.as_ref().unwrap().is_dirty());
    assert!(reader.notice.as_ref().unwrap().contains("Read-only"));
    assert_eq!(fs::metadata(path).unwrap().len(), length);
}

#[test]
fn title_follows_opened_file_and_is_stable_while_editing_and_saving() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::default();
    for filename in ["第一份 文件.txt", "第二份.log"] {
        let path = dir.path().join(filename);
        fs::write(&path, b"abc").unwrap();
        reader.open(&ctx, path);
        expect_title(&ctx, &mut reader, filename);
        ready(&ctx, &mut reader);
        for event in [
            Event::Text("X".into()),
            key_event(Key::S, Modifiers::COMMAND),
        ] {
            let output = scroll_frame(&ctx, &mut reader, egui::vec2(900.0, 600.0), vec![event]);
            assert!(
                output.viewport_output[&egui::ViewportId::ROOT]
                    .commands
                    .iter()
                    .all(|cmd| !matches!(cmd, egui::ViewportCommand::Title(t) if t != filename))
            );
        }
        wait_for(&ctx, &mut reader, |r| {
            !r.session.as_ref().unwrap().is_dirty()
        });
    }
    reader.open(&ctx, dir.path().join("不存在.txt"));
    expect_title(&ctx, &mut reader, "Vast");
}
