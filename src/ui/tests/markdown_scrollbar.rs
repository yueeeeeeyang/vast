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

/// 标题必须真正进入阅读窗格，预排版生成的屏外字形不算到达目标。
fn preview_shows(output: &egui::FullOutput, label: &str, pane_left: f32) -> bool {
    output.shapes.iter().any(|item| {
        matches!(&item.shape, egui::Shape::Text(run)
            if run.galley.text() == label && run.pos.x >= pane_left
                && item.clip_rect.contains(run.visual_bounding_rect().center()))
    })
}

#[test]
fn preview_drag_jumps_across_gibibytes_and_returns_to_start() {
    use std::io::{Seek, SeekFrom, Write};
    let mut file = tempfile::Builder::new().suffix(".md").tempfile().unwrap();
    file.write_all(b"# Start\n\n").unwrap();
    // 尾部有单独一页的正常段落，覆盖文件末页很短、需连同上一页显示的情形。
    file.seek(SeekFrom::Start(4 * 1024 * 1024 * 1024 - 32))
        .unwrap();
    file.write_all(b"\n\n# Before the last page\n\n\n\n\n\n\n\n# Final heading\n")
        .unwrap();
    for mode in [markdown::Mode::Reading, markdown::Mode::Split] {
        let ctx = egui::Context::default();
        let mut reader = Reader::new(&ctx, Some(file.path().to_owned()));
        ready(&ctx, &mut reader);
        reader.markdown.mode = mode;
        let pane_left = if mode == markdown::Mode::Split {
            WINDOW.x * 0.5
        } else {
            0.0
        };
        let hover = egui::pos2(WINDOW.x - 80.0, 120.0);
        let wait = |reader: &mut Reader, label: &str| {
            let limit = Instant::now() + Duration::from_secs(8);
            loop {
                let frame = scroll_frame(&ctx, reader, WINDOW, vec![Event::PointerMoved(hover)]);
                if preview_shows(&frame, label, pane_left) {
                    break frame;
                }
                assert!(Instant::now() < limit, "应在阅读窗格内直接显示 {label}");
                thread::yield_now();
            }
        };
        let mut frame = wait(&mut reader, "Start");
        for (bottom, label) in [(true, "Final heading"), (false, "Start")] {
            let rail = painted_thumb_areas(&frame)[1].expect("应允许从极远位置拖回第一页");
            let thumb = thumb_in_area(&frame, rail).center();
            let target = if bottom {
                rail.right_bottom()
            } else {
                rail.right_top()
            };
            scroll_frame(
                &ctx,
                &mut reader,
                WINDOW,
                vec![Event::PointerMoved(thumb), primary_button(thumb, true)],
            );
            scroll_frame(
                &ctx,
                &mut reader,
                WINDOW,
                vec![Event::PointerMoved(target), primary_button(target, false)],
            );
            frame = wait(&mut reader, label);
        }
    }
}

#[test]
fn wheel_crosses_back_and_forth_between_demand_loaded_pages() {
    let mut text = String::new();
    for page in 0..4 {
        let start = text.len();
        for section in 0..35 {
            text.push_str(&format!("# Page {page} heading {section}\n\n"));
        }
        // 大注释不占预览行高，允许用普通滚轮步长跨过 64 KiB 源页边界。
        text.push_str("<!--");
        text.extend(std::iter::repeat_n(
            'x',
            start + vast::MARKDOWN_PAGE_BYTES as usize - text.len() - 5,
        ));
        text.push_str("-->\n\n");
    }
    let file = tempfile::Builder::new().suffix(".md").tempfile().unwrap();
    std::fs::write(file.path(), text).unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(file.path().to_owned()));
    ready(&ctx, &mut reader);
    reader.markdown.mode = markdown::Mode::Reading;
    let mut sequence = vec![(0.0, "Page 0 heading 0")];
    sequence.extend([
        (-160.0, "Page 1 heading 3"),
        (-160.0, "Page 2 heading 3"),
        (-160.0, "Page 3 heading 34"),
        (160.0, "Page 2 heading 6"),
        (160.0, "Page 0 heading 0"),
    ]);
    for (delta, target) in sequence {
        let limit = Instant::now() + Duration::from_secs(6);
        loop {
            let frame = scroll_frame(&ctx, &mut reader, WINDOW, wheel_input(delta).events);
            if preview_shows(&frame, target, 0.0) {
                break;
            }
            assert!(Instant::now() < limit, "滚轮应能连续读到 {target}");
            thread::sleep(Duration::from_millis(1));
        }
    }
}

#[test]
fn several_short_rendered_pages_do_not_block_wheel_navigation() {
    let mut text = String::new();
    for page in 0..8 {
        let start = text.len();
        text.push_str(&format!("# Marker {page}\n\n<!--"));
        text.extend(std::iter::repeat_n(
            ' ',
            start + vast::MARKDOWN_PAGE_BYTES as usize - text.len() - 5,
        ));
        text.push_str("-->\n\n");
    }
    let file = tempfile::Builder::new().suffix(".md").tempfile().unwrap();
    std::fs::write(file.path(), text).unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(file.path().to_owned()));
    ready(&ctx, &mut reader);
    reader.markdown.mode = markdown::Mode::Reading;
    for (delta, target) in [(0.0, "Marker 0"), (-80.0, "Marker 7"), (80.0, "Marker 0")] {
        let limit = Instant::now() + Duration::from_secs(5);
        loop {
            let frame = scroll_frame(&ctx, &mut reader, WINDOW, wheel_input(delta).events);
            if preview_shows(&frame, target, 0.0) {
                break;
            }
            assert!(
                Instant::now() < limit,
                "源页渲染后比屏幕短，仍应能读到 {target}"
            );
            thread::sleep(Duration::from_millis(1));
        }
    }
}
