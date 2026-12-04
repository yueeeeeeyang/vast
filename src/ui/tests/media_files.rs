use super::*;
use egui::PointerButton;
use file_actions::OpenTarget;
use markdown_modes::await_label;
use media_preview::MediaKind;
use split::Direction;
use std::path::Path;

fn await_media(ctx: &egui::Context, window: &mut Workspace, kind: MediaKind, path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        frame(ctx, window, Default::default());
        if let Some(media) = window
            .documents
            .media()
            .filter(|media| media.path() == path)
        {
            assert_eq!(media.kind(), kind);
            if media.open_result().unwrap() {
                break;
            }
        }
        assert!(
            Instant::now() < deadline,
            "等待 {} 的预览超时",
            path.display()
        );
        thread::sleep(Duration::from_millis(1));
    }
    let labels = painted_text(ctx, window);
    assert!(labels.iter().any(|(label, _)| label == kind.label()));
    assert!(
        labels
            .iter()
            .all(|(label, _)| label != "Editable" && label != "UTF-8")
    );
    assert!(window.documents.source().is_none() && !window.can_save_as());
}

#[test]
fn image_and_font_open_from_startup_tree_and_split_without_text_editing() {
    let dir = tempfile::tempdir().unwrap();
    let png = dir.path().join("图标.PNG");
    let ttf = dir.path().join("字体.TtF");
    std::fs::write(&png, include_bytes!("../../../assets/vast.png")).unwrap();
    std::fs::write(&ttf, include_bytes!("../../../assets/fonts/Seti.ttf")).unwrap();
    let ctx = egui::Context::default();
    let mut window = Workspace::new(&ctx, Some(png.clone()));
    await_media(&ctx, &mut window, MediaKind::Image, &png);
    assert_eq!(window.terminal_directory(None).unwrap(), dir.path());
    window.open_current_path(&ctx, dir.path().into());
    let font_row = await_label(&ctx, &mut window, "字体.TtF");
    click(&ctx, &mut window, font_row, PointerButton::Primary);
    await_media(&ctx, &mut window, MediaKind::Font, &ttf);
    let original = window.active;
    window.accept_picker(
        &ctx,
        OpenTarget::Split(Direction::Down),
        Ok(Some(png.clone())),
    );
    await_media(&ctx, &mut window, MediaKind::Image, &png);
    assert_eq!(window.panes.len(), 2);
    let workspace::Pane::Document(previous) = &window.panes[&original] else {
        panic!("原字体窗格应保留");
    };
    assert_eq!(previous.documents.path(), Some(ttf.as_path()));
    find_input(
        &ctx,
        &mut window,
        vec![
            egui::Event::Text("误输入".into()),
            key_event(Key::S, Modifiers::COMMAND),
        ],
    );
    assert_eq!(
        std::fs::read(png).unwrap(),
        include_bytes!("../../../assets/vast.png").as_slice()
    );
}

#[test]
fn trashed_clean_document_or_image_becomes_a_draft_and_other_files_stay_open() {
    let dir = tempfile::tempdir().unwrap();
    let text = dir.path().join("正文.txt");
    let image = dir.path().join("图像.png");
    std::fs::write(&text, "磁盘文本").unwrap();
    std::fs::write(&image, include_bytes!("../../../assets/vast.png")).unwrap();
    let ctx = egui::Context::default();
    let mut window = Workspace::new(&ctx, Some(text.clone()));
    ready(&ctx, &mut window);
    window.on_tree_trashed(&ctx, &image);
    assert_eq!(window.documents.path(), Some(text.as_path()));
    for path in [&text, &image] {
        if path == &image {
            window.open_current_path(&ctx, path.clone());
            await_media(&ctx, &mut window, MediaKind::Image, path);
        }
        std::fs::rename(path, path.with_extension("moved")).unwrap();
        window.on_tree_trashed(&ctx, path);
        ready(&ctx, &mut window);
        let document = window.documents.source().unwrap();
        assert!(document.path().is_none() && document.is_editable() && !document.is_dirty());
        assert_eq!(document.length(), Some(0));
    }
}

#[test]
fn svg_context_menu_switches_to_source_and_protects_edits_before_preview() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("图形.svg");
    let source = r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10"/></svg>"#;
    std::fs::write(&path, source).unwrap();
    let ctx = egui::Context::default();
    let mut window = Workspace::new(&ctx, Some(path.clone()));
    await_media(&ctx, &mut window, MediaKind::Image, &path);
    let middle = ctx.content_rect().center();
    click(&ctx, &mut window, middle, PointerButton::Secondary);
    let edit = await_label(&ctx, &mut window, "查看 SVG 源码");
    click(&ctx, &mut window, edit, PointerButton::Primary);
    ready(&ctx, &mut window);
    let session = window.documents.display().unwrap();
    assert_eq!(session.language_mode(), vast::LanguageMode::Auto);
    assert_eq!(
        session.highlight_language(),
        Some(vast::SyntaxLanguage::Xml)
    );
    await_label(&ctx, &mut window, "XML");
    window
        .documents
        .source_mut()
        .unwrap()
        .replace(0..0, " ")
        .unwrap();
    click(&ctx, &mut window, middle, PointerButton::Secondary);
    let preview = await_label(&ctx, &mut window, "预览 SVG 图片");
    click(&ctx, &mut window, preview, PointerButton::Primary);
    assert!(window.files.has_dialog());
    let cancel = await_label(&ctx, &mut window, "Cancel");
    click(&ctx, &mut window, cancel, PointerButton::Primary);
    assert!(window.documents.source().unwrap().is_dirty());
    assert_eq!(std::fs::read_to_string(path).unwrap(), source);
}

#[test]
fn corrupt_media_reports_the_path_and_does_not_create_a_split() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("损坏.ttf");
    std::fs::write(&path, b"broken").unwrap();
    let ctx = egui::Context::default();
    let mut window = Workspace::new(&ctx, None);
    ready(&ctx, &mut window);
    window.accept_picker(
        &ctx,
        OpenTarget::Split(Direction::Right),
        Ok(Some(path.clone())),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while window.notifications.message.is_none() {
        frame(&ctx, &mut window, Default::default());
        assert!(Instant::now() < deadline, "等待错误提示超时");
        thread::yield_now();
    }
    assert!(
        window
            .notifications
            .message
            .as_ref()
            .unwrap()
            .contains(path.to_str().unwrap())
    );
    assert_eq!(window.panes.len(), 1);
    assert!(window.documents.source().unwrap().is_editable());
}
