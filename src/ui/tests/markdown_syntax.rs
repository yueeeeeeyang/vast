use super::*;

const WINDOW: Vec2 = Vec2::new(900.0, 600.0);

#[test]
fn relative_image_with_spaces_and_chinese_loads_from_the_document_directory() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("notes.md");
    image::RgbImage::from_pixel(7, 11, image::Rgb([13, 42, 83]))
        .save(directory.path().join("配图 1.png"))
        .unwrap();
    std::fs::write(&path, "![示例](<配图 1.png>)").unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(path));
    ready(&ctx, &mut reader);
    reader.markdown.mode = markdown::Mode::Reading;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let output = scroll_frame(&ctx, &mut reader, WINDOW, vec![]);
        if output.textures_delta.set.iter().any(|(_, delta)| {
            let egui::ImageData::Color(image) = &delta.image;
            image.size == [7, 11] && image.pixels[0] == egui::Color32::from_rgb(13, 42, 83)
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
