use super::*;

/// 只检查底部实际绘制的文字及位置，避免将正文中相同的字符串误作状态。
fn drawn_fields(ctx: &egui::Context, reader: &mut Reader, size: Vec2) -> Vec<(String, Rect, bool)> {
    let output = scroll_frame(ctx, reader, size, vec![]);
    let runs: Vec<_> = output
        .shapes
        .into_iter()
        .filter_map(|item| {
            let egui::Shape::Text(text) = item.shape else {
                return None;
            };
            let rect = text.galley.rect.translate(text.pos.to_vec2());
            let visible = rect.intersect(item.clip_rect);
            (visible.is_positive() && visible.center().y >= size.y - FALLBACK_STATUS_HEIGHT)
                .then(|| (text.galley.job.text.clone(), rect, text.galley.elided))
        })
        .collect();
    let (pairs, remainder) = runs.as_chunks::<2>();
    assert!(remainder.is_empty());
    let mut items: Vec<_> = pairs
        .iter()
        .map(|pair| {
            let (text, bounds, elided) = &pair[0];
            assert_eq!(text, &pair[1].0);
            assert_eq!(*elided, pair[1].2);
            (text.clone(), bounds.union(pair[1].1), *elided)
        })
        .collect();
    items.sort_by(|a, b| a.1.left().total_cmp(&b.1.left()));
    items
}

fn fields(ctx: &egui::Context, reader: &mut Reader) -> Vec<String> {
    drawn_fields(ctx, reader, egui::vec2(900.0, 600.0))
        .into_iter()
        .map(|(label, _, _)| label)
        .collect()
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
        reader.notice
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
        reader.notice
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
        reader.notice,
        reader.session.as_ref().unwrap().length(),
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
    assert_eq!(fields(&ctx, &mut reader).last().unwrap(), "Ln 3  Col 1");
    reader.start_copy(&ctx, copy.clone(), TextEncoding::Utf8, false);
    let deadline = Instant::now() + Duration::from_secs(5);
    while reader.copy_job.is_some() {
        frame(&ctx, &mut reader, Default::default());
        assert!(Instant::now() < deadline);
        thread::yield_now();
    }
    assert_eq!(std::fs::read_to_string(copy).unwrap(), "甲\r\n\r\n");
    assert_eq!(std::fs::read(path).unwrap(), bytes);
    assert!(reader.session.as_ref().unwrap().is_dirty());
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
        let session = reader.session.as_ref().unwrap();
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
                reader.session.as_ref().unwrap().read_text(0..2).unwrap(),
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
            reader.notice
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
        while reader.session.as_ref().unwrap().is_dirty() {
            frame(&ctx, &mut reader, Default::default());
            assert!(
                Instant::now() < deadline,
                "{}",
                reader.notice.as_deref().unwrap_or("保存超时")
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
        [full_path, "Editable", "UTF-8 BOM", "CRLF", "Ln 1  Col 1"]
    );
    find_input(
        &ctx,
        &mut reader,
        vec![key_event(Key::A, Modifiers::COMMAND)],
    );
    assert_eq!(fields(&ctx, &mut reader).last().unwrap(), "Ln 2  Col 8");
    find_input(&ctx, &mut reader, vec![egui::Event::Paste("A\rB\n".into())]);
    ready(&ctx, &mut reader);
    assert_eq!(
        fields(&ctx, &mut reader),
        [full_path, "Editable", "UTF-8 BOM", "Mixed", "Ln 3  Col 1"]
    );
    find_input(
        &ctx,
        &mut reader,
        vec![key_event(Key::Z, Modifiers::COMMAND)],
    );
    ready(&ctx, &mut reader);
    assert_eq!(
        fields(&ctx, &mut reader),
        [full_path, "Editable", "UTF-8 BOM", "CRLF", "Ln 2  Col 8"]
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
    for (input, expected) in [(":80", "Ln 80  Col 1"), ("318", "Ln 80  Col 3")] {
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
            .session
            .as_ref()
            .unwrap()
            .read_text(316..321)
            .unwrap(),
        "abXc\r"
    );
    assert_eq!(fields(&ctx, &mut reader).last().unwrap(), "Ln 80  Col 4");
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
            "Ln 2  Col 7"
        ]
    );
    std::fs::write(file.path(), []).unwrap();
    reader.navigate(Navigation::Refresh);
    let deadline = Instant::now() + Duration::from_secs(5);
    while reader.session.as_ref().unwrap().error().is_none() {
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
            "Ln —  Col —",
        ]
    );
}

#[test]
fn long_path_is_elided_without_covering_status_fields_on_a_narrow_window() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("{}.txt", "document".repeat(25)));
    std::fs::write(&path, b"\xef\xbb\xbfstatus body\r\n\xff\n").unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(path.clone()));
    ready(&ctx, &mut reader);
    let items = drawn_fields(&ctx, &mut reader, egui::vec2(540.0, 280.0));
    assert_eq!(items.len(), 5);
    assert_eq!(items[0].0, path.to_string_lossy());
    assert_eq!(items[1].0, "Read-only");
    assert_eq!(items[2].0, "UTF-8 BOM (invalid bytes)");
    assert_eq!(items[3].0, "Mixed");
    assert!(items[0].2);
    assert!(items[1..].iter().all(|item| !item.2));
    assert!(
        items
            .windows(2)
            .all(|pair| pair[0].1.right() < pair[1].1.left())
    );
    assert!(items.last().unwrap().1.right() <= 540.0);
    ctx.style_mut(|style| {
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
    assert!(hovered.shapes.iter().any(|item| matches!(&item.shape,
        egui::Shape::Text(text) if !text.galley.elided && text.galley.job.text == path.to_string_lossy()
    )), "路径省略时应可悬停查看完整字符");
}

#[test]
fn every_status_field_is_bold_at_the_body_size_on_standard_and_retina_displays() {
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
        let body_size = body_runs[0].galley.job.sections[0].format.font_id.size;
        let bar = Rect::from_min_max(
            egui::pos2(0.0, size.y - FALLBACK_STATUS_HEIGHT),
            size.to_pos2(),
        );
        let status_runs: Vec<_> = runs
            .into_iter()
            .filter(|run| bar.contains(run.galley.rect.translate(run.pos.to_vec2()).center()))
            .collect();
        assert_eq!(status_runs.len(), 2 * 5);
        for strokes in status_runs.as_chunks::<2>().0 {
            assert!(std::sync::Arc::ptr_eq(
                &strokes[0].galley,
                &strokes[1].galley
            ));
            let shift = (strokes[1].pos - strokes[0].pos) * scale;
            assert_eq!(shift.y, 0.0);
            assert!(shift.x >= 1.0 && shift.x == shift.x.round());
            for run in strokes {
                let bounds = run.galley.rect.translate(run.pos.to_vec2());
                assert!(
                    bar.contains_rect(bounds),
                    "状态栏文字应完整显示：{}",
                    run.galley.job.text
                );
                for section in &run.galley.job.sections {
                    assert_eq!(
                        section.format.font_id.size, body_size,
                        "{}",
                        run.galley.job.text
                    );
                }
            }
        }
    }
}
