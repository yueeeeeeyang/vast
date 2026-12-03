use super::*;

const WINDOW: Vec2 = Vec2::new(900.0, 600.0);

fn run<'a>(frame: &'a egui::FullOutput, text: &str) -> &'a egui::epaint::TextShape {
    frame
        .shapes
        .iter()
        .find_map(|item| match &item.shape {
            egui::Shape::Text(shape) if shape.galley.text() == text => Some(shape),
            _ => None,
        })
        .unwrap_or_else(|| panic!("缺少绘制片段 {text:?}"))
}

fn color(run: &egui::epaint::TextShape, fragment: &str) -> egui::Color32 {
    let byte = run.galley.text().find(fragment).unwrap();
    run.galley
        .job
        .sections
        .iter()
        .find(|section| section.byte_range.contains(&byte))
        .unwrap()
        .format
        .color
}

/// 以线性 sRGB 计算实际排版墨色的相对亮度。
fn luminance(color: egui::Color32) -> f32 {
    let rgb = egui::Rgba::from(color);
    0.2126 * rgb.r() + 0.7152 * rgb.g() + 0.0722 * rgb.b()
}

/// 按实际文字和底色计算对比度。
pub(super) fn assert_contrast(ink: egui::Color32, paper: egui::Color32, minimum: f32) {
    let foreground = luminance(ink);
    let background = luminance(paper);
    let ratio = (foreground.max(background) + 0.05) / (foreground.min(background) + 0.05);
    assert!(
        ratio >= minimum,
        "{ink:?} 在 {paper:?} 上的对比度为 {ratio:.2}，应至少达到 {minimum:.1}"
    );
}

/// 浅色词元和暗色注释在底纹内可换色，其对比度取自真实选区和搜索结果。
fn assert_readable(visuals: &egui::Visuals, inks: &[egui::Color32], comment: egui::Color32) {
    let minimum = if visuals.dark_mode { 4.5 } else { 7.0 };
    for &ink in inks {
        assert_contrast(ink, visuals.panel_fill, minimum);
        if visuals.dark_mode && ink != comment {
            assert_contrast(ink, visuals.selection.bg_fill, minimum);
        }
    }
}

/// OKLab 的坐标间距同时考虑明度与色度，能够检出色相不同但看上去都近黑的颜色。
fn oklab(ink: egui::Color32) -> [f32; 3] {
    let rgb = egui::Rgba::from(ink);
    let (r, g, b) = (rgb.r(), rgb.g(), rgb.b());
    let l = (0.41222146 * r + 0.53633255 * g + 0.051445995 * b).cbrt();
    let m = (0.2119035 * r + 0.6806995 * g + 0.10739696 * b).cbrt();
    let s = (0.08830246 * r + 0.28171885 * g + 0.6299787 * b).cbrt();
    [
        0.21045426 * l + 0.7936178 * m - 0.004072047 * s,
        1.9779985 * l - 2.4285922 * m + 0.4505937 * s,
        0.025904037 * l + 0.78277177 * m - 0.80867577 * s,
    ]
}

/// 深化颜色后仍要能按色相辨认声明、调用和字段，避免四种墨色一起趋近灰色。
fn assert_distinct_code_hues(inks: [egui::Color32; 4]) {
    let hues = inks.map(egui::ecolor::Hsva::from);
    for (index, ink) in hues.iter().enumerate() {
        assert!(ink.s >= 0.65, "{:?} 的饱和度过低", inks[index]);
        for other in &hues[..index] {
            let difference = (ink.h - other.h).abs();
            let degrees = difference.min(1.0 - difference) * 360.0;
            assert!(degrees >= 25.0, "两类代码墨色的色相仅相隔 {degrees:.1}°");
        }
    }
}

fn highlighted(ctx: &egui::Context, reader: &mut Reader, text: &str) -> egui::FullOutput {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let frame = scroll_frame(ctx, reader, WINDOW, vec![]);
        if run(&frame, text).galley.job.sections.len() > 1 {
            return frame;
        }
        assert!(Instant::now() < deadline, "等待可见代码着色超时");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn editing_keeps_highlighted_tokens_on_the_same_and_following_lines_in_every_frame() {
    use std::sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    };

    let file = tempfile::Builder::new().suffix(".java").tempfile().unwrap();
    let before = "int count = 42;";
    let intermediate = "int counte = 42;";
    let after = "int counter = 42;";
    let next = "return true; // coast";
    std::fs::write(file.path(), format!("{before}\n{next}{}", "\n".repeat(7))).unwrap();
    let gate = Arc::new(RwLock::new(()));
    let paused = gate.read().unwrap();
    let worker_gate = Arc::clone(&gate);
    let edited = Arc::new(AtomicBool::new(false));
    let pending_view = Arc::clone(&edited);
    let (delivered, views) = mpsc::channel();
    // 首次着色先发布结果，再调用通知。让视口线程照常交付编辑后的正文，
    // 直到检查完首帧才允许着色线程处理下一版，避免靠线程调度碰巧复现。
    let session = Session::open(file.path().into(), move || match thread::current().name() {
        Some("vast-highlight") => drop(worker_gate.write().unwrap()),
        Some("vast-reader") if pending_view.swap(false, Ordering::AcqRel) => {
            delivered.send(()).unwrap();
        }
        _ => {}
    })
    .unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, None);
    reader.show_line_numbers = true;
    reader.use_session(&ctx, session, true);
    ready(&ctx, &mut reader);
    let first = highlighted(&ctx, &mut reader, before);
    let inks = |head: &egui::epaint::TextShape, tail: &egui::epaint::TextShape| {
        [
            color(head, "int"),
            color(head, "42"),
            color(tail, "true"),
            color(tail, "//"),
        ]
    };
    let initial = run(&first, before);
    let expected = inks(initial, run(&first, next));
    assert!(expected.iter().all(|&ink| ink != color(initial, "count")));

    let check = |frame: &egui::FullOutput| {
        let head = frame
            .shapes
            .iter()
            .find_map(|item| match &item.shape {
                egui::Shape::Text(shape)
                    if [before, intermediate, after].contains(&shape.galley.text()) =>
                {
                    Some(shape)
                }
                _ => None,
            })
            .expect("每一帧都应绘制完整的编辑行");
        assert_eq!(
            inks(head, run(frame, next)),
            expected,
            "绘制 {:?} 时词元变色",
            head.galley.text()
        );
        head.galley.text() == after && run(frame, next).pos.y > run(&first, next).pos.y
    };

    click(
        &ctx,
        &mut reader,
        initial.pos + egui::vec2(3.0, 5.0),
        egui::PointerButton::Primary,
    );
    reader.editor.cursor.place("int count".len() as u64, false);
    let original_columns = reader.dimensions.1;
    for (input, text, deliveries) in [
        (egui::Event::Text("e".into()), intermediate, 1),
        (egui::Event::Text("r".into()), after, 1),
        (key_event(Key::Enter, Modifiers::NONE), after, 2),
    ] {
        // 第十行令行号栏变宽，编辑后的视口和按新列数重排的视口分别触发一次通知。
        if deliveries == 2 {
            reader.editor.cursor.place(after.len() as u64, false);
        }
        edited.store(true, Ordering::Release);
        check(&scroll_frame(&ctx, &mut reader, WINDOW, vec![input]));
        for remaining in (0..deliveries).rev() {
            views
                .recv_timeout(Duration::from_secs(5))
                .expect("编辑后的视口应已交付邮箱");
            edited.store(remaining > 0, Ordering::Release);
            check(&scroll_frame(&ctx, &mut reader, WINDOW, vec![]));
        }
        assert_eq!(
            reader
                .documents
                .display()
                .unwrap()
                .read_text(0..text.len() as u64)
                .unwrap(),
            text
        );
    }
    assert!(reader.dimensions.1 < original_columns);
    drop(paused);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !check(&scroll_frame(&ctx, &mut reader, WINDOW, vec![])) {
        assert!(Instant::now() < deadline, "未绘制编辑后的高亮正文");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn java_styles_theme_and_plain_text_toggle_preserve_the_display_grid() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Tide.Java");
    let line = "class Tide { int n = 42; boolean ok = true; } // coast";
    let variable_line = "    ok = ready;";
    std::fs::write(
        &path,
        format!("{line}\r\n\treturn \"水e\u{301}\";\r\n{variable_line}"),
    )
    .unwrap();
    let ctx = egui::Context::default();
    ctx.set_theme(egui::Theme::Light);
    let mut reader = Reader::new(&ctx, Some(path));
    ready(&ctx, &mut reader);
    let light = highlighted(&ctx, &mut reader, line);
    let head = run(&light, line);
    let plain = color(head, "ok");
    assert_eq!(plain.r(), plain.g());
    assert_eq!(plain.g(), plain.b());
    assert_contrast(plain, ctx.style().visuals.panel_fill, 17.0);
    assert_contrast(plain, color(head, "//"), 2.25);
    assert_eq!(color(run(&light, variable_line), "ready"), plain);
    let keywords = color(head, "class");
    let string = color(run(&light, "    return \""), "\"");
    assert_eq!(color(head, "boolean"), color(head, "int"));
    assert_eq!(color(head, "Tide"), color(head, "int"));
    let mut colors = [
        plain,
        keywords,
        color(head, "int"),
        string,
        color(head, "//"),
        color(head, "42"),
        color(head, "true"),
    ];
    colors.sort_by_key(|color| color.to_array());
    assert!(colors.windows(2).all(|pair| pair[0] != pair[1]));
    for text in ["水", "e\u{301}"] {
        assert_eq!(color(run(&light, text), text), string);
    }
    assert_eq!(color(run(&light, "\";"), ";"), plain);

    ctx.set_theme(egui::Theme::Dark);
    let dark = highlighted(&ctx, &mut reader, line);
    let dark_code = run(&dark, line);
    let dark_plain = color(dark_code, "ok");
    assert_contrast(dark_plain, ctx.style().visuals.panel_fill, 12.0);
    for token in ["class", "int", "//", "42", "true"] {
        assert_ne!(color(dark_code, token), color(head, token));
    }
    let toggle = |reader: &mut Reader| {
        click(
            &ctx,
            reader,
            egui::pos2(330.0, 170.0),
            egui::PointerButton::Secondary,
        );
        let item = painted_text(&ctx, reader)
            .into_iter()
            .find(|(label, _)| label == "Syntax Highlighting")
            .unwrap()
            .1;
        click(&ctx, reader, item, egui::PointerButton::Primary);
    };
    toggle(&mut reader);
    assert!(!reader.documents.display().unwrap().is_highlight_enabled());
    for (theme, highlighted) in [(egui::Theme::Light, &light), (egui::Theme::Dark, &dark)] {
        ctx.set_theme(theme);
        let off = scroll_frame(&ctx, &mut reader, WINDOW, vec![]);
        let expected = match theme {
            egui::Theme::Dark => dark_plain,
            egui::Theme::Light => plain,
        };
        for text in [
            line,
            "    return \"",
            "水",
            "e\u{301}",
            "\";",
            variable_line,
        ] {
            let before = run(highlighted, text);
            let after = run(&off, text);
            assert_eq!(before.pos, after.pos);
            assert_eq!(before.galley.size(), after.galley.size());
            for shape in [before, after] {
                for section in &shape.galley.job.sections {
                    assert_eq!(section.format.font_id.size, 14.0);
                }
            }
            assert_eq!(after.galley.job.sections.len(), 1);
            assert_eq!(after.galley.job.sections[0].format.color, expected);
        }
    }
    toggle(&mut reader);
    assert!(reader.documents.display().unwrap().is_highlight_enabled());
    let restored = highlighted(&ctx, &mut reader, line);
    assert_eq!(
        run(&restored, line).galley.job.sections,
        dark_code.galley.job.sections
    );

    let plain_path = dir.path().join("notes.txt");
    std::fs::write(&plain_path, line).unwrap();
    let mut notes = Reader::new(&ctx, Some(plain_path));
    ready(&ctx, &mut notes);
    for (theme, expected) in [(egui::Theme::Dark, dark_plain), (egui::Theme::Light, plain)] {
        ctx.set_theme(theme);
        let frame = scroll_frame(&ctx, &mut notes, WINDOW, vec![]);
        let sections = &run(&frame, line).galley.job.sections;
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0].format.color, expected);
    }
}

#[test]
fn java_connection_pool_types_methods_and_fields_have_distinct_inks_in_both_themes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("DBConnectionPool.java");
    let declaration = "class DBConnectionPool {";
    let parameter_doc = "     * @param poolname pool name";
    let constructor = "    public DBConnectionPool(String poolname) {";
    let factory = "        BasicDataSource ds = new BasicDataSource();";
    let call = r#"        if (this.URL.contains("?")) ds.setUrl(poolname);"#;
    std::fs::write(
        &path,
        [
            declaration,
            "    /**",
            parameter_doc,
            "     */",
            constructor,
            factory,
            call,
            "    }",
            "}",
        ]
        .join("\n"),
    )
    .unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(path));
    ready(&ctx, &mut reader);

    for theme in [egui::Theme::Light, egui::Theme::Dark] {
        ctx.set_theme(theme);
        let frame = highlighted(&ctx, &mut reader, constructor);
        let class = run(&frame, declaration);
        let signature = run(&frame, constructor);
        let allocation = run(&frame, factory);
        let expression = run(&frame, call);
        let type_ink = color(class, "DBConnectionPool");
        let function_ink = color(signature, "DBConnectionPool");
        let field_ink = color(expression, "URL");
        let doc = run(&frame, parameter_doc);
        let keyword_ink = color(class, "class");
        let plain = color(signature, "poolname");
        assert_eq!(color(signature, "String"), type_ink);
        assert_eq!(color(allocation, "BasicDataSource ds"), type_ink);
        assert_eq!(color(allocation, "BasicDataSource()"), type_ink);
        assert_eq!(color(expression, "contains"), function_ink);
        assert_eq!(color(expression, "setUrl"), function_ink);
        assert_eq!(color(doc, "@param"), keyword_ink);
        assert_eq!(color(allocation, "ds"), plain);
        assert_eq!(color(expression, "poolname"), plain);
        let mut inks = [
            type_ink,
            function_ink,
            field_ink,
            keyword_ink,
            color(doc, "poolname"),
            plain,
        ];
        assert_readable(&ctx.style().visuals, &inks, color(doc, "poolname"));
        if theme == egui::Theme::Light {
            assert_distinct_code_hues([keyword_ink, function_ink, type_ink, field_ink]);
        }
        inks.sort_by_key(|ink| ink.to_array());
        assert!(inks.windows(2).all(|pair| pair[0] != pair[1]));
    }
}

#[test]
fn dark_java_package_paths_and_variables_are_brighter_than_comments() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("Tile.java");
    let package = "package orbit.maps;";
    let import = "import orbit.shapes.Point;";
    let field = "    int width; // Width in cells.";
    let doc = " * Coordinates for one tile.";
    let block = " * One unit per cell.";
    std::fs::write(
        &path,
        [
            "/**",
            doc,
            " */",
            package,
            import,
            "/*",
            block,
            " */",
            "class Tile {",
            field,
            "}",
        ]
        .join("\n"),
    )
    .unwrap();
    let ctx = egui::Context::default();
    ctx.set_theme(egui::Theme::Dark);
    let mut reader = Reader::new(&ctx, Some(path));
    ready(&ctx, &mut reader);
    let frame = highlighted(&ctx, &mut reader, import);
    let plain = color(run(&frame, field), "width");
    for (line, fragment) in [
        (package, "maps"),
        (import, "orbit"),
        (import, "shapes"),
        (import, "."),
        (field, ";"),
    ] {
        assert_eq!(color(run(&frame, line), fragment), plain);
    }
    let comments = [(doc, "Coordinates"), (block, "One unit"), (field, "Width")];
    for (line, fragment) in comments {
        let comment = color(run(&frame, line), fragment);
        let ratio = (luminance(plain) + 0.05) / (luminance(comment) + 0.05);
        assert!(
            ratio >= 1.5,
            "暗色正文相对注释 {fragment:?} 的亮度对比仅为 {ratio:.2}"
        );
        assert_readable(&ctx.style().visuals, &[plain, comment], comment);
    }
}

#[test]
fn rust_and_json_tokens_are_distinct_and_readable_in_both_themes() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = egui::Context::default();
    let rust_line = r#"fn main() { let n: u8 = 42; println!("{n}"); } // coast"#;
    let json_line = r#"{"name": "Tide", "count": 42, "open": true}"#;
    let open = |name, line: &str| {
        let path = dir.path().join(name);
        std::fs::write(&path, line).unwrap();
        let mut reader = Reader::new(&ctx, Some(path));
        ready(&ctx, &mut reader);
        reader
    };
    let mut rust = open("demo.rs", rust_line);
    let mut json = open("theme.json", json_line);
    let name_line = r#"  "name": "Tide","#;
    let count_line = r#"  "count": 42,"#;
    let open_line = r#"  "open": true"#;
    markdown_modes::await_label(&ctx, &mut json, name_line);
    for theme in [egui::Theme::Light, egui::Theme::Dark] {
        ctx.set_theme(theme);
        let rust_frame = highlighted(&ctx, &mut rust, rust_line);
        let json_frame = highlighted(&ctx, &mut json, name_line);
        let code = run(&rust_frame, rust_line);
        let name = run(&json_frame, name_line);
        let count = run(&json_frame, count_line);
        let open = run(&json_frame, open_line);
        assert_eq!(color(code, "main"), color(code, "println"));
        assert_ne!(color(code, "main"), color(code, "("));
        assert_eq!(color(code, "42"), color(count, "42"));
        assert_eq!(color(code, "{n}"), color(name, "Tide"));
        assert_eq!(color(open, "open"), color(name, "name"));
        let mut inks = [
            color(code, "fn"),
            color(code, "main"),
            color(code, "u8"),
            color(code, "//"),
            color(name, "name"),
            color(name, "Tide"),
            color(count, "42"),
            color(open, "true"),
        ];
        assert_readable(&ctx.style().visuals, &inks, color(code, "//"));
        inks.sort_by_key(|ink| ink.to_array());
        assert!(inks.windows(2).all(|pair| pair[0] != pair[1]));
    }
}

#[test]
fn light_syntax_inks_stand_apart_and_remain_readable_under_marks() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Tile.java");
    let line = r#"class Tile { int size = brush.paint("sky", 42, true, this.value); } // note"#;
    std::fs::write(&path, line).unwrap();
    let ctx = egui::Context::default();
    ctx.set_theme(egui::Theme::Light);
    let mut reader = Reader::new(&ctx, Some(path));
    ready(&ctx, &mut reader);

    let tokens = [
        "size", "class", "Tile", "paint", "sky", "42", "true", "value", "//",
    ];
    let inks = |frame: &egui::FullOutput| {
        let code = run(frame, line);
        tokens.map(|token| color(code, token))
    };
    let original = highlighted(&ctx, &mut reader, line);
    let normal = inks(&original);
    let perceptual = normal.map(oklab);
    for (index, &[l, a, b]) in perceptual.iter().enumerate() {
        assert_contrast(normal[index], ctx.style().visuals.panel_fill, 7.0);
        for (other, &[ol, oa, ob]) in perceptual[..index].iter().enumerate() {
            let distance = (l - ol).hypot(a - oa).hypot(b - ob);
            let minimum = if other == 0 { 0.20 } else { 0.10 };
            assert!(
                distance >= minimum,
                "{} 与 {} 的浅色色差仅为 {distance:.3}",
                tokens[index],
                tokens[other]
            );
        }
    }

    let paper = ctx.style().visuals.selection.bg_fill;
    let code_start = run(&original, line).pos + egui::vec2(2.0, 4.0);
    click(&ctx, &mut reader, code_start, egui::PointerButton::Primary);
    find_input(
        &ctx,
        &mut reader,
        vec![key_event(Key::A, Modifiers::COMMAND)],
    );
    let selected = scroll_frame(&ctx, &mut reader, WINDOW, vec![]);
    assert!(selected.shapes.iter().any(|s| matches!(&s.shape,
        egui::Shape::Rect(rect) if rect.fill == paper && rect.rect.contains(code_start)
    )));
    let marked = inks(&selected);
    for (index, &ink) in marked.iter().enumerate() {
        assert_contrast(ink, paper, 7.0);
        assert!(
            !marked[..index].contains(&ink),
            "{} 在选区内丢失了语法色",
            tokens[index]
        );
    }

    // 命中横跨多种词元，并切开两端的词元，能检出选区墨色泄漏到未命中字形的问题。
    let needle = r#"ky", 42, true, this.va"#;
    let start = line.find(needle).unwrap() as u64;
    find_input(
        &ctx,
        &mut reader,
        vec![key_event(Key::Home, Modifiers::NONE)],
    );
    find_input(
        &ctx,
        &mut reader,
        vec![key_event(Key::F, Modifiers::COMMAND)],
    );
    find_input(&ctx, &mut reader, vec![egui::Event::Text(needle.into())]);
    await_find(
        &ctx,
        &mut reader,
        vast::SearchStatus::Found(start..start + needle.len() as u64),
    );
    let hit = scroll_frame(&ctx, &mut reader, WINDOW, vec![]);
    let hit_code = run(&hit, line);
    let selected_code = run(&selected, line);
    for fragment in ["ky", "42", "true", "this", "va"] {
        assert_eq!(
            color(hit_code, fragment),
            color(selected_code, fragment),
            "{fragment}"
        );
    }
    for fragment in ["class", "sky", "lue", "//"] {
        assert_eq!(
            color(hit_code, fragment),
            color(run(&original, line), fragment),
            "{fragment}"
        );
    }
}

#[test]
fn comment_ink_follows_partial_selection_and_search_hit_in_both_themes() {
    for theme in [egui::Theme::Dark, egui::Theme::Light] {
        check_marked_comment(theme);
    }
}

fn check_marked_comment(theme: egui::Theme) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("Tile.java");
    let line = "int width; // first middle last";
    std::fs::write(&path, line).unwrap();
    let ctx = egui::Context::default();
    ctx.set_theme(theme);
    let mut reader = Reader::new(&ctx, Some(path));
    ready(&ctx, &mut reader);
    let original = highlighted(&ctx, &mut reader, line);
    let code = run(&original, line);
    let plain = color(code, "width");
    let comment = color(code, "middle");
    let start = line.find("middle").unwrap();
    let range = start as u64..(start + "middle".len()) as u64;
    let cell = ctx.fonts_mut(|fonts| fonts.glyph_width(&FontId::monospace(FONT_SIZE), '0'));
    let middle = code.pos + egui::vec2((start as f32 + 0.5) * cell, 5.0);
    let paper = ctx.style().visuals.selection.bg_fill;
    let check_mark = |frame: &egui::FullOutput| {
        assert!(
            frame
                .shapes
                .iter()
                .any(|s| matches!(&s.shape, egui::Shape::Rect(rect)
            if rect.fill == paper && rect.rect.contains(middle)))
        );
        let code = run(frame, line);
        let marked = color(code, "middle");
        if theme == egui::Theme::Dark {
            assert!(luminance(marked) > luminance(comment));
            assert_contrast(marked, paper, 4.5);
        } else {
            assert!(luminance(marked) < luminance(comment));
            assert_contrast(marked, paper, 7.0);
        }
        for fragment in ["first", "last"] {
            assert_eq!(color(code, fragment), comment);
        }
        assert_eq!(color(code, "width"), plain);
    };
    click(&ctx, &mut reader, middle, egui::PointerButton::Primary);
    reader.editor.cursor.place(range.start, false);
    reader.editor.cursor.place(range.end, true);
    check_mark(&scroll_frame(&ctx, &mut reader, WINDOW, vec![]));
    find_input(
        &ctx,
        &mut reader,
        vec![key_event(Key::Home, Modifiers::NONE)],
    );
    assert!(reader.editor.cursor.selection().is_empty());
    find_input(
        &ctx,
        &mut reader,
        vec![key_event(Key::F, Modifiers::COMMAND)],
    );
    find_input(&ctx, &mut reader, vec![egui::Event::Text("middle".into())]);
    await_find(&ctx, &mut reader, vast::SearchStatus::Found(range));
    check_mark(&scroll_frame(&ctx, &mut reader, WINDOW, vec![]));
}

#[test]
fn search_marks_and_selection_overlay_java_syntax_text() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Main.java");
    let line = "class Main {}";
    std::fs::write(&path, line).unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(path));
    ready(&ctx, &mut reader);
    let original = highlighted(&ctx, &mut reader, line);
    let keyword = color(run(&original, line), "class");
    let first_letter = run(&original, line).pos + egui::vec2(2.0, 4.0);
    let check_overlay = |frame: &egui::FullOutput| {
        let text_index = frame
            .shapes
            .iter()
            .position(|item| {
                matches!(&item.shape,
            egui::Shape::Text(text) if text.galley.text() == line)
            })
            .unwrap();
        assert!(frame.shapes[..text_index].iter().any(|item| matches!(&item.shape,
            egui::Shape::Rect(shape) if shape.fill == ctx.style().visuals.selection.bg_fill && shape.rect.contains(first_letter)
        )));
        assert_eq!(color(run(frame, line), "class"), keyword);
    };
    click(
        &ctx,
        &mut reader,
        first_letter,
        egui::PointerButton::Primary,
    );
    find_input(
        &ctx,
        &mut reader,
        vec![key_event(Key::A, Modifiers::COMMAND)],
    );
    check_overlay(&scroll_frame(&ctx, &mut reader, WINDOW, vec![]));
    find_input(
        &ctx,
        &mut reader,
        vec![key_event(Key::Home, Modifiers::NONE)],
    );
    find_input(
        &ctx,
        &mut reader,
        vec![key_event(Key::F, Modifiers::COMMAND)],
    );
    find_input(&ctx, &mut reader, vec![egui::Event::Text("class".into())]);
    await_find(&ctx, &mut reader, vast::SearchStatus::Found(0..5));
    check_overlay(&scroll_frame(&ctx, &mut reader, WINDOW, vec![]));
}

#[test]
fn dragging_the_vertical_thumb_to_a_large_logs_end_paints_thread_state_colors() {
    use std::io::{Seek, SeekFrom};
    let mut file = tempfile::Builder::new().suffix(".log").tempfile().unwrap();
    crate::test_support::mark_sparse(file.as_file());
    let head = "ERROR startup record";
    let tail = "java.lang.Thread.State: BLOCKED (on object monitor)";
    writeln!(file, "{head}").unwrap();
    file.write_all("INFO running\n".repeat(64).as_bytes())
        .unwrap();
    let tail_start = (100_u64 << 30) + 241;
    file.seek(SeekFrom::Start(tail_start - 1)).unwrap();
    write!(file, "\n{tail}").unwrap();

    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(file.path().to_owned()));
    ready(&ctx, &mut reader);
    let first = highlighted(&ctx, &mut reader, head);
    let severity_ink = color(run(&first, head), "ERROR");
    let plain_ink = color(run(&first, head), "startup");
    assert_ne!(severity_ink, plain_ink);

    let frame = scroll_frame(
        &ctx,
        &mut reader,
        WINDOW,
        vec![egui::Event::PointerMoved((WINDOW * 0.5).to_pos2())],
    );
    let track = painted_thumb_areas(&frame)[1].unwrap();
    let start = thumb_in_area(&frame, track).center();
    drag_primary(
        &ctx,
        &mut reader,
        start,
        egui::pos2(start.x, track.bottom()),
    );
    ready(&ctx, &mut reader);
    assert_eq!(
        reader.documents.display().unwrap().view().unwrap().anchor,
        tail_start
    );
    let last = highlighted(&ctx, &mut reader, tail);
    assert_eq!(color(run(&last, tail), "BLOCKED"), severity_ink);
    assert_eq!(color(run(&last, tail), "monitor"), plain_ink);
}
