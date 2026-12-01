use super::*;

#[test]
fn window_menu_exposes_new_window_and_toggles_wrapping_without_editing_the_file() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let line = "text ".repeat(100);
    std::fs::write(file.path(), &line).unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(file.path().into()));
    ready(&ctx, &mut reader);
    assert!(!reader.word_wrap);
    let rows = |reader: &Reader| reader.session.as_ref().unwrap().view().unwrap().rows.len();
    assert_eq!(rows(&reader), 1);

    for enabled in [true, false] {
        click(
            &ctx,
            &mut reader,
            egui::pos2(120.0, 60.0),
            egui::PointerButton::Secondary,
        );
        let menu = painted_text(&ctx, &mut reader);
        let item_y = |name| menu.iter().find(|(label, _)| label == name).unwrap().1.y;
        assert!(item_y("Open File…") < item_y("New Window"));
        assert!(menu.iter().all(|(label, _)| label != "Format JSON"));
        let (_, wrap) = menu.iter().find(|(label, _)| label == "Word Wrap").unwrap();
        click(&ctx, &mut reader, *wrap, egui::PointerButton::Primary);
        ready(&ctx, &mut reader);
        let session = reader.session.as_ref().unwrap();
        assert_eq!(reader.word_wrap, enabled);
        assert_eq!(session.word_wrap(), enabled);
        assert_eq!(rows(&reader) > 1, enabled);
        assert!(!session.is_dirty());
        assert_eq!(session.read_text(0..line.len() as u64).unwrap(), line);
    }
}
