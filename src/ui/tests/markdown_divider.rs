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
            assert_eq!(clip.right(), adjusted);
        } else {
            assert_eq!(clip.left(), adjusted);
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

#[test]
fn double_clicking_the_markdown_divider_restores_equal_widths() {
    let (_file, ctx, mut reader) = split_reader();
    let adjusted = drag_divider(&ctx, &mut reader, WINDOW.x / 2.0, 625.0);
    let on_handle = egui::pos2(adjusted + 1.0, 100.0);
    // 两次松开相距很近，第一次落在源码区时应只算作分隔线上的一次单击。
    click(
        &ctx,
        &mut reader,
        on_handle - egui::vec2(3.0, 0.0),
        PointerButton::Primary,
    );
    click(&ctx, &mut reader, on_handle, PointerButton::Primary);
    assert_eq!(
        divider_x(&scroll_frame(&ctx, &mut reader, WINDOW, vec![])),
        adjusted
    );
    click(&ctx, &mut reader, on_handle, PointerButton::Primary);
    assert_eq!(
        divider_x(&scroll_frame(&ctx, &mut reader, WINDOW, vec![])),
        WINDOW.x / 2.0
    );
    let wider = egui::vec2(1200.0, WINDOW.y);
    assert_eq!(
        divider_x(&scroll_frame(&ctx, &mut reader, wider, vec![])),
        wider.x / 2.0
    );
}

#[test]
fn a_batched_double_click_preserves_source_selection_and_typing_on_either_side() {
    for (target, passes) in [(325.0, 1), (625.0, 2)] {
        let (_file, ctx, mut reader) = split_reader();
        ctx.options_mut(|options| {
            options.max_passes = std::num::NonZeroUsize::new(passes).unwrap()
        });
        drag_divider(&ctx, &mut reader, WINDOW.x / 2.0, target);
        let source = markdown_modes::await_label(&ctx, &mut reader, SOURCE);
        click(&ctx, &mut reader, source, PointerButton::Primary);
        find_input(
            &ctx,
            &mut reader,
            vec![key_event(Key::A, Modifiers::COMMAND)],
        );
        let focus = ctx
            .memory(|memory| memory.focused())
            .expect("源码应持有输入焦点");
        let pos = egui::pos2(target + 1.0, 100.0);
        scroll_frame(&ctx, &mut reader, WINDOW, double_click_events(pos));
        assert_eq!(ctx.memory(|memory| memory.focused()), Some(focus));
        assert_eq!(reader.editor.cursor.selection(), 0..SOURCE.len() as u64);
        let typed = scroll_frame(
            &ctx,
            &mut reader,
            WINDOW,
            vec![Event::Text("# 替换".into())],
        );
        assert_eq!(divider_x(&typed), WINDOW.x / 2.0);
        let session = reader.documents.source().unwrap();
        assert_eq!(
            session.read_text(0..session.length().unwrap()).unwrap(),
            "# 替换"
        );
    }
}

fn double_click_events(pos: Pos2) -> Vec<Event> {
    let mut events = vec![Event::PointerMoved(pos)];
    events.extend(
        [true, false, true, false].map(|pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        }),
    );
    events
}

#[test]
fn double_click_in_one_frame_equalizes_the_space_beside_the_folder_tree() {
    let (_file, ctx, mut reader) = split_reader();
    let folder = tempfile::tempdir().unwrap();
    reader.open_current_path(&ctx, folder.path().to_owned());
    let clips = |output: &egui::FullOutput| {
        let [gutter, source, preview] = ["1", SOURCE, "Note"].map(|label| {
            output
                .shapes
                .iter()
                .find_map(|item| match &item.shape {
                    egui::Shape::Text(text) if text.galley.text() == label => Some(item.clip_rect),
                    _ => None,
                })
                .expect("两栏均应显示文档")
        });
        assert_eq!(gutter.right(), source.left());
        [gutter.union(source), preview]
    };
    let [source, preview] = clips(&scroll_frame(&ctx, &mut reader, WINDOW, vec![]));
    assert!(source.left() > 0.0);
    let start = egui::pos2(source.right(), 100.0);
    let pos = start + egui::vec2(50.0, 0.0);
    drag_primary(&ctx, &mut reader, start, pos);
    let [adjusted, _] = clips(&scroll_frame(&ctx, &mut reader, WINDOW, vec![]));
    assert_eq!(adjusted.right(), pos.x);
    let reset = scroll_frame(&ctx, &mut reader, WINDOW, double_click_events(pos));
    let [left, right] = clips(&reset);
    assert_eq!(left.left(), source.left());
    assert_eq!(right.right(), preview.right());
    assert_eq!(left.right(), right.left());
    assert!((left.width() - right.width()).abs() <= 1.0);
}
