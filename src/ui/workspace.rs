//! 同一原生窗口中的文档各自保留编辑状态，布局与全窗口操作由工作区协调。
mod divider;

use std::{
    collections::{BTreeMap, VecDeque},
    path::PathBuf,
};

use eframe::egui::{self, Pos2, UiBuilder};
use vast::Session;

use super::{
    Reader, STATUS_BAR_HEIGHT,
    split::{Direction, PaneId, SplitLayout},
};
use crate::window::StartupWindow;

pub(super) enum PaneCommand {
    Split(Direction),
    Close,
}

pub(crate) struct Workspace {
    startup: StartupWindow,
    pub(super) panes: BTreeMap<PaneId, Reader>,
    pub(super) layout: SplitLayout,
    pub(super) active: PaneId,
    // 原生退出依次询问有在途任务或修改的窗格；取消时所有文档仍在。
    remaining_on_quit: Option<VecDeque<PaneId>>,
    divider_drag: Option<divider::DividerDrag>,
    last_divider_click: Option<divider::DividerClick>,
    quit_confirmed: bool,
}

impl Workspace {
    /// 在一个原生窗口中创建首个文档，并为整个窗口安装字体和主题。
    pub(crate) fn new_window(
        ctx: &egui::Context,
        initial_file: Option<PathBuf>,
        startup: StartupWindow,
    ) -> Self {
        Reader::apply_theme(ctx, egui::ThemePreference::Dark);
        Self {
            startup,
            ..Self::new(ctx, initial_file)
        }
    }

    pub(super) fn new(ctx: &egui::Context, initial_file: Option<PathBuf>) -> Self {
        Self::with_reader(Reader::new(ctx, initial_file))
    }

    fn with_reader(reader: Reader) -> Self {
        Self {
            startup: StartupWindow::default(),
            panes: BTreeMap::from([(PaneId::ROOT, reader)]),
            layout: SplitLayout::default(),
            active: PaneId::ROOT,
            remaining_on_quit: None,
            divider_drag: None,
            last_divider_click: None,
            quit_confirmed: false,
        }
    }

    fn active_reader(&mut self) -> &mut Reader {
        self.panes.get_mut(&self.active).expect("活动窗格必须存在")
    }

    /// 切换输入目标时保留文档光标与选区，撤销旧窗格尚未完成的输入和剪贴板操作。
    fn activate(&mut self, ctx: &egui::Context, id: PaneId) {
        if self.active == id {
            return;
        }
        let previous = self.active_reader();
        previous.close_find(ctx);
        previous.close_jump(ctx);
        previous.editor.suspend_input();
        previous.editor.cancel_clipboard_read();
        egui::Popup::close_all(ctx);
        self.active = id;
        let active = self.active_reader();
        active.files.invalidate_title();
        active.focus_editor_on_load = true;
        ctx.request_repaint();
    }

    fn split(&mut self, ctx: &egui::Context, direction: Direction) {
        let mut reader = Reader::default();
        reader.start_untitled(ctx);
        if reader.session.is_none() {
            self.active_reader().notice = reader.notice;
            return;
        }
        let id = self
            .layout
            .split(self.active, direction)
            .expect("活动窗格必须可拆分");
        self.panes.insert(id, reader);
        self.activate(ctx, id);
    }

    /// 最后一次键盘输入先提交给文档，再判断是否需要拦截原生关闭事件。
    fn handle_native_close(&mut self, ctx: &egui::Context) {
        if self.quit_confirmed || !ctx.input(|i| i.viewport().close_requested()) {
            return;
        }
        if self.remaining_on_quit.is_some() || self.panes[&self.active].files.has_dialog() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            return;
        }
        // 先询问活动文档，再按创建顺序处理其余文档。
        let pending: VecDeque<_> = std::iter::once(self.active)
            .chain(self.panes.keys().copied().filter(|&id| id != self.active))
            .filter(|id| self.panes[id].needs_close_confirmation())
            .collect();
        if !pending.is_empty() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.remaining_on_quit = Some(pending);
            self.confirm_next_pane(ctx);
        }
    }

    fn finish_close(&mut self, ctx: &egui::Context) {
        match self.active_reader().files.take_close_decision() {
            Some(false) => {
                self.remaining_on_quit = None;
                ctx.request_repaint();
            }
            Some(true) if self.remaining_on_quit.is_some() => self.confirm_next_pane(ctx),
            Some(true) => {
                let closed = self.active;
                if let Some(sibling) = self.layout.close(closed) {
                    self.activate(ctx, sibling);
                    self.panes.remove(&closed);
                }
            }
            None => {}
        }
    }

    fn confirm_next_pane(&mut self, ctx: &egui::Context) {
        if let Some(next) = self
            .remaining_on_quit
            .as_mut()
            .and_then(VecDeque::pop_front)
        {
            self.activate(ctx, next);
            self.active_reader().request_close(ctx);
            ctx.request_repaint();
        } else {
            self.remaining_on_quit = None;
            self.quit_confirmed = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    /// 弹出菜单可能横跨几个窗格，只有编辑区本层的按压或文件拖放才切换文档。
    fn activation_point(&self, ui: &egui::Ui) -> Option<Pos2> {
        if self.remaining_on_quit.is_some() || self.panes[&self.active].files.has_dialog() {
            return None;
        }
        let point = ui.input(|i| {
            if !i.raw.dropped_files.is_empty() {
                i.pointer.hover_pos()
            } else {
                i.events.iter().rev().find_map(|event| match event {
                    egui::Event::PointerButton {
                        pos, pressed: true, ..
                    } => Some(*pos),
                    _ => None,
                })
            }
        })?;
        (ui.ctx().layer_id_at(point) == Some(ui.layer_id())).then_some(point)
    }

    pub(super) fn show(&mut self, ctx: &egui::Context) {
        for reader in self.panes.values_mut() {
            reader.poll_document(ctx);
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::central_panel(&ctx.style()).inner_margin(0))
            .show(ctx, |ui| {
                let bounds = ui.available_rect_before_wrap();
                let is_split = self.layout.is_split();
                let has_status = is_split
                    || self.panes[&self.active]
                        .session
                        .as_ref()
                        .and_then(Session::length)
                        .is_some();
                let bottom = if has_status {
                    (bounds.bottom() - STATUS_BAR_HEIGHT).max(bounds.top())
                } else {
                    bounds.bottom()
                };
                let (rects, divider_input) = self.resize_panes(ctx, bounds.with_max_y(bottom));
                let keep_focus = if divider_input && self.panes[&self.active].editor.active {
                    ctx.memory(|memory| memory.focused())
                } else {
                    None
                };
                if let Some(id) = self.activation_point(ui).and_then(|p| rects.pane_at(p)) {
                    self.activate(ctx, id);
                }
                for (id, rect) in rects.panes {
                    let reader = self.panes.get_mut(&id).expect("布局窗格必须有对应文档");
                    reader.is_active = id == self.active;
                    reader.can_close_split = is_split;
                    let mut pane = ui.new_child(UiBuilder::new().id_salt(id).max_rect(rect));
                    pane.shrink_clip_rect(rect);
                    if self.remaining_on_quit.is_some() {
                        pane.disable();
                    }
                    reader.show_pane(ctx, &mut pane, id);
                }
                for divider in rects.dividers {
                    divider.show_handle(ui, self.divider_drag);
                }
                if has_status {
                    let reader = self.active_reader();
                    let bar = bounds.with_min_y(bottom);
                    if reader.jump_open || reader.files.has_dialog() {
                        ui.disable();
                    }
                    reader.show_status_bar(ui, bar);
                }
                // egui 默认在点击正文以外的位置时失焦；调整布局后仍在原文档继续输入。
                if let Some(id) = keep_focus {
                    ctx.memory_mut(|memory| memory.request_focus(id));
                }
            });
        match self.active_reader().pane_command.take() {
            Some(PaneCommand::Split(direction)) => self.split(ctx, direction),
            Some(PaneCommand::Close) => self.active_reader().request_close(ctx),
            None => {}
        }
        self.handle_native_close(ctx);
        self.active_reader().confirm_departure(ctx);
        self.finish_close(ctx);
        // 正文与状态栏均已绘制，再切换到本帧就绪的预览。
        for reader in self.panes.values_mut() {
            reader.poll_json(ctx);
        }
        self.active_reader().update_title(ctx);
    }
}

impl eframe::App for Workspace {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.startup.initialize(ctx);
        self.show(ctx);
    }
}

// 单文档回归测试也从完整工作区入口绘制，直接检查活动窗格中的编辑状态。
#[cfg(test)]
impl std::ops::Deref for Workspace {
    type Target = Reader;

    fn deref(&self) -> &Reader {
        &self.panes[&self.active]
    }
}

#[cfg(test)]
impl std::ops::DerefMut for Workspace {
    fn deref_mut(&mut self) -> &mut Reader {
        self.active_reader()
    }
}

#[cfg(test)]
impl Default for Workspace {
    fn default() -> Self {
        Self::with_reader(Reader::default())
    }
}
