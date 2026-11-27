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
