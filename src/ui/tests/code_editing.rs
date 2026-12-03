use super::editing::{contents, opened_named};
use super::*;

fn select(reader: &mut Reader, anchor: u64, head: u64) {
    reader.editor.cursor.place(anchor, false);
    reader.editor.cursor.place(head, true);
    reader.editor.active = true;
}

fn press(ctx: &egui::Context, reader: &mut Reader, key: Key, modifiers: Modifiers) {
    find_input(ctx, reader, vec![key_event(key, modifiers)]);
}

#[test]
fn tab_inserts_four_spaces_even_between_characters() {
    let (_directory, _, ctx, mut reader) = opened_named("代码.py", "中a文".as_bytes());
    let caret = "中a".len() as u64;
    select(&mut reader, caret, caret);
    press(&ctx, &mut reader, Key::Tab, Modifiers::NONE);
    assert_eq!(contents(&reader), "中a    文");
    assert_eq!(reader.editor.cursor.selection(), caret + 4..caret + 4);
    press(&ctx, &mut reader, Key::Z, Modifiers::COMMAND);
    assert_eq!(contents(&reader), "中a文");
}

#[test]
fn indent_and_outdent_preserve_a_backward_utf16_selection_ending_at_a_line_start() {
    let original = "甲x\r\n\t乙\n尾";
    let bytes: Vec<_> = "\u{feff}"
        .encode_utf16()
        .chain(original.encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect();
    let (_directory, _, ctx, mut reader) = opened_named("代码.rs", &bytes);
    // BOM 不占正文坐标，选区从第三行行首反向延伸到首行的 x 前。
    select(&mut reader, 14, 2);
    press(&ctx, &mut reader, Key::Tab, Modifiers::NONE);
    assert_eq!(contents(&reader), "    甲x\r\n    \t乙\n尾");
    assert_eq!(
        (reader.editor.cursor.anchor, reader.editor.cursor.head),
        (30, 10)
    );
    press(&ctx, &mut reader, Key::Tab, Modifiers::SHIFT);
    assert_eq!(contents(&reader), original);
    assert_eq!(
        (reader.editor.cursor.anchor, reader.editor.cursor.head),
        (14, 2)
    );
    press(&ctx, &mut reader, Key::Z, Modifiers::COMMAND);
    assert_eq!(contents(&reader), "    甲x\r\n    \t乙\n尾");
    press(&ctx, &mut reader, Key::Z, Modifiers::COMMAND);
    assert!(!reader.documents.display().unwrap().is_dirty());
    press(&ctx, &mut reader, Key::Y, Modifiers::COMMAND);
    assert_eq!(contents(&reader), "    甲x\r\n    \t乙\n尾");
}

#[test]
fn outdent_removes_one_level_and_leaves_unindented_lines_alone() {
    let original = "\ta\r\n  b\n      c\rd";
    let (_directory, _, ctx, mut reader) = opened_named("代码.rs", original.as_bytes());
    let end = original.len() as u64;
    select(&mut reader, end, end);
    press(&ctx, &mut reader, Key::Tab, Modifiers::SHIFT);
    assert_eq!(reader.documents.display().unwrap().revision(), 0);
    select(&mut reader, 0, end);
    press(&ctx, &mut reader, Key::Tab, Modifiers::SHIFT);
    assert_eq!(contents(&reader), "a\r\nb\n  c\rd");
    press(&ctx, &mut reader, Key::Z, Modifiers::COMMAND);
    assert_eq!(contents(&reader), original);
}

#[test]
fn enter_inherits_only_indentation_before_the_selection_and_uses_the_original_line_ending() {
    let original = " \t  value\r\nrest\n";
    let (_directory, _, ctx, mut reader) = opened_named("代码.py", original.as_bytes());
    select(&mut reader, original.find("rest").unwrap() as u64, 5);
    press(&ctx, &mut reader, Key::Enter, Modifiers::NONE);
    assert_eq!(contents(&reader), " \t  v\r\n      rest\n");
    assert_eq!(reader.editor.cursor.head, 13);
    press(&ctx, &mut reader, Key::Z, Modifiers::COMMAND);
    assert_eq!(contents(&reader), original);
    select(&mut reader, 1, 1);
    press(&ctx, &mut reader, Key::Enter, Modifiers::NONE);
    assert_eq!(contents(&reader), " \r\n \t  value\r\nrest\n");
}

#[test]
fn line_comments_round_trip_a_partial_multiline_selection_with_blank_lines() {
    let original = "  甲\r\n \t\n    乙\r尾";
    let (_directory, _, ctx, mut reader) = opened_named("代码.rs", original.as_bytes());
    let end = original.find('尾').unwrap() as u64;
    select(&mut reader, end, 2);
    press(&ctx, &mut reader, Key::Slash, Modifiers::COMMAND);
    assert_eq!(contents(&reader), "  // 甲\r\n \t\n    // 乙\r尾");
    assert!(reader.editor.cursor.anchor > reader.editor.cursor.head);
    press(&ctx, &mut reader, Key::Slash, Modifiers::COMMAND);
    assert_eq!(contents(&reader), original);
    press(&ctx, &mut reader, Key::Z, Modifiers::COMMAND);
    assert_eq!(contents(&reader), "  // 甲\r\n \t\n    // 乙\r尾");
    press(&ctx, &mut reader, Key::Z, Modifiers::COMMAND);
    assert!(!reader.documents.display().unwrap().is_dirty());
}

#[test]
fn comment_shortcut_at_the_caret_only_changes_its_own_line() {
    let original = "first\n\tprint(甲)\nlast";
    let (_directory, _, ctx, mut reader) = opened_named("代码.py", original.as_bytes());
    let caret = original.find('甲').unwrap() as u64;
    select(&mut reader, caret, caret);
    // 某些键盘布局需要 Shift 才能产生逻辑斜杠。
    press(
        &ctx,
        &mut reader,
        Key::Slash,
        Modifiers::COMMAND | Modifiers::SHIFT,
    );
    assert_eq!(contents(&reader), "first\n\t# print(甲)\nlast");
    assert_eq!(reader.editor.cursor.selection(), caret + 2..caret + 2);
    press(&ctx, &mut reader, Key::Slash, Modifiers::COMMAND);
    assert_eq!(contents(&reader), original);
    assert_eq!(reader.editor.cursor.selection(), caret..caret);
}

#[test]
fn comment_shortcut_uses_the_language_with_highlighting_off_and_keeps_extra_spaces() {
    for (name, source, expected) in [
        ("代码.py", "  #one\n#  two", "  one\n two"),
        ("查询.sql", "  --one\n--  two", "  one\n two"),
        ("模板.html", "<p>x</p>", "<p>x</p>"),
    ] {
        let (_directory, _, ctx, mut reader) = opened_named(name, source.as_bytes());
        reader
            .documents
            .display_mut()
            .unwrap()
            .set_highlight_enabled(false);
        press(&ctx, &mut reader, Key::A, Modifiers::COMMAND);
        press(&ctx, &mut reader, Key::Slash, Modifiers::COMMAND);
        assert_eq!(contents(&reader), expected, "{name}");
        assert_eq!(
            reader.documents.display().unwrap().is_dirty(),
            source != expected
        );
    }
}

#[test]
fn code_shortcuts_respect_ime_composition_and_read_only_source() {
    let keys = || {
        [
            key_event(Key::Tab, Modifiers::NONE),
            key_event(Key::Tab, Modifiers::SHIFT),
            key_event(Key::Slash, Modifiers::COMMAND),
            key_event(Key::Enter, Modifiers::NONE),
        ]
    };
    let (_directory, _, ctx, mut reader) = opened_named("代码.rs", b"    x");
    select(&mut reader, 4, 5);
    let mut composition = vec![egui::Event::Ime(egui::ImeEvent::Preedit("ci".into()))];
    composition.extend(keys());
    find_input(&ctx, &mut reader, composition);
    assert_eq!(contents(&reader), "    x");
    assert_eq!(reader.editor.cursor.selection(), 4..5);
    assert!(!reader.documents.display().unwrap().is_dirty());

    let (_directory, _, ctx, mut reader) = opened_named("只读.rs", b"    x\n\xff");
    assert!(!reader.documents.display().unwrap().is_editable());
    select(&mut reader, 4, 5);
    find_input(&ctx, &mut reader, keys().into());
    assert!(!reader.documents.display().unwrap().is_dirty());
}
