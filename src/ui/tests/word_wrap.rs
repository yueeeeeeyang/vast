use super::*;

fn wrapped_reader(text: &str) -> (tempfile::NamedTempFile, egui::Context, Reader) {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), text).unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::default();
    reader.word_wrap = true;
    reader.show_line_numbers = true;
    reader.open(&ctx, file.path().into());
    ready(&ctx, &mut reader);
    (file, ctx, reader)
}

#[test]
fn wrapped_rows_share_line_number_and_selection_keeps_the_original_bytes() {
    let first = "one ".repeat(80);
    let (_file, ctx, mut reader) = wrapped_reader(&format!("{first}\r\nlast"));
    let session = reader.documents.display().unwrap();
    let rows = &session.view().unwrap().rows;
    let wrap_byte = rows[1].start;
    assert_eq!(target_column(&rows[0], Some(wrap_byte), wrap_byte), None);
    assert_eq!(target_column(&rows[1], None, wrap_byte), Some(0));
    assert_eq!(edit_cursor::row_cursor(&rows[0], wrap_byte), None);
    assert_eq!(edit_cursor::row_cursor(&rows[1], wrap_byte).unwrap().0, 0);
    let size = ctx.content_rect().size();
    let output = scroll_frame(&ctx, &mut reader, size, vec![]);
    let mut origins = Vec::new();
    let mut numbers = Vec::new();
    for item in &output.shapes {
        if let egui::Shape::Text(shape) = &item.shape {
            let text = shape.galley.text();
            if text.starts_with("one ") {
                origins.push(shape.pos);
            }
            if matches!(text, "1" | "2" | "3") {
                numbers.push((text, shape.pos.y));
            }
        }
    }
    assert!(origins.len() >= 2);
    assert_eq!(
        numbers.iter().map(|&(n, _)| n).collect::<Vec<_>>(),
        ["1", "2"]
    );
    assert!(numbers[1].1 > origins.last().unwrap().y);
    let cell = ctx.fonts_mut(|fonts| fonts.glyph_width(&editor_font(), '0'));
    drag_primary(
        &ctx,
        &mut reader,
        origins[0] + egui::vec2(cell, 2.0),
        origins[1] + egui::vec2(2.0 * cell, 2.0),
    );
    let selected = reader.editor.cursor.selection();
    assert_eq!(selected, 1..wrap_byte + 2);
    assert_eq!(
        reader
            .documents
            .display()
            .unwrap()
            .read_text(selected)
            .unwrap(),
        first[1..wrap_byte as usize + 2]
    );
    let status = format!("Ln1 Col{}", wrap_byte + 3);
    assert!(
        painted_text(&ctx, &mut reader)
            .iter()
            .any(|(label, _)| label == &status)
    );
}

#[test]
fn a_single_wrapped_line_scrolls_and_moves_the_caret_across_viewports() {
    let (_file, ctx, mut reader) = wrapped_reader(&"a".repeat(12_000));
    let size = ctx.content_rect().size();
    check_scrollbar_layout(&ctx, &mut reader, size, [false, true]);
    let session = reader.documents.display().unwrap();
    let rows = &session.view().unwrap().rows;
    let width = rows[1].start;
    let last = rows.last().unwrap().start;
    assert!(width > 2);
    let mut cursor = edit_cursor::Cursor::default();
    cursor.place(last + 2, false);
    cursor
        .move_by(session, edit_cursor::Motion::Down, true)
        .unwrap();
    assert_eq!(cursor.selection(), last + 2..last + width + 2);
    cursor
        .move_by(session, edit_cursor::Motion::Up, false)
        .unwrap();
    assert_eq!(cursor.head, last + 2);
    let row_height = ctx
        .fonts_mut(|fonts| fonts.row_height(&editor_font()))
        .ceil()
        + ROW_PADDING;
    frame(&ctx, &mut reader, wheel_input(-row_height));
    ready(&ctx, &mut reader);
    let session = reader.documents.display().unwrap();
    assert_eq!(session.view().unwrap().anchor, width);
    assert_eq!(session.view().unwrap().first_line_number, Some(1));
}
