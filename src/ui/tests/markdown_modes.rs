use super::*;
use egui::{Event, ImeEvent, PointerButton};

const READING: &str = "Reading Mode";
const SPLIT: &str = "Split Editor";

fn menu_choice(ctx: &egui::Context, reader: &mut Reader, at: Pos2, title: &str) {
    click(ctx, reader, at, PointerButton::Secondary);
    let labels = painted_text(ctx, reader);
    let position = |name| {
        labels
            .iter()
            .find(|(label, _)| label == name)
            .unwrap_or_else(|| panic!("缺少菜单项 {name}，菜单内容为 {labels:?}"))
            .1
    };
    assert!(position(READING).y < position(SPLIT).y);
    let split = position(SPLIT);
    let open = position("Open File");
    let version = position(concat!("Vast v", env!("CARGO_PKG_VERSION")));
    assert!(
        version.y > position("Save Encoded Copy").y,
        "版本号应位于最后一个菜单操作下方"
    );
    let frame = scroll_frame(ctx, reader, ctx.content_rect().size(), vec![]);
    assert!(
        frame.shapes.iter().any(|shape| matches!(
            &shape.shape, egui::Shape::LineSegment { points: [a, b], .. }
                if a.y == b.y && a.y > split.y && a.y < open.y && a.x < split.x && b.x > split.x
        )),
        "两项 Markdown 模式与原有菜单之间应有横向分割线"
    );
    click(ctx, reader, position(title), PointerButton::Primary);
}

pub(super) fn await_label(ctx: &egui::Context, reader: &mut Reader, title: &str) -> Pos2 {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let labels = painted_text(ctx, reader);
        if let Some((_, at)) = labels.iter().find(|(text, _)| text == title) {
            return *at;
        }
        assert!(
            Instant::now() < deadline,
            "未绘制 {title}，当前画面为 {labels:?}"
        );
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn markdown_menu_switches_between_source_reading_and_live_split() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Notes.MD");
    let original = "# Before";
    std::fs::write(&path, original).unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::default();
    reader.open(&ctx, path.clone());
    ready(&ctx, &mut reader);
    let source = await_label(&ctx, &mut reader, original);
    menu_choice(&ctx, &mut reader, source, READING);
    let heading = await_label(&ctx, &mut reader, "Before");
    let fields = painted_text(&ctx, &mut reader);
    assert!(fields.iter().any(|(s, _)| s == "Read-only"));
    assert!(fields.iter().all(|(s, _)| s != original));
    find_input(
        &ctx,
        &mut reader,
        vec![
            Event::Text("x".into()),
            Event::Paste("y".into()),
            Event::Ime(ImeEvent::Commit("字".into())),
            Event::Cut,
            key_event(Key::Backspace, Modifiers::NONE),
            key_event(Key::Z, Modifiers::COMMAND),
        ],
    );
    assert!(!reader.documents.display().unwrap().is_dirty());
    menu_choice(&ctx, &mut reader, heading, SPLIT);
    let heading = await_label(&ctx, &mut reader, "Before");
    let left = await_label(&ctx, &mut reader, original);
    assert!(left.x < 450.0 && heading.x > 450.0);
    click(&ctx, &mut reader, heading, PointerButton::Primary);
    find_input(&ctx, &mut reader, vec![Event::Paste("忽略".into())]);
    assert!(!reader.documents.display().unwrap().is_dirty());

    click(&ctx, &mut reader, left, PointerButton::Primary);
    find_input(
        &ctx,
        &mut reader,
        vec![
            key_event(Key::A, Modifiers::COMMAND),
            Event::Paste("# After".into()),
        ],
    );
    let updated = await_label(&ctx, &mut reader, "After");
    assert!(updated.x > 450.0 && reader.documents.display().unwrap().is_dirty());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    menu_choice(&ctx, &mut reader, updated, READING);
    let heading = await_label(&ctx, &mut reader, "After");
    menu_choice(&ctx, &mut reader, heading, READING);
    await_label(&ctx, &mut reader, "# After");
    find_input(
        &ctx,
        &mut reader,
        vec![key_event(Key::Z, Modifiers::COMMAND)],
    );
    await_label(&ctx, &mut reader, original);
}

#[test]
fn markdown_modes_are_local_to_the_open_file_and_independent_of_highlighting() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.md");
    let plain = dir.path().join("other.txt");
    std::fs::write(&path, "# Heading").unwrap();
    std::fs::write(&plain, "plain").unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::default();
    reader.open(&ctx, path.clone());
    ready(&ctx, &mut reader);
    reader
        .documents
        .display_mut()
        .unwrap()
        .set_highlight_enabled(false);
    menu_choice(&ctx, &mut reader, egui::pos2(100.0, 50.0), READING);
    await_label(&ctx, &mut reader, "Heading");
    reader.open(&ctx, plain);
    ready(&ctx, &mut reader);
    await_label(&ctx, &mut reader, "plain");
    click(
        &ctx,
        &mut reader,
        egui::pos2(100.0, 50.0),
        PointerButton::Secondary,
    );
    let labels = painted_text(&ctx, &mut reader);
    assert!(labels.iter().any(|(s, _)| s == "Open File"));
    assert!(labels.iter().all(|(s, _)| s != READING && s != SPLIT));
    reader.open(&ctx, path);
    ready(&ctx, &mut reader);
    await_label(&ctx, &mut reader, "# Heading");
}
