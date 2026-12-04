use super::*;

const WINDOW: Vec2 = Vec2::new(900.0, 600.0);

fn await_image_color(ctx: &egui::Context, reader: &mut Reader, rgb: [u8; 3]) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let output = scroll_frame(ctx, reader, WINDOW, vec![]);
        if output.textures_delta.set.iter().any(|(_, delta)| {
            let egui::ImageData::Color(image) = &delta.image;
            image.size == [7, 11]
                && image.pixels[0] == egui::Color32::from_rgb(rgb[0], rgb[1], rgb[2])
        }) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "预览应将文档旁的 PNG 解码为图像纹理"
        );
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn save_as_refreshes_relative_images_in_both_markdown_views_and_restores_source_for_text() {
    for mode in [markdown::Mode::Reading, markdown::Mode::Split] {
        let directory = tempfile::tempdir().unwrap();
        let destination = tempfile::tempdir().unwrap();
        let first_color = [13, 42, 83];
        let second_color = [180, 90, 0];
        for (dir, rgb) in [
            (directory.path(), first_color),
            (destination.path(), second_color),
        ] {
            image::RgbImage::from_pixel(7, 11, image::Rgb(rgb))
                .save(dir.join("配图 1.png"))
                .unwrap();
        }
        let name = "notes.md";
        let source = "![示例](<配图 1.png>)";
        let path = directory.path().join(name);
        std::fs::write(&path, source).unwrap();
        let ctx = egui::Context::default();
        let mut reader = Reader::new(&ctx, Some(path));
        reader.show_line_numbers = true;
        ready(&ctx, &mut reader);
        reader.markdown.mode = mode;
        await_image_color(&ctx, &mut reader, first_color);
        let target = destination.path().join(name);
        reader.save_as_with_dialog(&ctx, || Some(target.clone()));
        await_image_color(&ctx, &mut reader, second_color);
        assert!(reader.markdown.mode == mode);
        assert_eq!(
            reader.documents.display().unwrap().path(),
            Some(target.as_path())
        );

        let plain = destination.path().join("notes.txt");
        reader.save_as_with_dialog(&ctx, || Some(plain.clone()));
        let deadline = Instant::now() + Duration::from_secs(5);
        while reader.documents.display().unwrap().path() != Some(plain.as_path()) {
            frame(&ctx, &mut reader, egui::RawInput::default());
            assert!(
                Instant::now() < deadline,
                "另存为纯文本超时：{:?}",
                reader.notifications.message
            );
            thread::sleep(Duration::from_millis(1));
        }
        assert!(reader.markdown.mode == markdown::Mode::Source);
        let mut labels = painted_text(&ctx, &mut reader)
            .into_iter()
            .filter(|(_, pos)| pos.y < WINDOW.y - STATUS_BAR_HEIGHT)
            .map(|(text, _)| text);
        assert_eq!(labels.next().as_deref(), Some("1"));
        assert_eq!(labels.collect::<String>(), source);
    }
}

/// 仅收集实际出现在预览区内的文字，预排版的屏外章节不能算作已经读到。
fn visible_text(output: &egui::FullOutput) -> Vec<&egui::epaint::TextShape> {
    output
        .shapes
        .iter()
        .filter_map(|item| {
            let egui::Shape::Text(text) = &item.shape else {
                return None;
            };
            let center = text.visual_bounding_rect().center();
            (center.y < WINDOW.y - STATUS_BAR_HEIGHT && item.clip_rect.contains(center))
                .then_some(text)
        })
        .collect()
}

#[test]
fn markdown_preview_keeps_body_readable_and_semantic_colors_distinct() {
    let file = tempfile::Builder::new().suffix(".md").tempfile().unwrap();
    let document = "# 标题\n\n正文\n\n- 列表项\n\n| 表头 |\n| --- |\n| 单元格 |\n\n`行内代码`\n\n[链接](#标题)";
    std::fs::write(file.path(), document).unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(file.path().into()));
    ready(&ctx, &mut reader);
    for theme in [egui::Theme::Dark, egui::Theme::Light] {
        ctx.set_theme(theme);
        let visuals = &ctx.style_of(theme).visuals;
        for mode in [markdown::Mode::Reading, markdown::Mode::Split] {
            reader.markdown.mode = mode;
            markdown_modes::await_label(&ctx, &mut reader, "链接");
            let output = scroll_frame(&ctx, &mut reader, WINDOW, vec![]);
            let runs = visible_text(&output);
            let ink = |label| {
                let shape = runs
                    .iter()
                    .find(|shape| {
                        shape.galley.text() == label
                            && (mode == markdown::Mode::Reading || shape.pos.x > WINDOW.x * 0.5)
                    })
                    .unwrap_or_else(|| panic!("预览中缺少 {label}"));
                let color = shape.galley.job.sections[0].format.color;
                match (shape.override_text_color, color) {
                    (Some(ink), _) => ink,
                    (None, egui::Color32::PLACEHOLDER) => shape.fallback_color,
                    (None, ink) => ink,
                }
            };
            let body = if visuals.dark_mode {
                highlighting::assert_contrast(ink("正文"), visuals.panel_fill, 7.0);
                highlighting::assert_contrast(ink("行内代码"), visuals.code_bg_color, 7.0);
                grid::editor_text_color(visuals)
            } else {
                visuals.text_color()
            };
            for label in ["正文", "列表项", "表头", "单元格", "行内代码"] {
                assert_eq!(ink(label), body, "{label}");
            }
            assert_eq!(ink("标题"), visuals.strong_text_color());
            assert_eq!(ink("链接"), visuals.hyperlink_color);
            assert_eq!(ctx.style().visuals.text_color(), visuals.text_color());
        }
    }
}

#[test]
fn cross_page_anchor_ignores_fenced_headings_and_jumps_to_the_right_duplicate() {
    let file = tempfile::Builder::new().suffix(".md").tempfile().unwrap();
    let text = format!(
        "[定位文末](#第二章-1)\n\n# 第二章\n\n```md\n{}# 第二章\n```\n\n{}# 第二章\n\n终点标记\n",
        "example\n".repeat(10_000),
        "普通段落。\n\n".repeat(5_000)
    );
    std::fs::write(file.path(), text).unwrap();
    for mode in [markdown::Mode::Reading, markdown::Mode::Split] {
        let ctx = egui::Context::default();
        let mut reader = Reader::new(&ctx, Some(file.path().into()));
        ready(&ctx, &mut reader);
        reader.markdown.mode = mode;
        let link = super::markdown_modes::await_label(&ctx, &mut reader, "定位文末");
        click(&ctx, &mut reader, link, egui::PointerButton::Primary);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let frame = scroll_frame(&ctx, &mut reader, WINDOW, vec![]);
            if visible_text(&frame)
                .iter()
                .any(|run| run.galley.text() == "终点标记")
            {
                break;
            }
            assert!(Instant::now() < deadline, "跨页跳转未到达同名标题");
            thread::yield_now();
        }
    }
}

#[test]
fn reading_renders_structured_markdown_and_reaches_the_last_section() {
    let file = tempfile::Builder::new().suffix(".md").tempfile().unwrap();
    let beginning = "# Handbook

> - Parent
>   - Child

- [x] Finished

*Slanted* and ~~Removed~~ and `literal`

| Category | Value |
| --- | --- |
| Sample | Seven |

[Guide][reference]

";
    let document = format!(
        "{beginning}{}\n# Last section\n\n[reference]: https://example.org/guide\n",
        "Spacer paragraph for scrolling.\n\n".repeat(180)
    );
    std::fs::write(file.path(), document).unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(file.path().into()));
    ready(&ctx, &mut reader);
    reader.markdown.mode = markdown::Mode::Reading;
    let deadline = Instant::now() + Duration::from_secs(5);
    let output = loop {
        let output = scroll_frame(&ctx, &mut reader, WINDOW, vec![]);
        if visible_text(&output)
            .iter()
            .any(|text| text.galley.text() == "Guide")
        {
            break output;
        }
        assert!(Instant::now() < deadline, "未显示解析后的引用链接");
        thread::yield_now();
    };
    let runs = visible_text(&output);
    let run = |label: &str| {
        *runs
            .iter()
            .find(|text| text.galley.text() == label)
            .unwrap_or_else(|| panic!("预览中缺少 {label}"))
    };
    assert!(runs.iter().all(|text| {
        !["#", "|", "[x]", "~~", "[reference]"]
            .iter()
            .any(|marker| text.galley.text().contains(marker))
    }));
    assert!(run("Handbook").galley.size().y > run("Parent").galley.size().y);
    assert!(
        run("Child").visual_bounding_rect().left() > run("Parent").visual_bounding_rect().left()
    );
    let parent = run("Parent").visual_bounding_rect();
    assert!(output.shapes.iter().any(|item| matches!(&item.shape,
        egui::Shape::LineSegment { points: [top, bottom], .. } if top.x == bottom.x
            && top.x < parent.left() && top.y <= parent.center().y && bottom.y >= parent.center().y
    )), "嵌套列表应位于引用竖线内");
    assert!(run("Value").pos.x > run("Category").pos.x);
    assert!(run("Seven").pos.y > run("Value").pos.y);
    assert!(run("Seven").pos.x > run("Sample").pos.x);
    assert!(run("Slanted").galley.job.sections[0].format.italics);
    assert!(
        run("Removed").galley.job.sections[0]
            .format
            .strikethrough
            .width
            > 0.0
    );
    assert_eq!(
        run("literal").galley.job.sections[0].format.font_id.family,
        egui::FontFamily::Monospace
    );
    let task = run("Finished").visual_bounding_rect();
    assert!(output.shapes.iter().any(|item| matches!(&item.shape,
        egui::Shape::Path(check) if check.points.len() == 3 && check.points.iter().all(|p| p.x < task.left() && p.x > task.left() - 40.0 && task.y_range().contains(p.y))
    )), "勾选的任务应在文字前画出勾选标记");

    // 链接在首屏，定义在最后一节，验证分段排版仍使用整篇文档的引用。
    let link = run("Guide").visual_bounding_rect().center();
    for pressed in [true, false] {
        let response = scroll_frame(
            &ctx,
            &mut reader,
            WINDOW,
            vec![
                egui::Event::PointerMoved(link),
                egui::Event::PointerButton {
                    pos: link,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                },
            ],
        );
        if !pressed {
            assert!(response.platform_output.commands.iter().any(|cmd| matches!(cmd,
                egui::OutputCommand::OpenUrl(link) if link.url == "https://example.org/guide"
            )));
        }
    }
    assert!(!runs.iter().any(|t| t.galley.text() == "Last section"));
    for _ in 0..45 {
        let page = scroll_frame(&ctx, &mut reader, WINDOW, wheel_input(-1500.0).events);
        if visible_text(&page)
            .iter()
            .any(|t| t.galley.text() == "Last section")
        {
            return;
        }
    }
    panic!("滚动到文末后仍未显示最后一个标题");
}
