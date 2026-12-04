use super::*;

/// 只检查底部实际绘制的文字及位置，避免将正文中相同的字符串误作状态。
fn drawn_fields(ctx: &egui::Context, reader: &mut Reader, size: Vec2) -> Vec<(String, Rect, bool)> {
    frame_fields(&scroll_frame(ctx, reader, size, vec![]), size)
}

fn frame_fields(output: &egui::FullOutput, size: Vec2) -> Vec<(String, Rect, bool)> {
    let mut items: Vec<_> = output
        .shapes
        .iter()
        .filter_map(|item| {
            let egui::Shape::Text(text) = &item.shape else {
                return None;
            };
            let rect = text.galley.rect.translate(text.pos.to_vec2());
            let visible = rect.intersect(item.clip_rect);
            (visible.is_positive() && visible.center().y >= size.y - STATUS_BAR_HEIGHT)
                .then(|| (text.galley.job.text.clone(), rect, text.galley.elided))
        })
        .collect();
    items.sort_by(|a, b| a.1.left().total_cmp(&b.1.left()));
    items
}

fn check_status_while_typing(suffix: &str) {
    use std::sync::{
        Arc, RwLock,
        atomic::{AtomicUsize, Ordering},
    };

    let file = tempfile::Builder::new().suffix(suffix).tempfile().unwrap();
    std::fs::write(file.path(), "// heading\nint n").unwrap();
    let gate = Arc::new(RwLock::new(()));
    let paused = gate.read().unwrap();
    let worker_gate = Arc::clone(&gate);
    let views = Arc::new(AtomicUsize::new(0));
    let delivered = Arc::clone(&views);
    // Java 首次着色发布后暂停后台分析，普通文本始终只等视口。两者都在视口交付后再检查一帧。
    let session = Session::open(file.path().into(), move || match thread::current().name() {
        Some("vast-highlight") => drop(worker_gate.write().unwrap()),
        Some("vast-reader") => {
            delivered.fetch_add(1, Ordering::Release);
        }
        _ => {}
    })
    .unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, None);
    reader.use_session(&ctx, session, true);
    ready(&ctx, &mut reader);
    let size = ctx.content_rect().size();
    let deadline = Instant::now() + Duration::from_secs(5);
    if suffix == ".java" {
        while reader
            .documents
            .display()
            .unwrap()
            .highlight_spans()
            .is_empty()
        {
            scroll_frame(&ctx, &mut reader, size, vec![]);
            assert!(Instant::now() < deadline, "等待初始着色超时");
            thread::yield_now();
        }
    }
    let (_, line) = painted_text(&ctx, &mut reader)
        .into_iter()
        .find(|(text, _)| text == "int n")
        .unwrap();
    click(
        &ctx,
        &mut reader,
        line + egui::vec2(80.0, 0.0),
        egui::PointerButton::Primary,
    );
    let initial = scroll_frame(&ctx, &mut reader, size, vec![]);
    let original_fields = frame_fields(&initial, size);
    let check = |frame: &egui::FullOutput| {
        let body = frame
            .shapes
            .iter()
            .find_map(|item| match &item.shape {
                egui::Shape::Text(shape) if shape.galley.text().starts_with("int n") => {
                    Some(shape.galley.text())
                }
                _ => None,
            })
            .expect("应绘制光标所在的第二行");
        let fields = frame_fields(frame, size);
        let position = &fields.last().unwrap().0;
        assert_eq!(
            position,
            &format!("Ln2 Col{}", body.len() + 1),
            "正文仍绘制 {body:?} 时的光标位置"
        );
        assert_eq!(
            &fields[1..5],
            &original_fields[1..5],
            "等宽列号变化不应挪动模式、编码、行尾或语言字段"
        );
        body == "int nxy"
    };
    check(&initial);
    for input in ["x", "y"] {
        let previous = views.load(Ordering::Acquire);
        check(&scroll_frame(
            &ctx,
            &mut reader,
            size,
            vec![egui::Event::Text(input.into())],
        ));
        while views.load(Ordering::Acquire) == previous {
            assert!(Instant::now() < deadline, "等待编辑后视口超时");
            thread::sleep(Duration::from_millis(1));
        }
        check(&scroll_frame(&ctx, &mut reader, size, vec![]));
    }
    drop(paused);
    while !check(&scroll_frame(&ctx, &mut reader, size, vec![])) {
        assert!(Instant::now() < deadline, "未绘制最后一次输入");
        thread::sleep(Duration::from_millis(1));
    }
    // 状态刚显示第二行，在同一帧点击第一行末并提交全宽汉字。
    let (_, line) = painted_text(&ctx, &mut reader)
        .into_iter()
        .find(|(text, _)| text == "// heading")
        .unwrap();
    let pos = line + egui::vec2(80.0, 0.0);
    let button = |pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    let frame = scroll_frame(
        &ctx,
        &mut reader,
        size,
        vec![
            egui::Event::PointerMoved(pos),
            button(true),
            button(false),
            egui::Event::Ime(egui::ImeEvent::Commit("中".into())),
        ],
    );
    assert_eq!(frame_fields(&frame, size).last().unwrap().0, "Ln1 Col11");
    ready(&ctx, &mut reader);
    assert_eq!(
        drawn_fields(&ctx, &mut reader, size).last().unwrap().0,
        "Ln1 Col13"
    );
}

#[test]
fn status_follows_the_painted_caret_while_typing_plain_text() {
    check_status_while_typing(".txt");
}

#[test]
fn status_follows_the_painted_caret_while_edit_highlighting_is_pending() {
    check_status_while_typing(".java");
}

fn fields(ctx: &egui::Context, reader: &mut Reader) -> Vec<String> {
    drawn_fields(ctx, reader, egui::vec2(1400.0, 600.0))
        .into_iter()
        .map(|(label, _, _)| label)
        .collect()
}

/// 取最终字形顶点，计入 egui 填入的默认字色和禁用控件的透明度。
fn drawn_ink(ctx: &egui::Context, text: egui::epaint::ClippedShape) -> egui::Color32 {
    let primitive = ctx
        .tessellate(vec![text], ctx.pixels_per_point())
        .pop()
        .unwrap();
    let egui::epaint::Primitive::Mesh(mesh) = primitive.primitive else {
        panic!("状态文字应绘制为字形网格");
    };
    mesh.vertices
        .iter()
        .find(|v| v.uv != egui::epaint::WHITE_UV)
        .unwrap()
        .color
}

fn click_status_field(ctx: &egui::Context, reader: &mut Reader, field: &str) {
    let (_, bounds, _) = drawn_fields(ctx, reader, egui::vec2(900.0, 600.0))
        .into_iter()
        .find(|(label, _, _)| label == field)
        .unwrap_or_else(|| panic!("状态栏缺少 {field}"));
    click(ctx, reader, bounds.center(), egui::PointerButton::Primary);
}

/// 从状态栏打开弹层并实际点选，排除状态栏本身可能同名的字段。
fn change_language(ctx: &egui::Context, reader: &mut Reader, current: &str, choice: &str) {
    click_status_field(ctx, reader, current);
    let offered = painted_text(ctx, reader);
    let (_, pos) = offered
        .iter()
        .find(|(label, pos)| label == choice && pos.y < 600.0 - STATUS_BAR_HEIGHT)
        .unwrap_or_else(|| panic!("高亮语言菜单缺少 {choice}：{offered:?}"));
    click(ctx, reader, *pos, egui::PointerButton::Primary);
}

#[test]
fn status_language_switches_plain_text_and_auto_with_each_panes_own_choice() {
    use vast::{LanguageMode, SyntaxLanguage};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("example.c");
    std::fs::write(&path, "int count = 42;").unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(path));
    ready(&ctx, &mut reader);
    assert!(fields(&ctx, &mut reader).iter().any(|s| s == "C"));
    change_language(&ctx, &mut reader, "C", "Python");
    assert_eq!(
        reader.documents.display().unwrap().line_comment_prefix(),
        Some("#")
    );
    let left = reader.active;
    splits::choose_split(&ctx, &mut reader, egui::pos2(90.0, 70.0), "Right");
    ready(&ctx, &mut reader);
    let right = reader.active;
    assert_ne!(left, right);
    change_language(&ctx, &mut reader, "Plain Text", "Go");
    click(
        &ctx,
        &mut reader,
        egui::pos2(75.0, 40.0),
        egui::PointerButton::Primary,
    );
    assert_eq!(reader.active, left);
    assert_eq!(
        reader.documents.display().unwrap().language_mode(),
        LanguageMode::Manual(SyntaxLanguage::Python)
    );
    change_language(&ctx, &mut reader, "Python", "Plain Text");
    let session = reader.documents.display().unwrap();
    assert!(session.highlight_spans().is_empty() && !session.is_highlight_enabled());
    change_language(&ctx, &mut reader, "Plain Text", "Auto Detect");
    let session = reader.documents.display().unwrap();
    assert_eq!(session.language_mode(), LanguageMode::Auto);
    assert_eq!(session.highlight_language(), Some(SyntaxLanguage::C));
    assert!(!session.is_dirty());
    click(
        &ctx,
        &mut reader,
        egui::pos2(800.0, 40.0),
        egui::PointerButton::Primary,
    );
    assert_eq!(reader.active, right);
    assert!(fields(&ctx, &mut reader).iter().any(|s| s == "Go"));
    let path = dir.path().join("example.ts");
    std::fs::write(&path, "export {};").unwrap();
    reader.open(&ctx, path);
    ready(&ctx, &mut reader);
    assert!(fields(&ctx, &mut reader).iter().any(|s| s == "TypeScript"));
}

#[test]
fn json_format_and_encoding_reopen_preserve_the_manual_language() {
    use vast::{LanguageMode, SyntaxLanguage};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("view.json");
    std::fs::write(&path, r#"{"n":42}"#).unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(path));
    markdown_modes::await_label(&ctx, &mut reader, "JSON 预览");
    ready(&ctx, &mut reader);
    change_language(&ctx, &mut reader, "JSON", "JSONC");
    let mode = LanguageMode::Manual(SyntaxLanguage::Jsonc);
    assert_eq!(reader.documents.display().unwrap().language_mode(), mode);
    click_status_field(&ctx, &mut reader, "UTF-8");
    let (_, pos) = painted_text(&ctx, &mut reader)
        .into_iter()
        .find(|(label, _)| label == "GBK")
        .unwrap();
    click(&ctx, &mut reader, pos, egui::PointerButton::Primary);
    markdown_modes::await_label(&ctx, &mut reader, "JSON 预览");
    ready(&ctx, &mut reader);
    assert_eq!(reader.documents.source().unwrap().language_mode(), mode);
    assert_eq!(reader.documents.display().unwrap().language_mode(), mode);
    json_display::toggle_format(&ctx, &mut reader, true);
    assert!(!reader.documents.is_formatted_json());
    assert!(fields(&ctx, &mut reader).iter().any(|s| s == "JSONC"));
}

#[test]
fn status_encoding_reopens_the_original_file_in_source_and_json_preview() {
    let dir = tempfile::tempdir().unwrap();
    let original = r#"{"value":"©"}"#;
    for name in ["示例.txt", "示例.json"] {
        let path = dir.path().join(name);
        std::fs::write(&path, original).unwrap();
        let ctx = egui::Context::default();
        let mut reader = Reader::new(&ctx, Some(path.clone()));
        ready(&ctx, &mut reader);
        if reader.is_json_file() {
            markdown_modes::await_label(&ctx, &mut reader, "JSON 预览");
            assert!(reader.documents.is_formatted_json());
        }
        click_status_field(&ctx, &mut reader, "UTF-8");
        let menu = painted_text(&ctx, &mut reader);
        for name in ["UTF-8", "UTF-16LE", "UTF-16BE", "GBK", "GB18030"] {
            assert!(
                menu.iter()
                    .any(|(label, pos)| label == name && pos.y < 600.0 - STATUS_BAR_HEIGHT),
                "状态栏的编码菜单缺少 {name}"
            );
        }
        let (_, gbk) = menu.iter().find(|(label, _)| label == "GBK").unwrap();
        // 在打开菜单后模拟其他程序改写文件，必须从磁盘读取最新字节才能看到新增字段。
        let disk_text = if reader.is_json_file() {
            original
        } else {
            let changed = r#"{"value":"©","updated":true}"#;
            std::fs::write(&path, changed).unwrap();
            changed
        };
        click(&ctx, &mut reader, *gbk, egui::PointerButton::Primary);
        ready(&ctx, &mut reader);
        assert!(
            !painted_text(&ctx, &mut reader)
                .iter()
                .any(|(label, _)| label == "GB18030")
        );
        if reader.is_json_file() {
            markdown_modes::await_label(&ctx, &mut reader, "JSON 预览");
            ready(&ctx, &mut reader);
            assert_eq!(
                reader.documents.display().unwrap().view().unwrap().rows[1].text,
                r#"  "value": "漏""#
            );
        }
        assert_eq!(fields(&ctx, &mut reader)[2], "GBK");
        let source = reader.documents.source().unwrap();
        assert_eq!(source.path(), Some(path.as_path()));
        assert_eq!(
            source.read_text(0..source.length().unwrap()).unwrap(),
            disk_text.replace('©', "漏")
        );
        assert!(!source.is_dirty());
        assert_eq!(std::fs::read(path).unwrap(), disk_text.as_bytes());
    }
}

#[test]
fn status_encoding_protects_untitled_files_and_utf16_bom() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let body = [0xff, 0xfe, b'A', 0];
    std::fs::write(file.path(), body).unwrap();
    for (path, encoding) in [
        (None, "UTF-8"),
        (Some(file.path().to_owned()), "UTF-16LE BOM"),
    ] {
        let ctx = egui::Context::default();
        let mut reader = Reader::new(&ctx, path.clone());
        ready(&ctx, &mut reader);
        click_status_field(&ctx, &mut reader, encoding);
        assert!(
            !painted_text(&ctx, &mut reader)
                .iter()
                .any(|(label, _)| label == "GBK")
        );
        assert_eq!(fields(&ctx, &mut reader)[2], encoding);
        assert_eq!(reader.documents.source().unwrap().path(), path.as_deref());
    }
    assert_eq!(std::fs::read(file.path()).unwrap(), body);
}

#[test]
fn status_encoding_keeps_unsaved_changes() {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), "saved").unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(file.path().to_owned()));
    ready(&ctx, &mut reader);
    find_input(&ctx, &mut reader, vec![egui::Event::Text("前缀".into())]);
    ready(&ctx, &mut reader);
    click_status_field(&ctx, &mut reader, "UTF-8");
    assert!(
        !painted_text(&ctx, &mut reader)
            .iter()
            .any(|(label, _)| label == "GBK")
    );
    let source = reader.documents.source().unwrap();
    assert!(source.is_dirty());
    assert_eq!(
        source.read_text(0..source.length().unwrap()).unwrap(),
        "前缀saved"
    );
    assert_eq!(std::fs::read(file.path()).unwrap(), b"saved");
}

fn reopen_from_encoding_menu(ctx: &egui::Context, reader: &mut Reader, name: &str) {
    click(
        ctx,
        reader,
        egui::pos2(240.0, 90.0),
        egui::PointerButton::Secondary,
    );
    let menu_item = |reader: &mut Reader, label: &str| {
        let labels = painted_text(ctx, reader);
        labels
            .iter()
            .find(|(text, _)| text == label)
            .unwrap_or_else(|| panic!("缺少菜单项 {label}，现有标签 {labels:?}"))
            .1
    };
    let switch = menu_item(reader, "Reopen with Encoding");
    for _ in 0..20 {
        scroll_frame(
            ctx,
            reader,
            egui::vec2(900.0, 600.0),
            vec![egui::Event::PointerMoved(switch)],
        );
    }
    let choice = menu_item(reader, name);
    click(ctx, reader, choice, egui::PointerButton::Primary);
    ready(ctx, reader);
}

#[test]
fn utf16_reopen_from_menu_edits_graphemes_and_exports_the_unsaved_version() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Source.txt");
    let copy = dir.path().join("Copy.txt");
    let content = "甲\r\n👩‍💻e\u{301}";
    let bytes: Vec<_> = content.encode_utf16().flat_map(u16::to_be_bytes).collect();
    std::fs::write(&path, &bytes).unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(path.clone()));
    ready(&ctx, &mut reader);
    reopen_from_encoding_menu(&ctx, &mut reader, "UTF-16BE");
    assert_eq!(
        &fields(&ctx, &mut reader)[1..4],
        ["Editable", "UTF-16BE", "CRLF"]
    );
    find_input(
        &ctx,
        &mut reader,
        vec![key_event(Key::A, Modifiers::COMMAND)],
    );
    assert_eq!(
        reader.editor.cursor.selection(),
        0..20,
        "全选 {:?}",
        reader.notifications.message
    );
    find_input(
        &ctx,
        &mut reader,
        vec![key_event(Key::ArrowRight, Modifiers::NONE)],
    );
    assert_eq!(
        reader.editor.cursor.selection(),
        20..20,
        "光标右移 {:?}",
        reader.notifications.message
    );

    find_input(
        &ctx,
        &mut reader,
        vec![key_event(Key::Backspace, Modifiers::NONE)],
    );
    ready(&ctx, &mut reader);
    assert_eq!(
        reader.editor.cursor.head,
        16,
        "删除后提示 {:?}，文件长度 {:?}，选区 {:?}",
        reader.notifications.message,
        reader.documents.display().unwrap().length(),
        reader.editor.cursor.selection()
    );
    find_input(
        &ctx,
        &mut reader,
        vec![key_event(Key::Backspace, Modifiers::NONE)],
    );
    ready(&ctx, &mut reader);
    assert_eq!(reader.editor.cursor.head, 6);
    find_input(
        &ctx,
        &mut reader,
        vec![key_event(Key::Enter, Modifiers::NONE)],
    );
    ready(&ctx, &mut reader);
    assert_eq!(fields(&ctx, &mut reader).last().unwrap(), "Ln3 Col1");
    reader.start_copy(&ctx, copy.clone(), TextEncoding::Utf8, false);
    let deadline = Instant::now() + Duration::from_secs(5);
    while reader.copy_job.is_some() {
        frame(&ctx, &mut reader, Default::default());
        assert!(Instant::now() < deadline);
        thread::yield_now();
    }
    assert_eq!(std::fs::read_to_string(copy).unwrap(), "甲\r\n\r\n");
    assert_eq!(std::fs::read(path).unwrap(), bytes);
    assert!(reader.documents.display().unwrap().is_dirty());
}

#[test]
fn bomless_open_shows_detected_encoding_and_decoded_text() {
    for (source, encoding, expected_text) in [
        ("plain text".as_bytes(), "UTF-8", "plain text"),
        ("中文🌊".as_bytes(), "UTF-8", "中文🌊"),
        (&[0xd6, 0xd0, 0xce, 0xc4], "GBK", "中文"),
        (&[0xd6, 0xd0, 0x94, 0x39, 0xb0, 0x38], "GB18030", "中🌊"),
    ] {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(source).unwrap();
        let ctx = egui::Context::default();
        let mut reader = Reader::new(&ctx, Some(file.path().to_owned()));
        ready(&ctx, &mut reader);
        assert_eq!(&fields(&ctx, &mut reader)[1..3], ["Editable", encoding]);
        let session = reader.documents.display().unwrap();
        assert_eq!(
            session.read_text(0..source.len() as u64).unwrap(),
            expected_text
        );
    }
}

#[test]
fn gb_menu_edits_and_saves_with_the_selected_encoding() {
    // 同一组字节可能是 UTF-8 BOM、合法 UTF-8 正文，或两种 GB 编码的共有字符。
    let bom_like: &[u8] = &[0xef, 0xbb, 0xbf, 0xa1, 0x80, 0xa2, 0xe3, b'\r', b'\n'];
    let shared: &[u8] = &[0xd6, 0xd0, 0xce, 0xc4, b'\r', b'\n'];
    let utf8_like = "©\r\n".as_bytes();
    for (prefix, encoding, initial) in [
        (bom_like, TextEncoding::Gbk, "UTF-8 BOM (invalid bytes)"),
        (bom_like, TextEncoding::Gb18030, "UTF-8 BOM (invalid bytes)"),
        (utf8_like, TextEncoding::Gbk, "UTF-8"),
        (shared, TextEncoding::Gb18030, "GBK"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Source.txt");
        std::fs::write(&path, prefix).unwrap();
        let ctx = egui::Context::default();
        let mut reader = Reader::new(&ctx, Some(path.clone()));
        ready(&ctx, &mut reader);
        assert_eq!(&fields(&ctx, &mut reader)[2], initial);
        reopen_from_encoding_menu(&ctx, &mut reader, encoding.name());
        assert_eq!(
            &fields(&ctx, &mut reader)[1..4],
            ["Editable", encoding.name(), "CRLF"]
        );
        if prefix == utf8_like {
            assert_eq!(
                reader.documents.display().unwrap().read_text(0..2).unwrap(),
                "漏"
            );
        }
        find_input(
            &ctx,
            &mut reader,
            vec![
                key_event(Key::A, Modifiers::COMMAND),
                key_event(Key::ArrowRight, Modifiers::NONE),
            ],
        );
        assert_eq!(
            reader.editor.cursor.selection(),
            prefix.len() as u64..prefix.len() as u64,
            "{:?}",
            reader.notifications.message
        );
        let new_text = if encoding == TextEncoding::Gbk {
            "海"
        } else {
            "海🌊"
        };
        find_input(
            &ctx,
            &mut reader,
            vec![
                egui::Event::Paste(new_text.into()),
                key_event(Key::S, Modifiers::COMMAND),
            ],
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while reader.documents.display().unwrap().is_dirty() {
            frame(&ctx, &mut reader, Default::default());
            assert!(
                Instant::now() < deadline,
                "{}",
                reader
                    .notifications
                    .message
                    .as_deref()
                    .unwrap_or("保存超时")
            );
            thread::yield_now();
        }
        let added: &[u8] = if encoding == TextEncoding::Gbk {
            &[0xba, 0xa3]
        } else {
            &[0xba, 0xa3, 0x94, 0x39, 0xb0, 0x38]
        };
        assert_eq!(std::fs::read(&path).unwrap(), [prefix, added].concat());
    }
}

#[test]
fn status_tracks_display_cells_current_revision_and_absolute_path() {
    let dir = tempfile::tempdir_in(".").unwrap();
    let path = dir.path().join("位置.txt");
    std::fs::write(&path, "\u{feff}头\r\n\t中e\u{301}").unwrap();
    let absolute = std::path::absolute(&path).unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::default();
    reader.open(&ctx, path);
    ready(&ctx, &mut reader);
    let full_path = absolute.to_str().unwrap();
    assert_eq!(
        fields(&ctx, &mut reader),
        [
            full_path,
            "Editable",
            "UTF-8 BOM",
            "CRLF",
            "Plain Text",
            "Ln1 Col1"
        ]
    );
    find_input(
        &ctx,
        &mut reader,
        vec![key_event(Key::A, Modifiers::COMMAND)],
    );
    assert_eq!(fields(&ctx, &mut reader).last().unwrap(), "Ln2 Col8");
    find_input(&ctx, &mut reader, vec![egui::Event::Paste("A\rB\n".into())]);
    ready(&ctx, &mut reader);
    assert_eq!(
        fields(&ctx, &mut reader),
        [
            full_path,
            "Editable",
            "UTF-8 BOM",
            "Mixed",
            "Plain Text",
            "Ln3 Col1"
        ]
    );
    find_input(
        &ctx,
        &mut reader,
        vec![key_event(Key::Z, Modifiers::COMMAND)],
    );
    ready(&ctx, &mut reader);
    assert_eq!(
        fields(&ctx, &mut reader),
        [
            full_path,
            "Editable",
            "UTF-8 BOM",
            "CRLF",
            "Plain Text",
            "Ln2 Col8"
        ]
    );
}

#[test]
fn jump_sets_the_reported_caret_and_scroll_keeps_its_location() {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), "abc\r".repeat(150)).unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::default();
    reader.open(&ctx, file.path().into());
    ready(&ctx, &mut reader);
    for (input, expected) in [(":80", "Ln80 Col1"), ("318", "Ln80 Col3")] {
        find_input(
            &ctx,
            &mut reader,
            vec![key_event(Key::G, Modifiers::COMMAND)],
        );
        frame(&ctx, &mut reader, Default::default());
        find_input(
            &ctx,
            &mut reader,
            vec![
                egui::Event::Text(input.into()),
                key_event(Key::Enter, Modifiers::NONE),
            ],
        );
        ready(&ctx, &mut reader);
        assert_eq!(fields(&ctx, &mut reader).last().unwrap(), expected);
        reader.navigate(Navigation::Rows(50));
        ready(&ctx, &mut reader);
        assert_eq!(fields(&ctx, &mut reader).last().unwrap(), expected);
    }
    find_input(&ctx, &mut reader, vec![egui::Event::Text("X".into())]);
    ready(&ctx, &mut reader);
    assert_eq!(
        reader
            .documents
            .display()
            .unwrap()
            .read_text(316..321)
            .unwrap(),
        "abXc\r"
    );
    assert_eq!(fields(&ctx, &mut reader).last().unwrap(), "Ln80 Col4");
}

#[test]
fn read_only_status_uses_the_selected_byte_and_marks_invalid_utf8() {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        file.path(),
        [b"bad\xff\n".as_slice(), "\t水".as_bytes()].concat(),
    )
    .unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::default();
    reader.open(&ctx, file.path().into());
    ready(&ctx, &mut reader);
    let (_, label) = painted_text(&ctx, &mut reader)
        .into_iter()
        .find(|(label, _)| label.contains('水'))
        .unwrap();
    click(
        &ctx,
        &mut reader,
        label + egui::vec2(80.0, 0.0),
        egui::PointerButton::Primary,
    );
    assert_eq!(
        fields(&ctx, &mut reader),
        [
            file.path().to_str().unwrap(),
            "Read-only",
            "UTF-8 (invalid bytes)",
            "LF",
            "Plain Text",
            "Ln2 Col7"
        ]
    );
    std::fs::write(file.path(), []).unwrap();
    reader.navigate(Navigation::Refresh);
    let deadline = Instant::now() + Duration::from_secs(5);
    while reader.documents.display().unwrap().error().is_none() {
        frame(&ctx, &mut reader, Default::default());
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(
        fields(&ctx, &mut reader),
        [
            file.path().to_str().unwrap(),
            "Read-only",
            "Encoding —",
            "EOL —",
            "Plain Text",
            "Ln— Col—",
        ]
    );
}

#[test]
fn long_path_is_elided_without_covering_status_fields_on_a_narrow_window() {
    use unicode_segmentation::UnicodeSegmentation;

    let dir = tempfile::tempdir().unwrap();
    let filename = format!("{}.txt", "e\u{301}".repeat(60));
    let path = dir.path().join(&filename);
    std::fs::write(&path, b"\xef\xbb\xbfstatus body\r\n\xff\n").unwrap();
    let ctx = egui::Context::default();
    ctx.set_theme(egui::Theme::Light);
    let mut reader = Reader::new(&ctx, Some(path.clone()));
    ready(&ctx, &mut reader);
    let items = drawn_fields(&ctx, &mut reader, egui::vec2(540.0, 280.0));
    assert_eq!(items.len(), 6);
    let suffix = items[0]
        .0
        .strip_prefix(".../")
        .expect("窄窗口应从左侧省略路径");
    assert!(
        !suffix.is_empty() && filename.ends_with(suffix),
        "{items:?}"
    );
    assert_eq!(items[1].0, "Read-only");
    assert_eq!(items[2].0, "UTF-8 BOM (invalid bytes)");
    assert_eq!(items[3].0, "Mixed");
    assert_eq!(items[4].0, "Plain Text");
    assert_eq!(items[5].0, "Ln1 Col1");
    assert!(items.iter().all(|item| !item.2));
    assert!(
        items
            .windows(2)
            .all(|pair| pair[0].1.right() < pair[1].1.left())
    );
    assert!(items.last().unwrap().1.right() <= 540.0);
    let wider = drawn_fields(&ctx, &mut reader, egui::vec2(640.0, 280.0));
    let longer_suffix = wider[0].0.strip_prefix(".../").unwrap();
    assert!(
        longer_suffix.len() > suffix.len() && longer_suffix.ends_with("e\u{301}.txt"),
        "{wider:?}"
    );
    for tail in [suffix, longer_suffix] {
        assert!(
            filename
                .grapheme_indices(true)
                .any(|(offset, _)| &filename[offset..] == tail)
        );
    }
    ctx.style_mut(|style| {
        style.animation_time = 0.0;
        style.interaction.tooltip_delay = 0.0;
        style.interaction.show_tooltips_only_when_still = false;
    });
    let size = egui::vec2(540.0, 280.0);
    scroll_frame(
        &ctx,
        &mut reader,
        size,
        vec![egui::Event::PointerMoved(items[0].1.center())],
    );
    let hovered = scroll_frame(&ctx, &mut reader, size, vec![]);
    let tooltip = hovered.shapes.into_iter().find(|item| matches!(&item.shape,
        egui::Shape::Text(text) if !text.galley.elided && text.galley.job.text == path.to_string_lossy()
    )).expect("路径省略时应可悬停查看完整字符");
    let paper = ctx.style().visuals.window_fill;
    highlighting::assert_contrast(paper.blend(drawn_ink(&ctx, tooltip)), paper, 4.5);
}

#[test]
fn resizing_preserves_trailing_directories_then_restores_the_full_path() {
    let directory = tempfile::tempdir().unwrap();
    let parent = directory
        .path()
        .join("long-directory-".repeat(6))
        .join("日志");
    std::fs::create_dir_all(&parent).unwrap();
    let path = parent.join("记录.txt");
    std::fs::write(&path, "ok").unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(path.clone()));
    ready(&ctx, &mut reader);
    let short = format!(
        ".../{}",
        std::path::Path::new("日志").join("记录.txt").display()
    );
    let full = path.to_string_lossy();
    for (width, expected) in [
        (540.0, short.as_str()),
        (3200.0, full.as_ref()),
        (540.0, short.as_str()),
    ] {
        let items = drawn_fields(&ctx, &mut reader, egui::vec2(width, 280.0));
        assert_eq!(items[0].0, expected);
        assert!(!items[0].2);
        assert_eq!(items.last().unwrap().0, "Ln1 Col1");
    }
}

#[test]
fn status_spans_the_folder_and_editor_in_single_and_split_layouts() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("当前文档.txt");
    std::fs::File::create(&file).unwrap();
    let ctx = egui::Context::default();
    let mut window = Reader::new(&ctx, Some(file));
    ready(&ctx, &mut window);
    window.open_current_path(&ctx, folder.path().to_owned());
    for (split, size) in [
        (false, egui::vec2(540.0, 280.0)),
        (true, egui::vec2(1200.0, 600.0)),
    ] {
        if split {
            let original = window.active;
            splits::choose_split(&ctx, &mut window, egui::pos2(360.0, 75.0), "Right");
            click(
                &ctx,
                &mut window,
                egui::pos2(300.0, 50.0),
                egui::PointerButton::Primary,
            );
            assert_eq!(window.active, original);
        }
        let output = scroll_frame(&ctx, &mut window, size, vec![]);
        let sidebar =
            egui::containers::panel::PanelState::load(&ctx, egui::Id::new("工作区目录树"))
                .unwrap()
                .rect;
        let bar = Rect::from_min_max(egui::pos2(0.0, size.y - STATUS_BAR_HEIGHT), size.to_pos2());
        assert_eq!(sidebar.bottom(), bar.top());
        assert!(
            output.shapes.iter().any(|item| matches!(&item.shape,
                egui::Shape::Rect(shape) if shape.rect == bar && item.clip_rect.contains_rect(bar)
            )),
            "状态栏背景应覆盖整个窗口宽度"
        );
        let fields = frame_fields(&output, size);
        assert_eq!(fields.len(), 6, "{fields:?}, {bar:?}");
        assert!(
            fields[0].1.left() < sidebar.right(),
            "路径应从目录树下方开始"
        );
        let (position, rect, _) = fields.last().unwrap();
        assert_eq!(position, "Ln1 Col1");
        assert!(rect.right() > bar.right() - 20.0);
        assert!(fields.iter().all(|(_, rect, _)| bar.contains_rect(*rect)));
    }
    let below_tree = egui::pos2(20.0, 600.0 - STATUS_BAR_HEIGHT / 2.0);
    click(
        &ctx,
        &mut window,
        below_tree,
        egui::PointerButton::Secondary,
    );
    assert!(
        !egui::Popup::is_any_open(&ctx),
        "状态栏区域不能触发目录树右键菜单"
    );
}

#[test]
fn status_colors_stand_apart_from_the_editor_and_keep_all_fields_readable() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let size = egui::vec2(900.0, 600.0);
    let bar = Rect::from_min_max(egui::pos2(0.0, size.y - STATUS_BAR_HEIGHT), size.to_pos2());
    let ctx = egui::Context::default();
    for path in [None, Some(file.path().to_owned())] {
        let encoding_disabled = path.is_none();
        let mut reader = Reader::new(&ctx, path);
        ready(&ctx, &mut reader);
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            ctx.set_theme(theme);
            let output = scroll_frame(&ctx, &mut reader, size, vec![]);
            let fill = output
                .shapes
                .iter()
                .find_map(|item| match &item.shape {
                    egui::Shape::Rect(shape) if shape.rect == bar => Some(shape.fill),
                    _ => None,
                })
                .expect("应绘制覆盖整个状态栏的底色");
            let [r, g, b, _] = fill.to_array();
            assert!(
                r.max(g).max(b) - r.min(g).min(b) >= 24,
                "状态栏应有可辨认的色调"
            );
            match theme {
                egui::Theme::Dark => assert!(g > r.max(b), "暗色状态栏应为绿色：{fill:?}"),
                egui::Theme::Light => assert!(b >= g && g > r, "浅色状态栏应为蓝青色：{fill:?}"),
            }
            highlighting::assert_contrast(fill, ctx.style().visuals.panel_fill, 1.5);
            let mut fields = 0;
            for item in output.shapes {
                let egui::Shape::Text(text) = &item.shape else {
                    continue;
                };
                if !bar.contains(text.visual_bounding_rect().center()) {
                    continue;
                }
                let disabled = encoding_disabled && text.galley.text() == "UTF-8";
                let ink = drawn_ink(&ctx, item);
                highlighting::assert_contrast(
                    fill.blend(ink),
                    fill,
                    if disabled { 4.5 } else { 7.0 },
                );
                fields += 1;
            }
            assert_eq!(fields, 6, "应检查路径、模式、编码、行尾、语言和光标位置");
        }
    }
}

#[test]
fn status_fields_use_the_body_font_and_center_vertically_at_both_pixel_densities() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let body = "status body";
    std::fs::write(file.path(), body).unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(file.path().into()));
    ready(&ctx, &mut reader);
    let size = egui::vec2(900.0, 600.0);
    for scale in [1.0, 2.0] {
        let mut input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
            ..Default::default()
        };
        input
            .viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .native_pixels_per_point = Some(scale);
        let output = ctx.run(input, |ctx| reader.show(ctx));
        let runs: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|item| match &item.shape {
                egui::Shape::Text(text) => Some(text),
                _ => None,
            })
            .collect();
        let body_runs: Vec<_> = runs
            .iter()
            .filter(|run| run.galley.job.text == body)
            .collect();
        assert_eq!(body_runs.len(), 1);
        let body_font = &body_runs[0].galley.job.sections[0].format.font_id;
        assert_eq!(body_font, &FontId::monospace(14.0));
        let bar = Rect::from_min_max(egui::pos2(0.0, size.y - 24.0), size.to_pos2());
        assert!(
            output.shapes.iter().any(|item| matches!(&item.shape,
                egui::Shape::Rect(shape) if shape.rect == bar
            )),
            "状态栏应占用底部 24 个逻辑点"
        );
        let status_runs: Vec<_> = runs
            .into_iter()
            .filter(|run| bar.contains(run.galley.rect.translate(run.pos.to_vec2()).center()))
            .collect();
        assert_eq!(status_runs.len(), 6, "六个字段均应只绘制一次");
        for run in status_runs {
            let bounds = run.galley.rect.translate(run.pos.to_vec2());
            let above = bounds.top() - bar.top();
            let below = bar.bottom() - bounds.bottom();
            assert!(bar.contains_rect(bounds), "{}", run.galley.job.text);
            assert!(above >= 2.0 && below >= 2.0, "状态栏文字上下均应留白");
            assert!((above - below).abs() <= 1.0 / scale, "状态栏文字应居中");
            for section in &run.galley.job.sections {
                assert_eq!(
                    &section.format.font_id, body_font,
                    "{}",
                    run.galley.job.text
                );
            }
        }
    }
}
