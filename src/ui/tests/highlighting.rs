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

/// 以线性 sRGB 的相对亮度检查实际排版使用的墨色。查找命中和选区共用同一底色。
fn assert_readable(visuals: &egui::Visuals, inks: &[egui::Color32]) {
    let luminance = |color| {
        let rgb = egui::Rgba::from(color);
        0.2126 * rgb.r() + 0.7152 * rgb.g() + 0.0722 * rgb.b()
    };
    for &ink in inks {
        for paper in [visuals.panel_fill, visuals.selection.bg_fill] {
            let foreground = luminance(ink);
            let background = luminance(paper);
            let ratio = (foreground.max(background) + 0.05) / (foreground.min(background) + 0.05);
            assert!(
                ratio >= 4.5,
                "{ink:?} 在 {paper:?} 上的对比度仅为 {ratio:.2}"
            );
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
fn java_styles_theme_and_plain_text_toggle_preserve_the_display_grid() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Tide.Java");
    let line = "class Tide { int n = 42; boolean ok = true; } // coast";
    std::fs::write(&path, format!("{line}\r\n\treturn \"水e\u{301}\";")).unwrap();
    let ctx = egui::Context::default();
    ctx.set_theme(egui::Theme::Light);
    let mut reader = Reader::new(&ctx, Some(path));
    ready(&ctx, &mut reader);
    let light = highlighted(&ctx, &mut reader, line);
    let head = run(&light, line);
    let plain = color(head, "ok");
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
    for token in ["class", "int", "//", "42", "true"] {
        assert_ne!(color(dark_code, token), color(head, token));
    }
    click(
        &ctx,
        &mut reader,
        egui::pos2(330.0, 170.0),
        egui::PointerButton::Secondary,
    );
    let toggle = painted_text(&ctx, &mut reader)
        .into_iter()
        .find(|(label, _)| label == "Syntax Highlighting")
        .unwrap()
        .1;
    click(&ctx, &mut reader, toggle, egui::PointerButton::Primary);
    assert!(!reader.session.as_ref().unwrap().is_highlight_enabled());
    let off = scroll_frame(&ctx, &mut reader, WINDOW, vec![]);
    for text in [line, "    return \"", "水", "e\u{301}", "\";"] {
        let before = run(&dark, text);
        let after = run(&off, text);
        assert_eq!(before.pos, after.pos);
        assert_eq!(before.galley.size(), after.galley.size());
        assert_eq!(after.galley.job.sections.len(), 1);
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
        let plain = ctx.style().visuals.text_color();
        assert_eq!(color(signature, "String"), type_ink);
        assert_eq!(color(allocation, "BasicDataSource ds"), type_ink);
        assert_eq!(color(allocation, "BasicDataSource()"), type_ink);
        assert_eq!(color(expression, "contains"), function_ink);
        assert_eq!(color(expression, "setUrl"), function_ink);
        assert_eq!(color(doc, "@param"), keyword_ink);
        assert_eq!(color(signature, "poolname"), plain);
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
        assert_readable(&ctx.style().visuals, &inks[..5]);
        inks.sort_by_key(|ink| ink.to_array());
        assert!(inks.windows(2).all(|pair| pair[0] != pair[1]));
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
    for theme in [egui::Theme::Light, egui::Theme::Dark] {
        ctx.set_theme(theme);
        let rust_frame = highlighted(&ctx, &mut rust, rust_line);
        let json_frame = highlighted(&ctx, &mut json, json_line);
        let code = run(&rust_frame, rust_line);
        let object = run(&json_frame, json_line);
        assert_eq!(color(code, "main"), color(code, "println"));
        assert_ne!(color(code, "main"), color(code, "("));
        assert_eq!(color(code, "42"), color(object, "42"));
        assert_eq!(color(code, "{n}"), color(object, "Tide"));
        assert_eq!(color(object, "open"), color(object, "name"));
        let mut inks = [
            color(code, "fn"),
            color(code, "main"),
            color(code, "u8"),
            color(code, "//"),
            color(object, "name"),
            color(object, "Tide"),
            color(object, "42"),
            color(object, "true"),
        ];
        assert_readable(&ctx.style().visuals, &inks);
        inks.sort_by_key(|ink| ink.to_array());
        assert!(inks.windows(2).all(|pair| pair[0] != pair[1]));
    }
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
