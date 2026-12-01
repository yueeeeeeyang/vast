use super::*;
use egui::{Event, PointerButton};

const WINDOW: Vec2 = egui::vec2(900.0, 600.0);
const SOURCE: &str = "# Note";

fn split_reader() -> (tempfile::NamedTempFile, egui::Context, Reader) {
    let file = tempfile::Builder::new().suffix(".md").tempfile().unwrap();
    std::fs::write(file.path(), SOURCE).unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(file.path().to_owned()));
    ready(&ctx, &mut reader);
    reader.markdown.mode = markdown::Mode::Split;
    markdown_modes::await_label(&ctx, &mut reader, "Note");
    (file, ctx, reader)
}

pub(super) fn divider_x(frame: &egui::FullOutput) -> f32 {
    frame
        .shapes
        .iter()
        .find_map(|shape| match &shape.shape {
            egui::Shape::LineSegment { points: [a, b], .. }
                if a.x == b.x && (a.y - b.y).abs() > WINDOW.y * 0.8 =>
            {
                Some(a.x)
            }
            _ => None,
        })
        .expect("应绘制贯穿编辑区的分隔线")
}

fn drag_divider(ctx: &egui::Context, reader: &mut Reader, start_x: f32, end_x: f32) -> f32 {
    let start = egui::pos2(start_x, 100.0);
    let end = egui::pos2(end_x, 100.0);
    let button = |pos, pressed| Event::PointerButton {
        pos,
        pressed,
        button: PointerButton::Primary,
        modifiers: Modifiers::NONE,
    };
    let hover = scroll_frame(ctx, reader, WINDOW, vec![Event::PointerMoved(start)]);
    assert_eq!(
        hover.platform_output.cursor_icon,
        egui::CursorIcon::ResizeHorizontal
    );
    scroll_frame(ctx, reader, WINDOW, vec![button(start, true)]);
    let moved = scroll_frame(ctx, reader, WINDOW, vec![Event::PointerMoved(end)]);
    let released = scroll_frame(ctx, reader, WINDOW, vec![button(end, false)]);
    for frame in [&hover, &moved, &released] {
        let boundary = divider_x(frame);
        let hit_width = ctx.style().interaction.resize_grab_radius_side * 2.0;
        assert!(
            !frame.shapes.iter().any(|item| matches!(&item.shape,
                egui::Shape::Rect(shape)
                    if shape.fill.a() > 0 && shape.rect.height() > WINDOW.y * 0.8
                    && shape.rect.width() > 1.0 && shape.rect.width() <= hit_width + 1.0
                    && shape.rect.x_range().expand(1.0).contains(boundary)
            )),
            "分隔线的悬停和拖动区域应保持透明"
        );
    }
    assert_eq!(divider_x(&moved), divider_x(&released));
    divider_x(&released)
}

#[test]
fn dragging_the_divider_resizes_both_panes_and_preserves_source_selection() {
    let (_file, ctx, mut reader) = split_reader();
    let original = divider_x(&scroll_frame(&ctx, &mut reader, WINDOW, vec![]));
    assert_eq!(original, WINDOW.x / 2.0);
    let source = painted_text(&ctx, &mut reader)
        .into_iter()
        .find(|(text, _)| text == SOURCE)
        .unwrap()
        .1;
    click(&ctx, &mut reader, source, PointerButton::Primary);
    find_input(
        &ctx,
        &mut reader,
        vec![key_event(Key::A, Modifiers::COMMAND)],
    );
    let selection = reader.editor.cursor.selection();
    assert_eq!(selection, 0..SOURCE.len() as u64);
    let grab = ctx.style().interaction.resize_grab_radius_side * 0.5;
    let adjusted = drag_divider(&ctx, &mut reader, original + grab, 625.0 + grab);
    assert_eq!(adjusted, 625.0);
    let settled = scroll_frame(&ctx, &mut reader, WINDOW, vec![Event::PointerGone]);
    assert_eq!(divider_x(&settled), adjusted);
    for (label, source_side) in [(SOURCE, true), ("Note", false)] {
        let clip = settled
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == label => Some(shape.clip_rect),
                _ => None,
            })
            .expect("两栏应继续绘制文字");
        if source_side {
            assert_eq!(clip.right(), adjusted - EXPECTED_CONTENT_PADDING);
        } else {
            assert_eq!(clip.left(), adjusted + EXPECTED_CONTENT_PADDING);
        }
    }
    assert_eq!(reader.editor.cursor.selection(), selection);
    let wider = egui::vec2(1200.0, WINDOW.y);
    let resized = divider_x(&scroll_frame(&ctx, &mut reader, wider, vec![]));
    assert!((resized / wider.x - adjusted / WINDOW.x).abs() < 0.005);
    scroll_frame(
        &ctx,
        &mut reader,
        wider,
        vec![Event::Text("# Updated".into())],
    );
    assert!(markdown_modes::await_label(&ctx, &mut reader, "Updated").x > adjusted);
}

#[test]
fn dragging_to_either_edge_leaves_room_for_both_panes() {
    let (_file, ctx, mut reader) = split_reader();
    let left = drag_divider(&ctx, &mut reader, WINDOW.x / 2.0, -30.0);
    assert!((120.0..130.0).contains(&left));
    let right = drag_divider(&ctx, &mut reader, left, WINDOW.x + 30.0);
    assert_eq!(WINDOW.x - right, left);
    let narrow = egui::vec2(180.0, WINDOW.y);
    let constrained = divider_x(&scroll_frame(&ctx, &mut reader, narrow, vec![]));
    assert_eq!(constrained, narrow.x / 2.0);
    let restored = divider_x(&scroll_frame(&ctx, &mut reader, WINDOW, vec![]));
    assert_eq!(restored, right);
}
