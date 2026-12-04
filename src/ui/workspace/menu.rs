//! 文档和终端使用相同的窗口、分割和主题入口。
use crate::ui::{file_actions::OpenTarget, split::Direction, submenu};
use eframe::egui;
use std::path::PathBuf;

const SPLIT_DIRECTIONS: [(&str, Direction); 4] = [
    ("Right", Direction::Right),
    ("Left", Direction::Left),
    ("Down", Direction::Down),
    ("Up", Direction::Up),
];

/// 限制长菜单的高度，使最小窗口也能滚动到最后一项。
pub(in crate::ui) fn scroll_menu(ui: &mut egui::Ui, items: impl FnOnce(&mut egui::Ui)) {
    let height =
        ui.ctx().content_rect().height() - egui::Frame::popup(ui.style()).total_margin().sum().y;
    egui::ScrollArea::vertical()
        .max_height(height.max(0.0))
        .show(ui, |ui| submenu::menu_level(ui, items));
}

pub(in crate::ui) enum PaneCommand {
    OpenFile(OpenTarget),
    #[cfg(not(target_os = "macos"))]
    OpenFolder(OpenTarget),
    OpenPath(PathBuf),
    OpenTerminal(OpenTarget),
    NewWindow,
    Split(Direction),
    Close,
}

/// 文件和终端共用打开位置和排列顺序，分屏菜单使用同一组方向。
fn open_targets() -> impl Iterator<Item = (&'static str, OpenTarget)> {
    [
        ("Current", OpenTarget::CurrentWindow),
        ("New Window", OpenTarget::NewWindow),
    ]
    .into_iter()
    .chain(SPLIT_DIRECTIONS.map(|(label, direction)| (label, OpenTarget::Split(direction))))
}

/// 文档和终端共享窗口菜单。当前文档在批准离开后才向工作区交付打开终端的指令。
pub(in crate::ui) fn window_menu(ui: &mut egui::Ui, can_close_split: bool) -> Option<PaneCommand> {
    let mut command = None;
    let mut open_action = |ui: &mut egui::Ui, label: &str, action| {
        if ui.button(label).clicked() {
            command = Some(action);
            egui::Popup::close_all(ui.ctx());
            ui.close();
        }
    };
    submenu::button(ui, "Open File", |ui| {
        for (label, target) in open_targets() {
            open_action(ui, label, PaneCommand::OpenFile(target));
        }
        #[cfg(not(target_os = "macos"))]
        {
            open_action(
                ui,
                "文件夹（当前窗口）",
                PaneCommand::OpenFolder(OpenTarget::CurrentWindow),
            );
            open_action(
                ui,
                "文件夹（新窗口）",
                PaneCommand::OpenFolder(OpenTarget::NewWindow),
            );
        }
    });
    submenu::button(ui, "Open Terminal", |ui| {
        for (label, target) in open_targets() {
            open_action(ui, label, PaneCommand::OpenTerminal(target));
        }
    });
    if ui.button("New Window").clicked() {
        command = Some(PaneCommand::NewWindow);
        ui.close();
    }
    submenu::button(ui, "Split", |ui| {
        for (label, direction) in SPLIT_DIRECTIONS {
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

#[cfg(test)]
mod tests;
