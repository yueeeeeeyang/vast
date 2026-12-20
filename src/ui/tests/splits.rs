use super::*;
use egui::{Event, PointerButton};

#[test]
fn new_terminal_window_keeps_an_editable_draft_if_startup_fails() {
    let ctx = egui::Context::default();
    let directory = tempfile::tempdir().unwrap();
    let missing = directory.path().join("不存在的终端目录");
    let mut window = Workspace::new_terminal_window(&ctx, missing, Default::default());
    ready(&ctx, &mut window);
    assert!(
        window
            .notifications
            .message
            .as_deref()
            .unwrap()
            .contains("不存在的终端目录")
    );
    let draft = window.documents.source().unwrap();
    assert!(draft.path().is_none() && draft.is_editable());
    find_input(
        &ctx,
        &mut window,
        vec![egui::Event::Text("保留草稿".into())],
    );
    assert_eq!(active_text(&window), "保留草稿");
}
#[cfg(unix)]
#[path = "terminal_departures.rs"]
mod terminal_departures;

#[cfg(unix)]
#[path = "terminal_scrollbar.rs"]
mod terminal_scrollbar;

fn label_position(ctx: &egui::Context, reader: &mut Reader, label: &str) -> Pos2 {
    // 新弹层第一帧用于测量，右对齐按钮的位置由字形矩形决定。
    for _ in 0..2 {
        let output = scroll_frame(ctx, reader, ctx.content_rect().size(), vec![]);
        for item in output.shapes {
            if let egui::Shape::Text(text) = item.shape
                && text.galley.text() == label
            {
                let visible = text
                    .galley
                    .rect
                    .translate(text.pos.to_vec2())
                    .intersect(item.clip_rect);
                if visible.is_positive() {
                    return visible.center();
                }
            }
        }
    }
    panic!("未绘制菜单项或按钮 {label}");
}

pub(super) fn choose_split(
    ctx: &egui::Context,
    reader: &mut Reader,
    origin: Pos2,
    direction: &str,
) -> Pos2 {
    click(ctx, reader, origin, PointerButton::Secondary);
    let split = label_position(ctx, reader, "Split");
    assert!(label_position(ctx, reader, "Close Split").y > split.y);
    find_input(ctx, reader, vec![Event::PointerMoved(split)]);
    let items = painted_text(ctx, reader);
    let directions: Vec<_> = items
        .iter()
        .filter(|(label, _)| matches!(label.as_str(), "Right" | "Left" | "Down" | "Up"))
        .collect();
    assert_eq!(
        directions
            .iter()
            .map(|(label, _)| label.as_str())
            .collect::<Vec<_>>(),
        ["Right", "Left", "Down", "Up"]
    );
    let (_, target) = directions
        .into_iter()
        .find(|(label, _)| label == direction)
        .unwrap();
    click(ctx, reader, *target, PointerButton::Primary);
    assert!(!egui::Popup::is_any_open(ctx));
    if matches!(reader.panes[&reader.active], workspace::Pane::Document(_)) {
        ready(ctx, reader);
    }
    *target
}

fn choose_close(ctx: &egui::Context, reader: &mut Reader, point: Pos2) {
    click(ctx, reader, point, PointerButton::Secondary);
    let close = label_position(ctx, reader, "Close Split");
    click(ctx, reader, close, PointerButton::Primary);
}

fn active_text(reader: &Reader) -> String {
    let session = reader.documents.display().unwrap();
    session.read_text(0..session.length().unwrap()).unwrap()
}

#[test]
fn dropped_file_and_nested_menu_across_divider_target_the_correct_document() {
    let original = tempfile::NamedTempFile::new().unwrap();
    let other = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(original.path(), "原文件").unwrap();
    std::fs::write(other.path(), "另一文件").unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(original.path().into()));
    ready(&ctx, &mut reader);

    let left = egui::pos2(80.0, 50.0);
    let right = egui::pos2(600.0, 50.0);
    choose_split(&ctx, &mut reader, left, "Left");
    assert_eq!(active_text(&reader), "");
    click(&ctx, &mut reader, right, PointerButton::Primary);
    assert_eq!(active_text(&reader), "原文件");
    // 拖放前活动窗格在右侧，文件应该交给鼠标下方的左侧窗格。
    frame(
        &ctx,
        &mut reader,
        egui::RawInput {
            events: vec![Event::PointerMoved(left)],
            dropped_files: vec![egui::DroppedFile {
                path: Some(other.path().into()),
                ..Default::default()
            }],
            ..Default::default()
        },
    );
    ready(&ctx, &mut reader);
    assert_eq!(
        reader.documents.display().unwrap().path(),
        Some(other.path())
    );
    assert_eq!(active_text(&reader), "另一文件");

    // 从左上窗格的右边缘展开菜单，让子菜单覆盖右侧文档，再向下新建窗格。
    let middle = ctx.content_rect().center().x;
    let menu = choose_split(&ctx, &mut reader, egui::pos2(middle - 5.0, 50.0), "Down");
    assert!(menu.x > middle);
    find_input(&ctx, &mut reader, vec![Event::Text("下方草稿".into())]);
    assert_eq!(active_text(&reader), "下方草稿");
    click(&ctx, &mut reader, left, PointerButton::Primary);
    assert_eq!(active_text(&reader), "另一文件");
    click(&ctx, &mut reader, right, PointerButton::Primary);
    assert_eq!(active_text(&reader), "原文件");
    let bottom_left = egui::pos2(80.0, 410.0);
    click(&ctx, &mut reader, bottom_left, PointerButton::Primary);
    assert_eq!(active_text(&reader), "下方草稿");
    click(
        &ctx,
        &mut reader,
        egui::pos2(right.x, bottom_left.y),
        PointerButton::Primary,
    );
    assert_eq!(active_text(&reader), "原文件");
}

#[test]
fn close_split_protects_a_dirty_draft_and_expands_the_surviving_document() {
    let original = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(original.path(), "保留").unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(original.path().into()));
    ready(&ctx, &mut reader);
    let top = egui::pos2(70.0, 80.0);
    choose_split(&ctx, &mut reader, top, "Up");
    find_input(&ctx, &mut reader, vec![Event::Text("草稿".into())]);
    assert_eq!(active_text(&reader), "草稿");

    choose_close(&ctx, &mut reader, top);
    assert!(reader.files.has_dialog());
    let cancel = label_position(&ctx, &mut reader, "Cancel");
    click(&ctx, &mut reader, cancel, PointerButton::Primary);
    assert!(!reader.files.has_dialog());
    frame(&ctx, &mut reader, egui::RawInput::default());
    assert!(reader.layout.is_split());
    assert_eq!(active_text(&reader), "草稿");
    choose_close(&ctx, &mut reader, top);
    let discard = label_position(&ctx, &mut reader, "Discard Changes");
    click(&ctx, &mut reader, discard, PointerButton::Primary);
    ready(&ctx, &mut reader);
    assert!(!reader.layout.is_split());
    click(&ctx, &mut reader, top, PointerButton::Primary);
    assert_eq!(active_text(&reader), "保留");
    assert_eq!(
        reader.documents.display().unwrap().path(),
        Some(original.path())
    );
    choose_close(&ctx, &mut reader, top);
    assert!(!reader.files.has_dialog());
    assert_eq!(active_text(&reader), "保留");
}

fn assert_status_bar(output: egui::FullOutput, bar: Rect, path: &str) {
    let mut position_labels = Vec::new();
    let mut displayed_path = false;
    let mut full_width_background = false;
    for item in output.shapes {
        match item.shape {
            egui::Shape::Rect(rect) if rect.rect == bar => full_width_background = true,
            egui::Shape::Text(text) => {
                let label = text.galley.text();
                let center = text.galley.rect.translate(text.pos.to_vec2()).center();
                if item.clip_rect.contains(center) {
                    if label.starts_with("Ln") && label.contains(" Col") {
                        position_labels.push(center);
                    }
                    displayed_path |= label.ends_with(path) && bar.contains(center);
                }
            }
            _ => {}
        }
    }
    assert!(full_width_background, "状态栏应横跨整个窗口");
    assert!(displayed_path, "状态栏缺少当前文件 {path}");
    assert_eq!(position_labels.len(), 1, "每个窗口应只绘制一组文件状态");
    assert!(bar.contains(position_labels[0]));
}

#[test]
fn one_full_width_status_bar_follows_focus_and_is_outside_the_split_area() {
    let file = tempfile::Builder::new()
        .prefix("当前文档")
        .tempfile()
        .unwrap();
    let filename = file.path().file_name().unwrap().to_str().unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(file.path().into()));
    ready(&ctx, &mut reader);
    let left = egui::pos2(75.0, 50.0);
    choose_split(&ctx, &mut reader, left, "Right");
    let window = ctx.content_rect();
    let bar = window.with_min_y(window.bottom() - STATUS_BAR_HEIGHT);
    let assert_status = |reader: &mut Reader, path: &str| {
        assert_status_bar(scroll_frame(&ctx, reader, window.size(), vec![]), bar, path);
    };
    assert_status(&mut reader, file_actions::UNTITLED_NAME);
    click(
        &ctx,
        &mut reader,
        egui::pos2(left.x, bar.center().y),
        PointerButton::Primary,
    );
    assert_status(&mut reader, file_actions::UNTITLED_NAME);
    click(&ctx, &mut reader, left, PointerButton::Primary);
    assert_status(&mut reader, filename);
}

pub(super) fn window_close_is_intercepted(ctx: &egui::Context, reader: &mut Reader) -> bool {
    let mut input = egui::RawInput {
        screen_rect: Some(ctx.content_rect()),
        ..Default::default()
    };
    input
        .viewports
        .get_mut(&egui::ViewportId::ROOT)
        .unwrap()
        .events
        .push(egui::ViewportEvent::Close);
    let output = ctx.run(input, |ctx| reader.show(ctx));
    output.viewport_output[&egui::ViewportId::ROOT]
        .commands
        .contains(&egui::ViewportCommand::CancelClose)
}

#[test]
fn native_close_during_a_pending_open_preserves_the_document_decision() {
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, None);
    ready(&ctx, &mut reader);
    find_input(&ctx, &mut reader, vec![Event::Text("未保存草稿".into())]);
    let target = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(target.path(), "所选文档").unwrap();
    reader.open(&ctx, target.path().into());
    assert!(reader.files.has_dialog());
    assert!(window_close_is_intercepted(&ctx, &mut reader));
    assert_eq!(active_text(&reader), "未保存草稿");

    let discard = label_position(&ctx, &mut reader, "Discard Changes");
    click(&ctx, &mut reader, discard, PointerButton::Primary);
    ready(&ctx, &mut reader);
    assert_eq!(
        reader.documents.display().unwrap().path(),
        Some(target.path())
    );
    assert_eq!(active_text(&reader), "所选文档");
    assert!(!window_close_is_intercepted(&ctx, &mut reader));
}

#[test]
fn native_close_checks_each_draft_and_cancel_keeps_all_panes() {
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, None);
    ready(&ctx, &mut reader);
    find_input(&ctx, &mut reader, vec![Event::Text("左侧草稿".into())]);
    choose_split(&ctx, &mut reader, egui::pos2(80.0, 50.0), "Right");
    find_input(&ctx, &mut reader, vec![Event::Text("右侧草稿".into())]);

    assert!(window_close_is_intercepted(&ctx, &mut reader));
    assert_eq!(active_text(&reader), "右侧草稿");
    let discard = label_position(&ctx, &mut reader, "Discard Changes");
    click(&ctx, &mut reader, discard, PointerButton::Primary);
    assert_eq!(active_text(&reader), "左侧草稿");
    let cancel = label_position(&ctx, &mut reader, "Cancel");
    click(&ctx, &mut reader, cancel, PointerButton::Primary);
    assert_eq!(reader.panes.len(), 2);
    assert!(!reader.files.has_dialog());
    ready(&ctx, &mut reader);
    click(
        &ctx,
        &mut reader,
        egui::pos2(600.0, 50.0),
        PointerButton::Primary,
    );
    assert_eq!(active_text(&reader), "右侧草稿");

    assert!(window_close_is_intercepted(&ctx, &mut reader));
    let discard = label_position(&ctx, &mut reader, "Discard Changes");
    click(&ctx, &mut reader, discard, PointerButton::Primary);
    let discard = label_position(&ctx, &mut reader, "Discard Changes");
    let mut press = |pressed| {
        scroll_frame(
            &ctx,
            &mut reader,
            ctx.content_rect().size(),
            vec![
                Event::PointerMoved(discard),
                Event::PointerButton {
                    pos: discard,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                },
            ],
        )
    };
    press(true);
    let frame = press(false);
    assert!(
        frame.viewport_output[&egui::ViewportId::ROOT]
            .commands
            .contains(&egui::ViewportCommand::Close)
    );
}

fn nested_lines(reader: &Reader, body: Rect) -> (Rect, Rect) {
    let dividers = reader.layout.rects(body).dividers;
    assert_eq!(dividers.len(), 2);
    let outer = dividers
        .iter()
        .find(|d| d.line.height() > d.line.width())
        .unwrap()
        .line;
    let inner = dividers
        .iter()
        .find(|d| d.line.width() > d.line.height())
        .unwrap()
        .line;
    (outer, inner)
}

#[test]
fn nested_divider_drags_resize_only_their_axis_and_keep_the_selected_document() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let filename = file.path().file_name().unwrap().to_str().unwrap();
    let source = "保留这段选区";
    std::fs::write(file.path(), source).unwrap();
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(file.path().into()));
    ready(&ctx, &mut reader);
    let left = egui::pos2(80.0, 50.0);
    choose_split(&ctx, &mut reader, left, "Right");
    choose_split(&ctx, &mut reader, egui::pos2(650.0, 50.0), "Down");
    click(&ctx, &mut reader, left, PointerButton::Primary);
    find_input(
        &ctx,
        &mut reader,
        vec![key_event(Key::A, Modifiers::COMMAND)],
    );
    let active = reader.active;
    let selection = reader.editor.cursor.selection();
    assert_eq!(selection, 0..source.len() as u64);
    let source_focus = ctx
        .memory(|memory| memory.focused())
        .expect("选中文本的编辑器应持有焦点");

    let window = ctx.content_rect();
    let bar = window.with_min_y(window.bottom() - STATUS_BAR_HEIGHT);
    let body = window.with_max_y(bar.top());
    let lines = |reader: &Reader| nested_lines(reader, body);
    let hover_handle = |reader: &mut Reader, grab, cursor| {
        let hover = scroll_frame(&ctx, reader, window.size(), vec![Event::PointerMoved(grab)]);
        assert_eq!(hover.platform_output.cursor_icon, cursor);
    };
    let (outer, inner) = lines(&reader);
    // 竖线的中点恰好与嵌套横线相交，选上半段测试独立的左右调整。
    let grab = egui::pos2(outer.center().x, outer.top() + 60.0);
    let target = grab + egui::vec2(85.0, 0.0);
    hover_handle(&mut reader, grab, egui::CursorIcon::ResizeHorizontal);
    drag_primary(&ctx, &mut reader, grab, target);
    let (adjusted_outer, shifted_inner) = lines(&reader);
    assert!((adjusted_outer.center().x - target.x).abs() < 1.0);
    assert_eq!(adjusted_outer.y_range(), outer.y_range());
    assert_eq!(inner.y_range(), shifted_inner.y_range());
    assert!(shifted_inner.left() > inner.left());
    assert_eq!(shifted_inner.right(), inner.right());
    assert_eq!(reader.active, active);
    assert_eq!(reader.editor.cursor.selection(), selection);
    assert_eq!(ctx.memory(|memory| memory.focused()), Some(source_focus));

    // 在非活动文档一侧抓住热区，快速拖动的按下、移动和松开可能合并在同一帧。
    let grab = shifted_inner.center() + egui::vec2(0.0, 2.0);
    let target = grab - egui::vec2(0.0, 72.0);
    hover_handle(&mut reader, grab, egui::CursorIcon::ResizeVertical);
    let button = |pos, pressed| Event::PointerButton {
        pos,
        pressed,
        button: PointerButton::Primary,
        modifiers: Modifiers::NONE,
    };
    find_input(
        &ctx,
        &mut reader,
        vec![
            button(grab, true),
            Event::PointerMoved(target),
            button(target, false),
        ],
    );
    let (final_outer, final_inner) = lines(&reader);
    assert_eq!(final_outer, adjusted_outer);
    assert_eq!(final_inner.x_range(), shifted_inner.x_range());
    assert!((final_inner.center().y - (target.y - 2.0)).abs() < 1.0);
    assert_eq!(reader.active, active);
    assert_eq!(reader.editor.cursor.selection(), selection);
    assert_eq!(ctx.memory(|memory| memory.focused()), Some(source_focus));
    assert_status_bar(
        scroll_frame(&ctx, &mut reader, window.size(), vec![]),
        bar,
        filename,
    );

    // 拖完分隔线后直接键入应替换原选区。反过来，从正文开始的拖选越过分隔线时仍属于正文。
    let replacement = "编辑后继续拖选";
    find_input(&ctx, &mut reader, vec![Event::Text(replacement.into())]);
    assert_eq!(active_text(&reader), replacement);
    ready(&ctx, &mut reader);
    let frame = scroll_frame(&ctx, &mut reader, window.size(), vec![]);
    let text_left = frame
        .shapes
        .iter()
        .find_map(|item| match &item.shape {
            egui::Shape::Text(text)
                if text.galley.text() == "1" && item.clip_rect.left() == body.left() =>
            {
                Some(item.clip_rect.right())
            }
            _ => None,
        })
        .expect("应绘制活动窗格的行号栏");
    let start = egui::pos2(text_left + 1.0, body.top() + 8.0);
    let end = egui::pos2(final_outer.right() + 40.0, start.y);
    drag_primary(&ctx, &mut reader, start, end);
    assert_eq!(
        reader.editor.cursor.selection(),
        0..replacement.len() as u64
    );
    assert_eq!(reader.active, active);
    assert_eq!(lines(&reader), (final_outer, final_inner));
}

#[test]
fn double_click_resets_only_the_target_divider_and_keeps_the_active_document() {
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, None);
    ready(&ctx, &mut reader);
    choose_split(&ctx, &mut reader, egui::pos2(80.0, 50.0), "Right");
    choose_split(&ctx, &mut reader, egui::pos2(650.0, 50.0), "Down");
    let text = "当前窗格选中的文字";
    find_input(
        &ctx,
        &mut reader,
        vec![
            Event::Text(text.into()),
            key_event(Key::A, Modifiers::COMMAND),
        ],
    );
    let active = reader.active;
    let focus = ctx
        .memory(|memory| memory.focused())
        .expect("正文应持有焦点");
    let window = ctx.content_rect();
    let body = window.with_max_y(window.bottom() - STATUS_BAR_HEIGHT);
    let lines = |reader: &Reader| nested_lines(reader, body);
    let break_click_sequence = |reader: &mut Reader| {
        let delay = ctx.options(|options| options.input_options.max_double_click_delay);
        let time = ctx.input(|input| input.time) + delay * 3.0;
        frame(
            &ctx,
            reader,
            egui::RawInput {
                time: Some(time),
                ..Default::default()
            },
        );
    };
    let (original_outer, original_inner) = lines(&reader);
    let grab = egui::pos2(original_outer.center().x, 60.0);
    drag_primary(&ctx, &mut reader, grab, grab + egui::vec2(90.0, 0.0));
    let grab = lines(&reader).1.center();
    drag_primary(&ctx, &mut reader, grab, grab - egui::vec2(0.0, 85.0));
    let (outer, inner) = lines(&reader);
    assert!((outer.center().x - original_outer.center().x).abs() > 80.0);
    assert!((inner.center().y - original_inner.center().y).abs() > 80.0);

    // 交界处的两次点击可近到满足双击距离，但来自不同的分隔线。
    let edge = outer.right() + 2.0 * ctx.style().interaction.resize_grab_radius_side;
    let on_outer = egui::pos2(edge - 1.0, inner.top() - 1.0);
    let on_inner = egui::pos2(edge + 1.0, inner.top() + 1.0);
    break_click_sequence(&mut reader);
    assert_ne!(ctx.layer_id_at(on_outer), ctx.layer_id_at(on_inner));
    click(&ctx, &mut reader, on_outer, PointerButton::Primary);
    assert_eq!(lines(&reader), (outer, inner));
    click(&ctx, &mut reader, on_inner, PointerButton::Primary);
    assert_eq!(lines(&reader), (outer, inner));

    break_click_sequence(&mut reader);
    let on_outer = egui::pos2(outer.center().x, 60.0);
    for _ in 0..2 {
        click(&ctx, &mut reader, on_outer, PointerButton::Primary);
    }
    let (reset_outer, remaining_inner) = lines(&reader);
    assert_eq!(reset_outer, original_outer);
    assert_eq!(remaining_inner.y_range(), inner.y_range());
    assert_eq!(remaining_inner.x_range(), original_inner.x_range());

    break_click_sequence(&mut reader);
    // 繁忙帧可能一次收到完整双击，各次按下和松开仍要归属到同一条线。
    let pos = remaining_inner.center();
    let mut events = vec![Event::PointerMoved(pos)];
    events.extend(
        [true, false, true, false].map(|pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        }),
    );
    find_input(&ctx, &mut reader, events);
    assert_eq!(lines(&reader), (original_outer, original_inner));
    assert_eq!(reader.active, active);
    assert_eq!(ctx.memory(|memory| memory.focused()), Some(focus));
    assert_eq!(reader.editor.cursor.selection(), 0..text.len() as u64);
    assert_eq!(active_text(&reader), text);
}

#[test]
fn panes_keep_their_theme_colors_when_focus_changes() {
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, None);
    let write_marker = |reader: &mut Reader| {
        find_input(&ctx, reader, vec![Event::Text("pane".into())]);
        ready(&ctx, reader);
    };
    let check = |reader: &mut Reader| {
        let window = ctx.content_rect();
        let body = window.with_max_y(window.bottom() - STATUS_BAR_HEIGHT);
        let panes = reader.layout.rects(body).panes;
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            ctx.set_theme(theme);
            let frame = scroll_frame(&ctx, reader, window.size(), vec![Event::PointerGone]);
            let ink = grid::editor_text_color(&ctx.style().visuals);
            for &(_, pane) in &panes {
                let marker = frame
                    .shapes
                    .iter()
                    .find_map(|item| match &item.shape {
                        egui::Shape::Text(text)
                            if text.galley.text() == "pane" && pane.contains(text.pos) =>
                        {
                            Some(text)
                        }
                        _ => None,
                    })
                    .expect("窗格内应绘制文档文字");
                assert_eq!(
                    marker
                        .override_text_color
                        .unwrap_or(marker.galley.job.sections[0].format.color),
                    ink
                );
                assert!(
                    !frame.shapes.iter().any(|item| matches!(&item.shape,
                        egui::Shape::Rect(shape) if (1..255).contains(&shape.fill.a())
                            && shape.fill == egui::Color32::from_black_alpha(shape.fill.a())
                            && shape.rect.intersect(item.clip_rect).contains_rect(pane)
                    )),
                    "编辑窗格应直接显示主题配色"
                );
            }
        }
    };
    write_marker(&mut reader);
    check(&mut reader);
    let left = egui::pos2(80.0, 50.0);
    choose_split(&ctx, &mut reader, left, "Right");
    write_marker(&mut reader);
    choose_split(&ctx, &mut reader, egui::pos2(650.0, 50.0), "Down");
    write_marker(&mut reader);
    check(&mut reader);
    click(&ctx, &mut reader, left, PointerButton::Primary);
    assert_eq!(reader.active, split::PaneId::ROOT);
    check(&mut reader);
}

/// 操作真实子菜单，区分终端子菜单与顶级的新窗口操作。
fn choose_current_terminal(ctx: &egui::Context, workspace: &mut Workspace, point: Pos2) {
    click(ctx, workspace, point, PointerButton::Secondary);
    let open = label_position(ctx, workspace, "Open Terminal");
    assert!(label_position(ctx, workspace, "Open File").y < open.y);
    assert!(open.y < label_position(ctx, workspace, "New Window").y);
    find_input(ctx, workspace, vec![Event::PointerMoved(open)]);
    let current = label_position(ctx, workspace, "Current");
    let layer = ctx.layer_id_at(current).unwrap();
    let choices: Vec<_> = layer_text(ctx, workspace, layer)
        .into_iter()
        .map(|(label, _)| label)
        .collect();
    assert_eq!(
        choices,
        ["Current", "New Window", "Right", "Left", "Down", "Up"]
    );
    click(ctx, workspace, current, PointerButton::Primary);
}

#[test]
fn terminal_menu_keeps_a_dirty_document_until_confirmed_and_uses_its_directory() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("原文 档.txt");
    std::fs::write(&path, "原文").unwrap();
    let ctx = egui::Context::default();
    let mut workspace = Workspace::new(&ctx, Some(path.clone()));
    ready(&ctx, &mut workspace);
    let at = egui::pos2(80.0, 50.0);
    workspace
        .documents
        .display_mut()
        .unwrap()
        .replace(0..0, "编辑")
        .unwrap();
    choose_current_terminal(&ctx, &mut workspace, at);
    assert!(workspace.files.has_dialog());
    let cancel = label_position(&ctx, &mut workspace, "Cancel");
    click(&ctx, &mut workspace, cancel, PointerButton::Primary);
    assert_eq!(active_text(&workspace), "编辑原文");
    ready(&ctx, &mut workspace);
    choose_current_terminal(&ctx, &mut workspace, at);
    let discard = label_position(&ctx, &mut workspace, "Discard Changes");
    click(&ctx, &mut workspace, discard, PointerButton::Primary);
    frame(&ctx, &mut workspace, egui::RawInput::default());
    let labels = painted_text(&ctx, &mut workspace);
    let workspace::Pane::Terminal(terminal) = &workspace.panes[&workspace.active] else {
        panic!("确认替换后活动窗格应显示终端");
    };
    assert_eq!(terminal.directory(), directory.path());
    assert!(labels.iter().all(|(label, _)| label != "Editable"));
    assert_eq!(std::fs::read_to_string(path).unwrap(), "原文");
}

#[test]
fn terminal_and_document_share_splits_and_cancelling_native_close_preserves_the_shell() {
    let ctx = egui::Context::default();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("左侧文档.txt");
    std::fs::write(&path, "原文").unwrap();
    let mut workspace = Workspace::new(&ctx, Some(path));
    ready(&ctx, &mut workspace);
    let terminal_id = workspace.active;
    let left = egui::pos2(80.0, 50.0);
    let right = egui::pos2(600.0, 50.0);
    scroll_frame(&ctx, &mut workspace, egui::vec2(900.0, 600.0), vec![]);
    choose_split(&ctx, &mut workspace, left, "Right");
    find_input(&ctx, &mut workspace, vec![Event::Text("待保存".into())]);
    assert_eq!(active_text(&workspace), "待保存");
    click(&ctx, &mut workspace, left, PointerButton::Primary);
    choose_current_terminal(&ctx, &mut workspace, left);
    assert_eq!(workspace.active, terminal_id);
    let labels = painted_text(&ctx, &mut workspace);
    assert!(
        labels
            .iter()
            .any(|(label, _)| label == directory.path().to_str().unwrap())
    );
    // 启动中的 PowerShell 也受任务关闭保护。等到真实提示符空闲后，关闭请求才会询问另一侧的草稿。
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        frame(&ctx, &mut workspace, egui::RawInput::default());
        let workspace::Pane::Terminal(terminal) = &workspace.panes[&terminal_id] else {
            panic!("原窗格应已打开终端");
        };
        assert!(terminal.status().is_none(), "{:?}", terminal.status());
        if !terminal.has_running_task().unwrap() {
            break;
        }
        assert!(Instant::now() < deadline, "等候终端启动并进入空闲状态超时");
        thread::sleep(Duration::from_millis(10));
    }
    let mut close = egui::RawInput::default();
    close
        .viewports
        .get_mut(&egui::ViewportId::ROOT)
        .unwrap()
        .events
        .push(egui::ViewportEvent::Close);
    frame(&ctx, &mut workspace, close);
    let cancel = label_position(&ctx, &mut workspace, "Cancel");
    click(&ctx, &mut workspace, cancel, PointerButton::Primary);
    assert_eq!(active_text(&workspace), "待保存");
    assert!(matches!(
        &workspace.panes[&terminal_id],
        workspace::Pane::Terminal(_)
    ));
    ready(&ctx, &mut workspace);
    choose_close(&ctx, &mut workspace, left);
    assert_eq!(workspace.panes.len(), 1);
    click(&ctx, &mut workspace, right, PointerButton::Primary);
    assert_eq!(active_text(&workspace), "待保存");
}

#[test]
fn failed_terminal_start_leaves_the_current_document_available() {
    let ctx = egui::Context::default();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("文档.txt");
    std::fs::write(&path, "正文").unwrap();
    let mut workspace = Workspace::new(&ctx, Some(path.clone()));
    ready(&ctx, &mut workspace);
    workspace.start_terminal(&ctx, directory.path().join("已移除的目录"));
    assert_eq!(
        workspace.documents.display().unwrap().path(),
        Some(path.as_path())
    );
    assert_eq!(active_text(&workspace), "正文");
    assert!(
        workspace
            .notifications
            .message
            .as_deref()
            .unwrap()
            .contains("终端")
    );
}

#[test]
fn keyboard_shortcuts_split_like_the_active_pane_and_move_between_neighbors() {
    let ctx = egui::Context::default();
    let mut workspace = Workspace::new(&ctx, None);
    ready(&ctx, &mut workspace);
    let size = egui::vec2(900.0, 600.0);
    let split_right = if cfg!(target_os = "macos") {
        Modifiers::COMMAND
    } else {
        Modifiers::COMMAND | Modifiers::SHIFT
    };
    let split_down = if cfg!(target_os = "macos") {
        Key::D
    } else {
        Key::E
    };
    let right = key_event(Key::D, split_right);
    scroll_frame(&ctx, &mut workspace, size, vec![right.clone()]);
    assert_eq!(workspace.panes.len(), 2);
    assert_eq!(active_text(&workspace), "");
    let mut held = right;
    if let Event::Key { repeat, .. } = &mut held {
        *repeat = true;
    }
    let mut release = held.clone();
    if let Event::Key {
        pressed, repeat, ..
    } = &mut release
    {
        *pressed = false;
        *repeat = false;
    }
    scroll_frame(&ctx, &mut workspace, size, vec![held, release]);
    assert_eq!(workspace.panes.len(), 2);

    let directory = tempfile::tempdir().unwrap();
    workspace.start_terminal(&ctx, directory.path().into());
    let upper = workspace.active;
    scroll_frame(
        &ctx,
        &mut workspace,
        size,
        vec![key_event(split_down, Modifiers::COMMAND | Modifiers::SHIFT)],
    );
    let lower = workspace.active;
    assert_ne!(upper, lower);
    assert!(
        matches!(&workspace.panes[&lower], workspace::Pane::Terminal(t) if t.directory() == directory.path())
    );
    let switch = |workspace: &mut Workspace, key| {
        scroll_frame(
            &ctx,
            workspace,
            size,
            vec![key_event(key, Modifiers::COMMAND | Modifiers::ALT)],
        );
        workspace.active
    };
    assert_eq!(switch(&mut workspace, Key::ArrowUp), upper);
    assert_eq!(switch(&mut workspace, Key::ArrowUp), upper);
    assert_eq!(switch(&mut workspace, Key::ArrowDown), lower);
    assert_eq!(switch(&mut workspace, Key::ArrowLeft), split::PaneId::ROOT);
    assert_eq!(active_text(&workspace), "");
}

#[cfg(unix)]
#[test]
fn terminal_row_backgrounds_and_rules_reach_the_split_divider() {
    let ctx = egui::Context::default();
    ctx.set_pixels_per_point(2.0);
    let mut workspace = Workspace::new(&ctx, None);
    ready(&ctx, &mut workspace);
    choose_split(&ctx, &mut workspace, egui::pos2(80.0, 50.0), "Left");
    let upper_left = workspace
        .layout
        .split(workspace.active, split::Direction::Up)
        .unwrap();
    let directory = tempfile::tempdir().unwrap();
    // 首帧确定行列数后滚出一行历史。末两行都放竖线，便于上滚后检查新的可见末行。
    let script = r"read -r step
printf '\033[2J\033[999;1H\n\033[48;2;71;32;53m'
printf '\033[1;999H─\033[2;999H\033[1D界\033[3;1HX'
printf '\033[999;1H\033[1A│\033[999;1H│\033[999;999H\033[1D界\033[0m\033[4;1H!'
read -r done";
    let pane = terminal::TerminalPane::start_shell(
        &ctx,
        directory.path(),
        Some("/bin/sh".into()),
        vec!["-c".into(), script.into()],
    )
    .unwrap();
    workspace
        .panes
        .insert(upper_left, workspace::Pane::Terminal(Box::new(pane)));
    workspace.active = upper_left;
    let size = egui::vec2(1512.0, 320.0);
    scroll_frame(&ctx, &mut workspace, size, vec![]);
    scroll_frame(
        &ctx,
        &mut workspace,
        size,
        vec![key_event(Key::Enter, Modifiers::NONE)],
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    let output =
        loop {
            let output = scroll_frame(&ctx, &mut workspace, size, vec![]);
            if output.shapes.iter().any(
                |item| matches!(&item.shape, egui::Shape::Text(text) if text.galley.text() == "!"),
            ) {
                break output;
            }
            assert!(Instant::now() < deadline, "等待终端输出超时");
            thread::sleep(Duration::from_millis(5));
        };
    // 直接取左栏横向分隔线的绘制位置，避免把状态栏高度计入分屏区域。
    let right = nested_lines(&workspace, ctx.content_rect()).0.left();
    let bottom = output
        .shapes
        .iter()
        .find_map(|item| match &item.shape {
            egui::Shape::Rect(line)
                if line.rect.height() == 1.0 && line.rect.x_range() == (0.0..=right) =>
            {
                Some(line.rect.top())
            }
            _ => None,
        })
        .expect("应绘制左栏的横向分隔线");
    let backgrounds = |output: &egui::FullOutput| {
        output
            .shapes
            .iter()
            .filter_map(|item| match &item.shape {
                egui::Shape::Rect(rect) if rect.fill == egui::Color32::from_rgb(71, 32, 53) => {
                    Some(rect.rect.intersect(item.clip_rect))
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let cells = backgrounds(&output);
    assert_eq!(cells.len(), 6);
    assert_eq!(cells[0].right(), right);
    assert_eq!(cells[1].right(), right);
    assert!(cells[2].right() < right, "行首字符的背景不应铺满整行");
    assert!(cells[3].bottom() < bottom, "倒数第二行不能覆盖末行");
    assert_eq!(cells[4].bottom(), bottom);
    assert_eq!(cells[5].right_bottom(), egui::pos2(right, bottom));
    assert!(
        output.shapes.iter().any(|item| matches!(&item.shape,
            egui::Shape::Text(text) if text.galley.text() == "─"
                && text.visual_bounding_rect().intersect(item.clip_rect).right() == right
        )),
        "行末横线应贴住分隔线"
    );
    assert!(
        output.shapes.iter().any(|item| matches!(&item.shape,
            egui::Shape::Text(text) if text.galley.text() == "│"
                && text.visual_bounding_rect().intersect(item.clip_rect).bottom() == bottom
        )),
        "末行竖线应贴住分隔线"
    );
    let scrolled = scroll_frame(
        &ctx,
        &mut workspace,
        size,
        vec![
            Event::PointerMoved(egui::pos2(80.0, 50.0)),
            Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: egui::vec2(0.0, 1.0),
                modifiers: Modifiers::NONE,
            },
        ],
    );
    let cells = backgrounds(&scrolled);
    assert_eq!(cells.len(), 4);
    assert_eq!(cells[3].bottom(), bottom, "上滚后可见末行应贴住分隔线");
}

#[cfg(unix)]
#[test]
fn splitting_an_exited_terminal_with_a_removed_directory_preserves_its_pane() {
    let ctx = egui::Context::default();
    let directory = tempfile::tempdir().unwrap();
    let pane = terminal::TerminalPane::start_shell(
        &ctx,
        directory.path(),
        Some("/bin/sh".into()),
        vec!["-c".into(), "exit 0".into()],
    )
    .unwrap();
    let mut workspace = Workspace::new(&ctx, None);
    let id = workspace.active;
    workspace
        .panes
        .insert(id, workspace::Pane::Terminal(Box::new(pane)));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !matches!(&workspace.panes[&id], workspace::Pane::Terminal(pane) if pane.status().is_some())
    {
        frame(&ctx, &mut workspace, egui::RawInput::default());
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
    directory.close().unwrap();
    choose_split(&ctx, &mut workspace, egui::pos2(80.0, 50.0), "Down");
    assert_eq!(workspace.panes.len(), 1);
    assert_eq!(workspace.active, id);
    assert!(
        painted_text(&ctx, &mut workspace)
            .iter()
            .any(|(label, _)| label.contains("无法拆分终端"))
    );
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn a_new_terminal_uses_the_live_shell_directory_before_the_next_ui_frame() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let child = root.join("刚切换的目录");
    std::fs::create_dir(&child).unwrap();
    let pane = terminal::TerminalPane::start_shell(
        &egui::Context::default(),
        &root,
        Some("/bin/sh".into()),
        vec![
            "-c".into(),
            "cd '刚切换的目录' && : > ready && read -r done".into(),
        ],
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !child.join("ready").exists() {
        assert!(Instant::now() < deadline, "测试 Shell 尚未切换目录");
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(pane.directory(), root);
    assert_eq!(pane.launch_directory().unwrap(), child);
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn status_bar_tracks_cd_in_each_terminal_split() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let child = root.join("工作 目录");
    std::fs::create_dir(&child).unwrap();
    let ctx = egui::Context::default();
    let mut workspace = Workspace::new_terminal_window(&ctx, root.clone(), Default::default());
    let size = egui::vec2(1600.0, 500.0);
    let left = Pos2::new(70.0, 50.0);
    let await_path = |workspace: &mut Workspace, expected: &std::path::Path| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(6);
        loop {
            let frame = scroll_frame(&ctx, workspace, size, vec![]);
            if frame.shapes.iter().any(|item| {
                matches!(&item.shape, egui::Shape::Text(text)
                    if text.pos.y >= size.y - STATUS_BAR_HEIGHT
                    && text.galley.text() == expected.to_str().unwrap())
            }) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "状态栏未显示 {}",
                expected.display()
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };
    await_path(&mut workspace, &root);
    scroll_frame(
        &ctx,
        &mut workspace,
        size,
        vec![
            Event::Text("cd '工作 目录'".into()),
            key_event(Key::Enter, Modifiers::NONE),
        ],
    );
    await_path(&mut workspace, &child);
    choose_split(&ctx, &mut workspace, left, "Right");
    await_path(&mut workspace, &child);
    scroll_frame(
        &ctx,
        &mut workspace,
        size,
        vec![
            Event::Text("cd ..".into()),
            key_event(Key::Enter, Modifiers::NONE),
        ],
    );
    await_path(&mut workspace, &root);
    let parent = workspace.active;
    let split_down = if cfg!(target_os = "macos") {
        Key::D
    } else {
        Key::E
    };
    scroll_frame(
        &ctx,
        &mut workspace,
        size,
        vec![key_event(split_down, Modifiers::COMMAND | Modifiers::SHIFT)],
    );
    assert_ne!(workspace.active, parent);
    assert_eq!(workspace.panes.len(), 3);
    await_path(&mut workspace, &root);
    click(&ctx, &mut workspace, left, PointerButton::Primary);
    await_path(&mut workspace, &child);
    choose_current_terminal(&ctx, &mut workspace, left);
    await_path(&mut workspace, &child);
}
