//! 文档和终端使用相同的窗口、分割和主题入口。
use crate::ui::{file_actions::OpenTarget, split::Direction};
use eframe::egui;

/// 限制长菜单的高度，使最小窗口也能滚动到最后一项。
pub(in crate::ui) fn scroll_menu(ui: &mut egui::Ui, items: impl FnOnce(&mut egui::Ui)) {
    let height =
        ui.ctx().content_rect().height() - egui::Frame::popup(ui.style()).total_margin().sum().y;
    egui::ScrollArea::vertical()
        .max_height(height.max(0.0))
        .show(ui, items);
}

pub(in crate::ui) enum PaneCommand {
    OpenFile(OpenTarget),
    OpenTerminal,
    NewTerminalWindow,
    NewWindow,
    Split(Direction),
    Close,
}

/// 文档和终端共享窗口菜单。当前文档在批准离开后才向工作区交付打开终端的指令。
pub(in crate::ui) fn window_menu(ui: &mut egui::Ui, can_close_split: bool) -> Option<PaneCommand> {
    let mut command = None;
    for (label, current, new_window) in [
        (
            "Open File",
            PaneCommand::OpenFile(OpenTarget::CurrentWindow),
            PaneCommand::OpenFile(OpenTarget::NewWindow),
        ),
        (
            "Open Terminal",
            PaneCommand::OpenTerminal,
            PaneCommand::NewTerminalWindow,
        ),
    ] {
        ui.menu_button(label, |ui| {
            for (label, action) in [("Current", current), ("New Window", new_window)] {
                if ui.button(label).clicked() {
                    command = Some(action);
                    egui::Popup::close_all(ui.ctx());
                    ui.close();
                }
            }
        });
    }
    if ui.button("New Window").clicked() {
        command = Some(PaneCommand::NewWindow);
        ui.close();
    }
    ui.menu_button("Split", |ui| {
        use Direction::{Down, Left, Right, Up};
        for (label, direction) in [("Right", Right), ("Left", Left), ("Down", Down), ("Up", Up)] {
            let mut button = egui::Button::new(label);
            if let Some(keys) = super::keyboard::split_keys(direction) {
                button = button.shortcut_text(ui.ctx().format_shortcut(&keys));
            }
            if ui.add(button).clicked() {
                command = Some(PaneCommand::Split(direction));
                egui::Popup::close_all(ui.ctx());
                ui.close();
            }
        }
    });
    if ui
        .add_enabled(can_close_split, egui::Button::new("Close Split"))
        .clicked()
    {
        command = Some(PaneCommand::Close);
        ui.close();
    }
    command
}
