use super::*;
use egui::{Event, ImeEvent};
use std::{fs, path::Path};

fn opened(contents: &[u8]) -> (tempfile::TempDir, PathBuf, egui::Context, Reader) {
    opened_named("正文.txt", contents)
}

pub(super) fn opened_named(
    name: &str,
    contents: &[u8],
) -> (tempfile::TempDir, PathBuf, egui::Context, Reader) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(name);
    fs::write(&path, contents).unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::default();
    reader.open(&ctx, path.clone());
    ready(&ctx, &mut reader);
    (directory, path, ctx, reader)
}

pub(super) fn contents(reader: &Reader) -> String {
    let session = reader.documents.display().unwrap();
    session.read_text(0..session.length().unwrap()).unwrap()
}

fn wait_for(ctx: &egui::Context, reader: &mut Reader, condition: impl Fn(&Reader) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !condition(reader) {
        assert!(
            Instant::now() < deadline,
            "等待编辑或保存完成超时，提示 {:?}",
            reader.notifications.message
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
fn repeated_backspace_on_chinese_keeps_the_painted_text_and_caret_together() {
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    };

    let file = tempfile::Builder::new().suffix(".java").tempfile().unwrap();
    let original = "// 常\nA甲乙丙丁Z";
    fs::write(file.path(), original).unwrap();
    let pause = Arc::new(AtomicBool::new(false));
    let gate = pause.clone();
    let (stopped, waiting) = mpsc::channel();
    let (resume, resumed) = mpsc::channel();
    let resumed = Mutex::new(resumed);
    let session = Session::open(file.path().into(), move || {
        if thread::current().name() == Some("vast-reader") && gate.swap(false, Ordering::AcqRel) {
            stopped.send(()).unwrap();
            resumed
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
        }
    })
    .unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, None);
    reader.use_session(&ctx, session, true);
    ready(&ctx, &mut reader);
    let size = ctx.content_rect().size();
    wait_for(&ctx, &mut reader, |reader| {
        reader
            .documents
            .display()
            .unwrap()
            .highlight_spans()
            .iter()
            .any(|span| span.range.contains(&3) && span.kind == vast::SyntaxKind::Comment)
    });
    let tail = painted_text(&ctx, &mut reader)
        .into_iter()
        .find(|(text, _)| text == "Z")
        .unwrap()
        .1;
    click(&ctx, &mut reader, tail, egui::PointerButton::Primary);
    reader.editor.cursor.place(original.len() as u64 - 1, false);

    // 阻止下一版视口交付，让退格后的每一帧都可检查，不依赖读线程恰好慢于绘制。
    pause.store(true, Ordering::Release);
    reader.navigate(Navigation::Refresh);
    waiting.recv_timeout(Duration::from_secs(5)).unwrap();
    let mut frames = vec![scroll_frame(&ctx, &mut reader, size, vec![])];
    for repeat in [false, true, true] {
        let backspace = Event::Key {
            key: Key::Backspace,
            physical_key: None,
            pressed: true,
            repeat,
            modifiers: Modifiers::NONE,
        };
        frames.push(scroll_frame(&ctx, &mut reader, size, vec![backspace]));
        frames.push(scroll_frame(&ctx, &mut reader, size, vec![]));
    }
    resume.send(()).unwrap();
    let mut comment = None;
    for frame in &frames {
        let glyph = frame
            .shapes
            .iter()
            .find_map(|item| match &item.shape {
                egui::Shape::Text(t) if t.galley.text() == "常" => {
                    Some((t.pos, t.galley.job.sections[0].format.color))
                }
                _ => None,
            })
            .expect("连续退格的每一帧都应绘制未修改的中文");
        assert_eq!(
            glyph,
            *comment.get_or_insert(glyph),
            "未修改的汉字应保持位置和墨色"
        );
        let block = frame
            .platform_output
            .ime
            .as_ref()
            .expect("连续退格时方块光标应可见")
            .cursor_rect;
        let inverted = frame.shapes.iter().find_map(|item| match &item.shape {
            egui::Shape::Text(t) if item.clip_rect == block => Some(t.galley.text()),
            _ => None,
        });
        assert_eq!(
            inverted,
            Some("Z"),
            "方块光标应与本帧显示的正文属于同一版本"
        );
    }
    ready(&ctx, &mut reader);
    assert_eq!(
        reader.documents.display().unwrap().view().unwrap().rows[1].text,
        "A甲Z"
    );
    assert_eq!(reader.editor.cursor.head, "// 常\nA甲".len() as u64);
}

#[test]
fn block_caret_inverts_the_grapheme_and_covers_one_cell_on_empty_text() {
    let (_directory, _path, ctx, mut reader) = opened("Ae\u{301}界\tZ\n\n".as_bytes());
    let (_, center) = painted_text(&ctx, &mut reader)
        .into_iter()
        .find(|(text, _)| text == "界")
        .unwrap();
    click(&ctx, &mut reader, center, egui::PointerButton::Primary);
    let size = ctx.content_rect().size();
    let cell = ctx.fonts_mut(|fonts| fonts.glyph_width(&FontId::monospace(FONT_SIZE), '0'));
    for theme in [egui::Theme::Light, egui::Theme::Dark] {
        ctx.set_theme(theme);
        for (byte, width, glyph) in [
            (0, 1, Some("A")),
            (1, 1, Some("e\u{301}")),
            (4, 2, Some("界")),
            (7, 1, None),
            (8, 1, Some("Z")),
            (9, 1, None),
            (10, 1, None),
        ] {
            reader.editor.cursor.place(byte, false);
            let output = scroll_frame(&ctx, &mut reader, size, vec![]);
            let block = output.platform_output.ime.unwrap().cursor_rect;
            assert!((block.width() - width as f32 * cell).abs() < 0.01, "{byte}");
            let paper = ctx.style().visuals.panel_fill;
            let fill = output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Rect(r) if r.rect == block => Some(r.fill),
                _ => None,
            });
            assert!(fill.is_some_and(|color| color != paper));
            let in_block = output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if shape.clip_rect == block => {
                    assert_eq!(t.galley.job.sections[0].format.color, paper);
                    Some(t.galley.text())
                }
                _ => None,
            });
            assert_eq!(in_block, glyph);
        }
    }
    reader.editor.cursor.place(4, false);
    find_input(&ctx, &mut reader, vec![Event::Text("新".into())]);
    assert_eq!(contents(&reader), "Ae\u{301}新界\tZ\n\n");
}

#[test]
fn block_caret_clips_a_wide_glyph_at_the_gutter_and_hides_offscreen() {
    let line = format!("a界{}", "x".repeat(300));
    let (_directory, _path, ctx, mut reader) = opened(line.as_bytes());
    reader.show_line_numbers = true;
    let (_, center) = painted_text(&ctx, &mut reader)
        .into_iter()
        .find(|(text, _)| text == "界")
        .unwrap();
    click(&ctx, &mut reader, center, egui::PointerButton::Primary);
    reader.editor.cursor.place(1, false);
    reader.navigate(Navigation::HorizontalTo(2));
    ready(&ctx, &mut reader);
    let size = ctx.content_rect().size();
    let output = scroll_frame(&ctx, &mut reader, size, vec![]);
    let ime = output.platform_output.ime.unwrap();
    let cell = ctx.fonts_mut(|fonts| fonts.glyph_width(&FontId::monospace(FONT_SIZE), '0'));
    assert_eq!(ime.cursor_rect.left(), ime.rect.left());
    assert!((ime.cursor_rect.width() - cell).abs() < 0.01);

    reader.navigate(Navigation::HorizontalTo(3));
    ready(&ctx, &mut reader);
    let output = scroll_frame(&ctx, &mut reader, size, vec![]);
    assert!(output.platform_output.ime.is_none());
}

#[test]
fn composition_selection_history_and_save_use_the_current_document() {
    let (_directory, path, ctx, mut reader) = opened("\u{feff}abc\r\n二".as_bytes());
    ctx.set_theme(egui::Theme::Dark);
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
    let ink = |output: &egui::FullOutput, text: &str| {
        output
            .shapes
            .iter()
            .find_map(|item| match &item.shape {
                egui::Shape::Text(run) if run.galley.text() == text => {
                    Some(run.galley.job.sections[0].format.color)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("缺少绘制片段 {text:?}"))
    };
    let preedit_ink = ink(&output, "he");
    assert_eq!(preedit_ink, ink(&output, "abc"));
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
    ready(&ctx, &mut reader);
    let committed = scroll_frame(&ctx, &mut reader, egui::vec2(900.0, 600.0), vec![]);
    assert_eq!(ink(&committed, "河"), preedit_ink);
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
        !r.documents.display().unwrap().is_dirty()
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
    assert!(!reader.documents.display().unwrap().is_dirty());
    assert!(
        reader
            .notifications
            .message
            .as_ref()
            .unwrap()
            .contains("64 MiB")
    );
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
    expect_title(
        &ctx,
        &mut reader,
        vec![Event::Text("草稿".into())],
        "正文.txt*",
    );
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
    assert!(reader.documents.display().unwrap().is_dirty());
    assert!(reader.files.has_dialog());
    button(&ctx, &mut reader, "Discard Changes");
    ready(&ctx, &mut reader);
    assert_eq!(contents(&reader), "xyz");
    assert_eq!(fs::read_to_string(path).unwrap(), "外部修改");
}

pub(super) fn title_command(out: &egui::FullOutput) -> Option<&str> {
    out.viewport_output[&egui::ViewportId::ROOT]
        .commands
        .iter()
        .find_map(|command| match command {
            egui::ViewportCommand::Title(title) => Some(title.as_str()),
            _ => None,
        })
}

/// 原生标题可能随后台打开或保存结果异步到达，输入事件只发送一次。
pub(super) fn expect_title(
    ctx: &egui::Context,
    reader: &mut Reader,
    mut events: Vec<Event>,
    expected: &str,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let out = scroll_frame(
            ctx,
            reader,
            egui::vec2(900.0, 600.0),
            std::mem::take(&mut events),
        );
        if let Some(title) = title_command(&out) {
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
    expect_title(&ctx, &mut reader, vec![], "大文件.txt");
    assert_eq!(
        reader.documents.display().unwrap().read_only_reason(),
        Some("File exceeds 64 MiB")
    );
    assert!(reader.can_save_as());
    find_input(
        &ctx,
        &mut reader,
        vec![
            Event::Text("修改".into()),
            Event::Paste("粘贴".into()),
            key_event(Key::S, Modifiers::COMMAND),
        ],
    );
    assert!(!reader.documents.display().unwrap().is_dirty());
    assert!(
        reader
            .notifications
            .message
            .as_ref()
            .unwrap()
            .contains("Read-only")
    );
    assert_eq!(fs::metadata(path).unwrap().len(), length);
}

#[test]
fn title_tracks_the_saved_revision_across_edits_undo_redo_and_file_changes() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::default();
    for filename in ["第一份 文件.txt", "第二份.log"] {
        let path = dir.path().join(filename);
        fs::write(&path, b"abc").unwrap();
        reader.open(&ctx, path);
        expect_title(&ctx, &mut reader, vec![], filename);
        ready(&ctx, &mut reader);
        let modified = format!("{filename}*");
        expect_title(&ctx, &mut reader, vec![Event::Text("X".into())], &modified);
        expect_title(
            &ctx,
            &mut reader,
            vec![key_event(Key::Z, Modifiers::COMMAND)],
            filename,
        );
        expect_title(
            &ctx,
            &mut reader,
            vec![key_event(Key::Y, Modifiers::COMMAND)],
            &modified,
        );

        // 先固定旧版本开始保存，再编辑。旧版本写完时仍应显示同一个星号。
        let session = reader.documents.display_mut().unwrap();
        let save = vast::SaveTask::start(session, || {}).unwrap();
        session.replace(0..0, "Y").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(result) = save.poll(session) {
                result.unwrap();
                break;
            }
            assert!(Instant::now() < deadline, "旧版本保存超时");
            thread::sleep(Duration::from_millis(1));
        }
        drop(save);
        let out = scroll_frame(&ctx, &mut reader, egui::vec2(900.0, 600.0), vec![]);
        assert!(title_command(&out).is_none());
        assert!(reader.documents.display().unwrap().is_dirty());
        expect_title(
            &ctx,
            &mut reader,
            vec![key_event(Key::S, Modifiers::COMMAND)],
            filename,
        );
        assert!(!reader.documents.display().unwrap().is_dirty());
    }
    reader.open(&ctx, dir.path().join("不存在.txt"));
    expect_title(&ctx, &mut reader, vec![], "Untitled*");
}

#[test]
fn first_save_binds_the_selected_name_and_preserves_newer_edits_and_history() {
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("路线.md");
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, None);
    expect_title(&ctx, &mut reader, vec![], "Untitled*");
    ready(&ctx, &mut reader);
    find_input(&ctx, &mut reader, vec![Event::Text("# 起点".into())]);
    reader.save_with_dialog(&ctx, || Some(target.clone()));
    expect_title(
        &ctx,
        &mut reader,
        vec![Event::Text("和终点".into())],
        "路线.md*",
    );
    let session = reader.documents.display().unwrap();
    assert_eq!(session.path(), Some(target.as_path()));
    assert!(session.is_dirty() && session.is_highlight_enabled());
    assert_eq!(fs::read_to_string(&target).unwrap(), "# 起点");
    assert_eq!(contents(&reader), "# 起点和终点");
    expect_title(
        &ctx,
        &mut reader,
        vec![key_event(Key::Z, Modifiers::COMMAND)],
        "路线.md",
    );
    expect_title(
        &ctx,
        &mut reader,
        vec![key_event(Key::Y, Modifiers::COMMAND)],
        "路线.md*",
    );
    expect_title(
        &ctx,
        &mut reader,
        vec![key_event(Key::S, Modifiers::COMMAND)],
        "路线.md",
    );
    assert_eq!(fs::read_to_string(target).unwrap(), "# 起点和终点");
}

#[test]
fn closing_an_untitled_document_only_prompts_for_edits() {
    let ctx = egui::Context::default();
    for edited in [false, true] {
        let mut reader = Reader::new(&ctx, None);
        let mut input = egui::RawInput::default();
        if edited {
            input.events.push(Event::Text("草稿".into()));
        }
        input
            .viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .events
            .push(egui::ViewportEvent::Close);
        let output = ctx.run(input, |ctx| reader.show(ctx));
        let cancelled = output.viewport_output[&egui::ViewportId::ROOT]
            .commands
            .iter()
            .any(|command| matches!(command, egui::ViewportCommand::CancelClose));
        assert_eq!(cancelled, edited);
        assert_eq!(reader.files.has_dialog(), edited);
    }
}

#[test]
fn save_as_retargets_a_clean_document_and_ordinary_save_writes_the_new_file() {
    let (directory, original, ctx, mut reader) = opened(b"# Text");
    let target = directory.path().join("副本.md");
    assert!(!reader.document_needs_save() && reader.can_save_as());
    click(
        &ctx,
        &mut reader,
        egui::pos2(120.0, 60.0),
        egui::PointerButton::Secondary,
    );
    let menu = painted_text(&ctx, &mut reader);
    assert!(
        menu.windows(2).any(|pair| {
            pair[0].0 == "Save" && pair[1].0 == "Save As…" && pair[0].1.y < pair[1].1.y
        }),
        "Save As… 应紧跟 Save，当前菜单为 {menu:?}"
    );
    find_input(
        &ctx,
        &mut reader,
        vec![key_event(Key::Escape, Modifiers::NONE)],
    );
    reader.save_as_with_dialog(&ctx, || Some(target.clone()));
    assert!(!reader.can_save_as());
    reader.save_as_with_dialog(&ctx, || panic!("另存进行中应避免再次选择目标"));
    expect_title(&ctx, &mut reader, vec![], "副本.md");
    let session = reader.documents.display().unwrap();
    assert_eq!(session.path(), Some(target.as_path()));
    assert!(session.is_markdown() && !session.is_dirty());
    assert_eq!(fs::read(&target).unwrap(), b"# Text");

    expect_title(
        &ctx,
        &mut reader,
        vec![
            key_event(Key::A, Modifiers::COMMAND),
            Event::Paste("# 新文".into()),
        ],
        "副本.md*",
    );
    expect_title(
        &ctx,
        &mut reader,
        vec![key_event(Key::S, Modifiers::COMMAND)],
        "副本.md",
    );
    assert_eq!(fs::read_to_string(&target).unwrap(), "# 新文");
    assert_eq!(fs::read(original).unwrap(), b"# Text");
}

#[test]
fn save_as_cancel_and_failure_keep_the_original_binding_and_unsaved_text() {
    let (directory, original, ctx, mut reader) = opened(b"base");
    find_input(&ctx, &mut reader, vec![Event::Text("X".into())]);
    reader.save_as_with_dialog(&ctx, || None);
    assert!(reader.notifications.message.is_none());
    let session = reader.documents.display().unwrap();
    assert!(session.is_dirty());
    assert_eq!(session.path(), Some(original.as_path()));
    assert_eq!(contents(&reader), "Xbase");

    let target = directory.path().join("缺少目录").join("副本.txt");
    reader.save_as_with_dialog(&ctx, || Some(target.clone()));
    wait_for(&ctx, &mut reader, |r| {
        r.notifications
            .message
            .as_deref()
            .is_some_and(|text| text.contains("Could not save the file"))
    });
    let session = reader.documents.display().unwrap();
    assert_eq!(session.path(), Some(original.as_path()));
    assert!(session.is_dirty() && reader.can_save_as());
    assert_eq!(contents(&reader), "Xbase");
    assert_eq!(fs::read(original).unwrap(), b"base");
    assert!(!target.exists());
}

#[test]
fn empty_untitled_document_can_be_named_through_save_as() {
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("空白.txt");
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, None);
    ready(&ctx, &mut reader);
    assert!(reader.can_save_as());
    reader.save_as_with_dialog(&ctx, || Some(target.clone()));
    expect_title(&ctx, &mut reader, vec![], "空白.txt");
    let session = reader.documents.display().unwrap();
    assert_eq!(session.path(), Some(target.as_path()));
    assert!(!session.is_dirty());
    assert!(fs::read(target).unwrap().is_empty());
}

#[test]
fn empty_draft_can_be_saved_and_a_cancelled_first_save_abandons_pending_open() {
    let directory = tempfile::tempdir().unwrap();
    let empty = directory.path().join("空白.txt");
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, None);
    ready(&ctx, &mut reader);
    reader.save_with_dialog(&ctx, || Some(empty.clone()));
    expect_title(&ctx, &mut reader, vec![], "空白.txt");
    assert!(fs::read(&empty).unwrap().is_empty());

    let mut reader = Reader::new(&ctx, None);
    ready(&ctx, &mut reader);
    find_input(&ctx, &mut reader, vec![Event::Text("草稿".into())]);
    reader.open(&ctx, empty.clone());
    assert!(reader.files.has_dialog());
    assert!(
        painted_text(&ctx, &mut reader)
            .iter()
            .any(|(text, _)| text == file_actions::UNTITLED_NAME)
    );
    reader.save_with_dialog(&ctx, || None);
    assert!(!reader.files.has_dialog());
    assert!(reader.documents.display().unwrap().path().is_none());
    assert_eq!(contents(&reader), "草稿");
    find_input(&ctx, &mut reader, vec![Event::Text("继续".into())]);
    assert_eq!(contents(&reader), "草稿继续");

    reader.open(&ctx, empty.clone());
    let missing_parent = directory.path().join("不存在").join("草稿.txt");
    reader.save_with_dialog(&ctx, || Some(missing_parent));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !painted_text(&ctx, &mut reader)
        .iter()
        .any(|(label, _)| label.contains("Could not save the file"))
    {
        assert!(
            Instant::now() < deadline,
            "首次保存失败应保留原稿并显示错误"
        );
        thread::sleep(Duration::from_millis(1));
    }
    assert!(reader.files.has_dialog());
    assert!(reader.documents.display().unwrap().path().is_none());
    assert_eq!(contents(&reader), "草稿继续");
    let draft = directory.path().join("草稿.txt");
    reader.save_with_dialog(&ctx, || Some(draft.clone()));
    wait_for(&ctx, &mut reader, |r| !r.files.has_dialog());
    ready(&ctx, &mut reader);
    assert_eq!(fs::read_to_string(draft).unwrap(), "草稿继续");
    assert_eq!(
        reader.documents.display().unwrap().path(),
        Some(empty.as_path())
    );
}
