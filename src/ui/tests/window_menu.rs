use super::*;
use egui::PointerButton;

fn click_menu(
    ctx: &egui::Context,
    reader: &mut Reader,
    pos: Pos2,
    button: PointerButton,
) -> egui::FullOutput {
    let size = ctx.content_rect().size();
    let mut press = |pressed| {
        scroll_frame(
            ctx,
            reader,
            size,
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers: Modifiers::NONE,
                },
            ],
        )
    };
    press(true);
    press(false)
}

#[test]
fn theme_menu_is_accessible_at_the_minimum_window_size_in_markdown() {
    let file = tempfile::Builder::new().suffix(".md").tempfile().unwrap();
    std::fs::write(file.path(), "# Vast").unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(file.path().into()));
    ready(&ctx, &mut reader);
    let size = crate::window::COMPACT_WINDOW;
    scroll_frame(&ctx, &mut reader, size, vec![]);
    let pos = egui::pos2(200.0, 140.0);
    click_menu(&ctx, &mut reader, pos, PointerButton::Secondary);
    let mut draw = |events| scroll_frame(&ctx, &mut reader, size, events);
    draw(vec![egui::Event::PointerMoved(pos + egui::vec2(50.0, 0.0))]);
    draw(vec![egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, -250.0),
        modifiers: Modifiers::NONE,
    }]);
    for _ in 0..20 {
        draw(vec![]);
    }
    let visible_label = |output: egui::FullOutput, label: &str| {
        output
            .shapes
            .iter()
            .find_map(|item| {
                let egui::Shape::Text(text) = &item.shape else {
                    return None;
                };
                let center = text.pos + text.galley.size() / 2.0;
                (text.galley.text() == label && item.clip_rect.contains(center)).then_some(center)
            })
            .unwrap_or_else(|| panic!("小窗口中找不到可操作的菜单项 {label}"))
    };
    let theme = visible_label(draw(vec![]), "Theme");
    draw(vec![egui::Event::PointerMoved(theme)]);
    let dark = visible_label(draw(vec![]), "Dark");
    click_menu(&ctx, &mut reader, dark, PointerButton::Primary);
    assert_eq!(
        ctx.options(|options| options.theme_preference),
        egui::ThemePreference::Dark
    );
}

#[test]
fn theme_menu_switches_editor_and_native_window_and_restores_system_tracking() {
    use egui::{SystemTheme, Theme, ThemePreference};

    let ctx = egui::Context::default();
    let mut reader = Reader::new_window(&ctx, None, Default::default());
    let output = ctx.run(
        egui::RawInput {
            system_theme: Some(Theme::Light),
            ..Default::default()
        },
        |ctx| reader.show(ctx),
    );
    assert_eq!(ctx.theme(), Theme::Dark);
    assert_eq!(ctx.options(|o| o.theme_preference), ThemePreference::Dark);
    assert!(
        output.viewport_output[&egui::ViewportId::ROOT]
            .commands
            .iter()
            .any(|command| matches!(command, egui::ViewportCommand::SetTheme(SystemTheme::Dark)))
    );
    ready(&ctx, &mut reader);

    for (label, preference, native) in [
        ("Light", ThemePreference::Light, SystemTheme::Light),
        ("Dark", ThemePreference::Dark, SystemTheme::Dark),
        (
            "System",
            ThemePreference::System,
            SystemTheme::SystemDefault,
        ),
    ] {
        click(
            &ctx,
            &mut reader,
            egui::pos2(120.0, 60.0),
            PointerButton::Secondary,
        );
        let position = |reader: &mut Reader, label: &str| {
            painted_text(&ctx, reader)
                .into_iter()
                .find(|(text, _)| text == label)
                .unwrap()
                .1
        };
        let menu = position(&mut reader, "Theme");
        assert!(position(&mut reader, "Save Encoded Copy").y < menu.y);
        assert!(menu.y < position(&mut reader, concat!("Vast v", env!("CARGO_PKG_VERSION"))).y);
        find_input(&ctx, &mut reader, vec![egui::Event::PointerMoved(menu)]);
        let target = position(&mut reader, label);
        let output = click_menu(&ctx, &mut reader, target, PointerButton::Primary);
        assert!(output.viewport_output[&egui::ViewportId::ROOT].commands.iter().any(
            |command| matches!(command, egui::ViewportCommand::SetTheme(theme) if *theme == native)
        ));
        assert_eq!(ctx.options(|o| o.theme_preference), preference);
        assert!(!egui::Popup::is_any_open(&ctx));
        for system in [Theme::Dark, Theme::Light] {
            frame(
                &ctx,
                &mut reader,
                egui::RawInput {
                    system_theme: Some(system),
                    ..Default::default()
                },
            );
            let expected = match preference {
                ThemePreference::System => system,
                ThemePreference::Light => Theme::Light,
                ThemePreference::Dark => Theme::Dark,
            };
            assert_eq!(ctx.theme(), expected);
        }
    }
}

#[test]
fn open_file_submenu_lists_current_then_new_window_alongside_the_blank_window_action() {
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, None);
    ready(&ctx, &mut reader);
    click(
        &ctx,
        &mut reader,
        egui::pos2(120.0, 60.0),
        PointerButton::Secondary,
    );
    let top = painted_text(&ctx, &mut reader);
    let position = |label| {
        top.iter()
            .find(|(name, _)| name == label)
            .unwrap_or_else(|| panic!("缺少顶级菜单项 {label}"))
            .1
    };
    let open = position("Open File");
    let blank = position("New Window");
    assert!(open.y < blank.y && blank.y < position("Split").y);
    assert_eq!(
        top.iter()
            .filter(|(label, _)| label == "New Window")
            .count(),
        1
    );
    assert!(top.iter().all(|(label, _)| label != "Current"));
    let parent_layer = ctx.layer_id_at(open).unwrap();
    assert_eq!(ctx.layer_id_at(blank), Some(parent_layer));

    find_input(&ctx, &mut reader, vec![egui::Event::PointerMoved(open)]);
    let expanded = painted_text(&ctx, &mut reader);
    let current = expanded
        .iter()
        .find(|(label, _)| label == "Current")
        .expect("展开 Open File 应显示 Current")
        .1;
    let submenu = ctx.layer_id_at(current).unwrap();
    assert_ne!(submenu, parent_layer);
    // 顶级菜单与子菜单各有一个 New Window，只检查子菜单实际绘制的两行。
    let items: Vec<_> = expanded
        .iter()
        .filter(|(_, pos)| ctx.layer_id_at(*pos) == Some(submenu))
        .collect();
    assert_eq!(
        items
            .iter()
            .map(|(label, _)| label.as_str())
            .collect::<Vec<_>>(),
        ["Current", "New Window"]
    );
    assert!(items[0].1.y < items[1].1.y);
}

#[test]
fn window_menu_toggles_wrapping_without_editing_the_file() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let line = "text ".repeat(100);
    std::fs::write(file.path(), &line).unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(file.path().into()));
    ready(&ctx, &mut reader);
    assert!(!reader.word_wrap);
    let rows = |reader: &Reader| {
        reader
            .documents
            .display()
            .unwrap()
            .view()
            .unwrap()
            .rows
            .len()
    };
    assert_eq!(rows(&reader), 1);

    for enabled in [true, false] {
        click(
            &ctx,
            &mut reader,
            egui::pos2(120.0, 60.0),
            egui::PointerButton::Secondary,
        );
        let menu = painted_text(&ctx, &mut reader);
        assert!(menu.iter().all(|(label, _)| label != "Format JSON"));
        let (_, wrap) = menu.iter().find(|(label, _)| label == "Word Wrap").unwrap();
        click(&ctx, &mut reader, *wrap, egui::PointerButton::Primary);
        ready(&ctx, &mut reader);
        let session = reader.documents.display().unwrap();
        assert_eq!(reader.word_wrap, enabled);
        assert_eq!(session.word_wrap(), enabled);
        assert_eq!(rows(&reader) > 1, enabled);
        assert!(!session.is_dirty());
        assert_eq!(session.read_text(0..line.len() as u64).unwrap(), line);
    }
}
