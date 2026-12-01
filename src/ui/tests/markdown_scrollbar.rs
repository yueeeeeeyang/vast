use super::*;
use egui::{Event, PointerButton};

const WINDOW: Vec2 = Vec2::new(900.0, 600.0);

fn primary_button(pos: Pos2, pressed: bool) -> Event {
    Event::PointerButton {
        pos,
        pressed,
        button: PointerButton::Primary,
        modifiers: Modifiers::NONE,
    }
}

fn table(columns: usize, rows: usize) -> String {
    let mut text = "# Start\n\n".to_owned();
    text.push_str(&"| Column heading ".repeat(columns));
    text.push_str("|\n");
    text.push_str(&"| --- ".repeat(columns));
    text.push_str("|\n");
    for row in 0..rows {
        text.push_str(&"| cell ".repeat(columns - 1));
        text.push_str(if row + 1 == rows {
            "| EndMarker |\n"
        } else {
            "| cell |\n"
        });
    }
    text
}

fn preview(text: &str, mode: markdown::Mode) -> (tempfile::NamedTempFile, egui::Context, Reader) {
    let file = tempfile::Builder::new().suffix(".md").tempfile().unwrap();
    std::fs::write(file.path(), text).unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(file.path().to_owned()));
    ready(&ctx, &mut reader);
    reader.markdown.mode = mode;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !painted_text(&ctx, &mut reader)
        .iter()
        .any(|(label, _)| label == "Start")
    {
        assert!(Instant::now() < deadline, "未绘制阅读模式的标题");
        thread::yield_now();
    }
    // 表格第二次布局时才使用实测列宽。
    scroll_frame(&ctx, &mut reader, WINDOW, vec![]);
    (file, ctx, reader)
}

#[test]
fn preview_overlays_only_the_scrollable_axes_and_hides_them_outside() {
    for (columns, rows, axes) in [
        (1, 1, [false, false]),
        (20, 1, [true, false]),
        (1, 75, [false, true]),
        (20, 75, [true, true]),
    ] {
        let (_file, ctx, mut reader) = preview(&table(columns, rows), markdown::Mode::Reading);
        let output = scroll_frame(
            &ctx,
            &mut reader,
            WINDOW,
            vec![Event::PointerMoved(egui::pos2(300.0, 180.0))],
        );
        let areas = painted_thumb_areas(&output);
        assert_eq!(
            areas.map(|area| area.is_some()),
            axes,
            "表格有 {columns} 列、{rows} 行"
        );
        let viewport = Rect::from_min_size(Pos2::ZERO, WINDOW - egui::vec2(0.0, STATUS_BAR_HEIGHT));
        assert!(
            !output.shapes.iter().any(|item| matches!(&item.shape,
                egui::Shape::Rect(shape) if shape.fill.a() > 0 && (0..2).any(|axis| {
                    let rect = shape.rect;
                    rect.size()[axis] >= viewport.size()[axis] - RAIL_WIDTH
                        && rect.size()[1 - axis] <= RAIL_WIDTH
                        && rect.max[1 - axis] <= viewport.max[1 - axis]
                        && rect.min[1 - axis] >= viewport.max[1 - axis] - RAIL_WIDTH
                })
            )),
            "正文边缘不应有贯穿整轴的滚动轨道背景"
        );
        for (axis, area) in areas.into_iter().enumerate() {
            let Some(area) = area else { continue };
            let bar = output
                .shapes
                .iter()
                .find_map(|item| match &item.shape {
                    egui::Shape::Rect(bar) if item.clip_rect == area => Some(bar),
                    _ => None,
                })
                .unwrap();
            assert_eq!(bar.corner_radius, egui::CornerRadius::ZERO);
            assert_eq!(bar.rect.size()[1 - axis], 7.0);
            if axis == 0 {
                assert_eq!(bar.rect.left(), 0.0);
                assert_eq!(bar.rect.bottom(), WINDOW.y - STATUS_BAR_HEIGHT);
            } else {
                assert_eq!(bar.rect.top(), 0.0);
                assert_eq!(bar.rect.right(), WINDOW.x);
            }
        }
        let outside = scroll_frame(&ctx, &mut reader, WINDOW, vec![Event::PointerGone]);
        assert_eq!(painted_thumb_areas(&outside), [None, None]);
    }
}

#[test]
fn preview_thumb_drag_reaches_the_last_table_cell_and_stays_visible_outside() {
    let (_file, ctx, mut reader) = preview(&table(20, 75), markdown::Mode::Reading);
    let outside = egui::pos2(WINDOW.x + 8.0, WINDOW.y + 8.0);
    for axis in 0..2 {
        let shown = scroll_frame(
            &ctx,
            &mut reader,
            WINDOW,
            vec![Event::PointerMoved(egui::pos2(400.0, 200.0))],
        );
        let area = painted_thumb_areas(&shown)[axis].expect("阅读区应显示可拖动的滑块");
        let start = thumb_in_area(&shown, area).center();
        scroll_frame(
            &ctx,
            &mut reader,
            WINDOW,
            vec![Event::PointerMoved(start), primary_button(start, true)],
        );
        let moved = scroll_frame(
            &ctx,
            &mut reader,
            WINDOW,
            vec![Event::PointerMoved(outside)],
        );
        let held = scroll_frame(&ctx, &mut reader, WINDOW, vec![]);
        for frame in [&moved, &held] {
            assert_eq!(painted_thumb_areas(frame)[1 - axis], None);
            assert_eq!(painted_thumb_areas(frame)[axis], Some(area));
        }
        assert!((thumb_in_area(&held, area).max[axis] - area.max[axis]).abs() < 0.01);
        let released = scroll_frame(
            &ctx,
            &mut reader,
            WINDOW,
            vec![primary_button(outside, false)],
        );
        assert_eq!(painted_thumb_areas(&released), [None, None]);
    }
    let end = scroll_frame(&ctx, &mut reader, WINDOW, vec![]);
    assert!(
        end.shapes.iter().any(|item| matches!(&item.shape,
            egui::Shape::Text(text) if text.galley.text() == "EndMarker"
                && item.clip_rect.contains(text.visual_bounding_rect().center())
        )),
        "拖到右下端应能读到最后一个单元格"
    );
}

#[test]
fn fast_drag_to_the_end_keeps_the_last_heading_visible_after_measurement() {
    let mut text = String::from("# Start\n");
    for index in 0..220 {
        text.push_str(&format!("# Section {index}\n"));
    }
    text.push_str("# Final heading\n");
    let (_file, ctx, mut reader) = preview(&text, markdown::Mode::Reading);
    let frame = scroll_frame(
        &ctx,
        &mut reader,
        WINDOW,
        vec![Event::PointerMoved(egui::pos2(300.0, 180.0))],
    );
    let rail = painted_thumb_areas(&frame)[1].unwrap();
    let start = thumb_in_area(&frame, rail).center();
    let end = rail.right_bottom();
    scroll_frame(
        &ctx,
        &mut reader,
        WINDOW,
        vec![Event::PointerMoved(start), primary_button(start, true)],
    );
    scroll_frame(
        &ctx,
        &mut reader,
        WINDOW,
        vec![Event::PointerMoved(end), primary_button(end, false)],
    );
    for _ in 0..10 {
        let page = scroll_frame(&ctx, &mut reader, WINDOW, vec![]);
        if page.shapes.iter().any(|item| {
            matches!(&item.shape,
                egui::Shape::Text(text) if text.galley.text() == "Final heading"
                    && item.clip_rect.contains_rect(text.visual_bounding_rect())
            )
        }) {
            return;
        }
    }
    panic!("快速拖到底后应能看到完整的最后一个标题");
}

#[test]
fn split_panes_show_the_vertical_thumb_only_on_the_hovered_side() {
    let (_file, ctx, mut reader) = preview(&table(1, 75), markdown::Mode::Split);
    for side in [0.25, 0.75, 0.25] {
        let output = scroll_frame(
            &ctx,
            &mut reader,
            WINDOW,
            vec![Event::PointerMoved(egui::pos2(WINDOW.x * side, 120.0))],
        );
        let [None, Some(area)] = painted_thumb_areas(&output) else {
            panic!("悬停栏应只绘制纵向滑块")
        };
        let expected_edge = if side < 0.5 {
            WINDOW.x * 0.5 - ctx.style().interaction.resize_grab_radius_side
        } else {
            WINDOW.x
        };
        assert_eq!(thumb_in_area(&output, area).right(), expected_edge);
    }
}

#[test]
fn dragging_the_source_thumb_past_the_divider_keeps_the_pane_width() {
    let (_file, ctx, mut reader) = preview(&table(1, 75), markdown::Mode::Split);
    let frame = scroll_frame(
        &ctx,
        &mut reader,
        WINDOW,
        vec![Event::PointerMoved(egui::pos2(100.0, 100.0))],
    );
    let rail = painted_thumb_areas(&frame)[1].unwrap();
    let start = thumb_in_area(&frame, rail).center();
    let end = egui::pos2(start.x + 90.0, rail.bottom());
    scroll_frame(
        &ctx,
        &mut reader,
        WINDOW,
        vec![Event::PointerMoved(start), primary_button(start, true)],
    );
    let moved = scroll_frame(&ctx, &mut reader, WINDOW, vec![Event::PointerMoved(end)]);
    let thumb = thumb_in_area(&moved, rail);
    assert_eq!(thumb.right(), rail.right());
    assert_eq!(thumb.bottom(), rail.bottom());
    scroll_frame(&ctx, &mut reader, WINDOW, vec![primary_button(end, false)]);
    let frame = scroll_frame(&ctx, &mut reader, WINDOW, vec![Event::PointerMoved(start)]);
    assert_eq!(painted_thumb_areas(&frame)[1], Some(rail));
}
