//! 确认只授权当前的离开操作；整窗退出期间，已获准的会话也要等全部确认后才销毁。
use super::{Pane, TerminalPane, Workspace};
use crate::ui::dialog;
use eframe::egui;
use std::path::PathBuf;

pub(super) enum TerminalAction {
    CloseSplit,
    OpenFile(PathBuf),
    OpenTerminal(PathBuf),
    Quit,
}

pub(super) struct TerminalConfirmation {
    pub(super) action: TerminalAction,
    pub(super) message: String,
}

impl TerminalConfirmation {
    /// 内核暂时无法查询会话状态时也先保留终端，显示原始错误供用户判断。
    pub(super) fn warning(terminal: &TerminalPane) -> Option<String> {
        match terminal.has_running_task() {
            Ok(false) => None,
            Ok(true) => Some("此终端有任务正在运行。关闭终端将中断任务。".into()),
            Err(error) => Some(format!(
                "无法确认终端任务状态：{error}。关闭终端可能中断任务。"
            )),
        }
    }
}

impl Workspace {
    pub(super) fn has_modal(&self) -> bool {
        self.has_window_modal() || self.panes[&self.active].has_dialog()
    }

    /// 整窗操作会阻止所有窗格输入；活动文档的离开确认由该窗格管理。
    pub(super) fn has_window_modal(&self) -> bool {
        self.remaining_on_quit.is_some()
            || self
                .folder
                .as_ref()
                .is_some_and(|tree| tree.has_action_dialog())
            || self.terminal_confirmation.is_some()
            || self.pending_file.is_some()
            || self.terminal_notice.is_some()
    }

    /// 暂存已选路径或操作；取消时原终端仍可继续输入，文件选择框也无需再次弹出。
    pub(super) fn request_terminal_action(&mut self, ctx: &egui::Context, action: TerminalAction) {
        if let Pane::Terminal(terminal) = self.active_pane()
            && let Some(message) = TerminalConfirmation::warning(terminal)
        {
            self.terminal_confirmation = Some(TerminalConfirmation { action, message });
            ctx.request_repaint();
        } else {
            self.apply_terminal_action(ctx, action);
        }
    }

    fn apply_terminal_action(&mut self, ctx: &egui::Context, action: TerminalAction) {
        match action {
            TerminalAction::CloseSplit => self.close_split(ctx),
            TerminalAction::OpenTerminal(directory) => self.replace_with_terminal(ctx, directory),
            TerminalAction::OpenFile(path) => self.begin_open_file(ctx, path, None),
            TerminalAction::Quit => self.confirm_next_pane(ctx),
        }
    }

    pub(super) fn confirm_terminal_action(&mut self, ctx: &egui::Context) {
        let Some(confirmation) = &self.terminal_confirmation else {
            return;
        };
        let Pane::Terminal(terminal) = &self.panes[&self.active] else {
            unreachable!("终端关闭确认必须拥有活动终端")
        };
        let modal = egui::Modal::new(egui::Id::new("确认关闭终端"))
            .frame(dialog::surface(&ctx.style().visuals).inner_margin(16))
            .show(ctx, |ui| {
                ui.set_width((ctx.content_rect().width() - 48.0).clamp(1.0, 308.0));
                ui.heading("关闭终端？");
                ui.label(&confirmation.message);
                let directory = terminal.directory().display().to_string();
                ui.add(egui::Label::new(&directory).truncate())
                    .on_hover_text(directory);
                ui.add_space(12.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let close = dialog::action(ui, "关闭终端", true).clicked();
                    let cancel = dialog::action(ui, "取消", false).clicked();
                    (close, cancel)
                })
                .inner
            });
        if modal.inner.1 || modal.should_close() {
            self.terminal_confirmation = None;
            self.remaining_on_quit = None;
            ctx.request_repaint();
        } else if modal.inner.0 {
            let confirmation = self.terminal_confirmation.take().expect("确认操作仍在等待");
            self.apply_terminal_action(ctx, confirmation.action);
        }
    }
}
