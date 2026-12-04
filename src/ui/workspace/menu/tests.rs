use super::*;
use egui::{Event, FullOutput, Modifiers, PointerButton, Pos2, Rect, pos2, vec2};

fn button(pos: Pos2, button: PointerButton, pressed: bool) -> Event {
    Event::PointerButton {
        pos,
        button,
        pressed,
        modifiers: Modifiers::NONE,
    }
}

fn label(output: &FullOutput, name: &str) -> Pos2 {
    output
        .shapes
        .iter()
        .find_map(|item| {
            let egui::Shape::Text(text) = &item.shape else {
                return None;
            };
            let bounds = text.visual_bounding_rect().intersect(item.clip_rect);
            (text.galley.text() == name && bounds.is_positive()).then(|| bounds.center())
        })
        .unwrap_or_else(|| panic!("菜单未绘制 {name}"))
}

/// 从旧菜单的实际绘制位置推算新菜单的点击位置，避免先等待新菜单出现而掩盖误点。
fn switch_and_click_right(from: &str, to: &str, same_frame: bool) {
    let ctx = egui::Context::default();
    let mut time = 0.0;
    let mut frame = |events| {
        time += 1.0 / 60.0;
        let input = egui::RawInput {
            time: Some(time),
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 600.0))),
            events,
            ..Default::default()
        };
        let mut action = None;
        let output = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.interact(ui.max_rect(), ui.id().with("窗格"), egui::Sense::click())
                    .context_menu(|ui| {
                        scroll_menu(ui, |ui| {
                            if let Some(command) = window_menu(ui, true) {
                                action = Some(match command {
                                    PaneCommand::OpenFile(OpenTarget::Split(direction)) => {
                                        ("Open File", direction)
                                    }
                                    PaneCommand::OpenTerminal(OpenTarget::Split(direction)) => {
                                        ("Open Terminal", direction)
                                    }
                                    _ => panic!("误选了其他菜单命令"),
                                });
                            }
                        });
                    });
            });
        });
        (output, action)
    };

    frame(vec![]);
    let origin = pos2(120.0, 60.0);
    frame(vec![
        Event::PointerMoved(origin),
        button(origin, PointerButton::Secondary, true),
    ]);
    frame(vec![button(origin, PointerButton::Secondary, false)]);
    let (top, _) = frame(vec![]);
    let old_row = label(&top, from);
    let new_row = label(&top, to);
    let parent = ctx.layer_id_at(old_row).unwrap();
    let bounds = ctx.memory(|memory| memory.area_rect(parent.id)).unwrap();
    let near_arrow = pos2(bounds.right() - 10.0, new_row.y);
    frame(vec![Event::PointerMoved(old_row)]);
    for _ in 0..8 {
        frame(vec![]);
    }
    let (old, _) = frame(vec![]);
    let target = label(&old, "Right") + vec2(0.0, new_row.y - old_row.y);

    // 跨入相邻父项后直接按下，在同一屏幕坐标检查最终分发的命令。
    let mut events = vec![Event::PointerMoved(near_arrow)];
    if !same_frame {
        frame(std::mem::take(&mut events));
    }
    events.push(Event::PointerMoved(target));
    events.push(button(target, PointerButton::Primary, true));
    let (_, on_press) = frame(events);
    assert!(on_press.is_none(), "按下时不能提前执行命令");
    let (_, action) = frame(vec![button(target, PointerButton::Primary, false)]);
    // 同批输入时新菜单尚未显示，忽略这次点击也比执行旧菜单的命令安全。
    if same_frame && action.is_none() {
        return;
    }
    assert_eq!(action, Some((to, Direction::Right)));
    assert!(!egui::Popup::is_any_open(&ctx));
}

#[test]
fn rapid_downward_switch_clicks_terminal_right() {
    switch_and_click_right("Open File", "Open Terminal", false);
}

#[test]
fn rapid_upward_switch_clicks_file_right() {
    switch_and_click_right("Open Terminal", "Open File", false);
}

#[test]
fn coalesced_pointer_moves_and_press_never_activate_the_previous_submenu() {
    switch_and_click_right("Open File", "Open Terminal", true);
}
