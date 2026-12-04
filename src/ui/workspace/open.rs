//! 文件夹属于整个窗口；打开其中的文件仍由活动窗格处理未保存文档和终端任务。
use super::divider;
use super::{Direction, FolderTree, Pane, Reader, TerminalAction, Workspace};
use crate::ui::{
    divider_click::DividerClicks,
    file_actions::OpenTarget,
    split::{Axis, divider_width},
};
use eframe::egui;
use std::{
    io,
    path::{Path, PathBuf},
};

const DEFAULT_FOLDER_WIDTH: f32 = 220.0;
const MIN_FOLDER_WIDTH: f32 = 100.0;

pub(super) struct PendingFile {
    reader: Box<Reader>,
    split: Option<Direction>,
}

impl PendingFile {
    /// 上一帧仍可见的取消按钮必须先接收本帧输入，即使首屏或错误刚刚到达。
    fn cancel_requested(ctx: &egui::Context, waiting: bool) -> bool {
        let modal = egui::Modal::new(egui::Id::new("工作区打开文件"));
        if !waiting && !ctx.memory(|m| m.areas().visible_last_frame(&modal.area.layer())) {
            return false;
        }
        let response = modal.show(ctx, |ui| {
            ui.label("正在打开文件…");
            crate::ui::dialog::action(ui, "取消", false).clicked()
        });
        response.inner || response.should_close()
    }
}

#[derive(Default)]
pub(super) struct FolderDivider {
    custom_width: Option<f32>,
    grab_offset: Option<f32>,
    clicks: DividerClicks,
}

impl FolderDivider {
    /// 从右侧抓住边线时保留抓取偏移，窗口变窄只限制本次布局，双击才清除自定义宽度。
    fn width(&mut self, ui: &egui::Ui, enabled: bool) -> f32 {
        let bounds = ui.available_rect_before_wrap();
        let maximum = bounds.width() * 0.5;
        let minimum = MIN_FOLDER_WIDTH.min(maximum);
        let id = ui.id().with("目录树分隔线");
        if !enabled || ui.input(|i| !i.focused || i.key_pressed(egui::Key::Escape)) {
            self.clicks = DividerClicks::default();
            self.grab_offset = None;
        } else if let Some(handle) = ui.ctx().read_response(id) {
            // 按下和快速移动可能同帧到达，要按最初的落点认领拖动，而非按帧末悬停位置。
            if let Some(origin) = ui.input(|i| {
                i.pointer
                    .press_origin()
                    .filter(|_| i.pointer.primary_pressed())
            }) {
                self.grab_offset = (handle.interact_rect.contains(origin)
                    && ui.ctx().layer_id_at(origin) == Some(handle.layer_id))
                .then_some(origin.x - handle.rect.left());
            }
            if let Some(offset) = self.grab_offset
                && let Some(pointer) = ui.input(|i| {
                    i.pointer
                        .interact_pos()
                        .filter(|_| i.pointer.is_decidedly_dragging())
                })
            {
                self.custom_width =
                    Some((pointer.x - bounds.left() - offset).clamp(minimum, maximum));
            }
            if !ui.input(|i| i.pointer.primary_down()) {
                self.grab_offset = None;
            }
        }
        self.custom_width
            .unwrap_or(DEFAULT_FOLDER_WIDTH)
            .clamp(minimum, maximum)
    }

    /// 在侧栏实际边界建立热区，拖出热区后仍为已抓住的分隔线提供反馈。
    pub(super) fn show_handle(&mut self, ui: &egui::Ui, panel: egui::Rect, enabled: bool) {
        let bounds = ui.max_rect();
        let x = panel.right();
        let line =
            egui::Rect::from_x_y_ranges(x..=x + divider_width(bounds.width()), panel.y_range());
        let grip = divider::grip_rect(ui, line, bounds, Axis::Horizontal);
        let id = ui.id().with("目录树分隔线");
        // 编辑器直接读取指针事件；独立热区让正文和左侧的目录滑块都能辨认这次按压的归属。
        let handle = egui::Area::new(id.with("热区"))
            .order(egui::Order::Middle)
            .fixed_pos(grip.min)
            .default_size(grip.size())
            .constrain_to(grip)
            .enabled(enabled)
            .show(ui.ctx(), |ui| {
                ui.set_min_size(grip.size());
                ui.interact(grip, id, egui::Sense::click_and_drag())
            })
            .inner;
        let hovered = handle.hover_pos().is_some_and(|pos| grip.contains(pos))
            && !ui.input(|i| i.pointer.primary_down());
        let highlighted =
            enabled && ui.input(|i| i.focused) && (self.grab_offset.is_some() || hovered);
        divider::paint_divider(ui, line, egui::CursorIcon::ResizeHorizontal, highlighted);
        // 本轮先保留点击时的热区，避免合并到同一帧的按压被复位后露出的正文接收。
        if self.clicks.double_clicked(&handle) && self.custom_width.take().is_some() {
            ui.ctx().request_discard("目录树恢复默认宽度");
            ui.ctx().request_repaint();
        }
    }
}

impl Workspace {
    /// 取消选择时保留文档和目录，原生面板返回错误时在当前窗口提示。
    pub(in crate::ui) fn accept_picker(
        &mut self,
        ctx: &egui::Context,
        target: OpenTarget,
        result: io::Result<Option<PathBuf>>,
    ) {
        self.open_with_launcher(ctx, target, result, |path| {
            crate::window::open_new_window(ctx, Some(path))
        });
    }

    /// 选定目标后才更新窗口。分屏打开目录时，共享目录树中的文件将打开在新窗格。
    pub(in crate::ui) fn open_with_launcher(
        &mut self,
        ctx: &egui::Context,
        target: OpenTarget,
        selection: io::Result<Option<PathBuf>>,
        launch: impl FnOnce(&Path) -> io::Result<()>,
    ) {
        let path = match selection {
            Ok(Some(path)) => path,
            Ok(None) => return,
            Err(error) => {
                self.report_error(ctx, format!("无法选择文件或文件夹：{error}"));
                return;
            }
        };
        match target {
            OpenTarget::CurrentWindow => self.open_current_path(ctx, path),
            OpenTarget::NewWindow => {
                if let Err(error) = launch(&path) {
                    self.report_error(ctx, format!("无法在新窗口打开 {}：{error}", path.display()));
                }
            }
            OpenTarget::Split(direction) if path.is_dir() => {
                self.open_folder(ctx, path, Some(direction))
            }
            OpenTarget::Split(direction) => self.begin_open_file(ctx, path, Some(direction)),
        }
    }

    /// 先在后台读取目标，避免文件打开失败时中断原终端或留下空窗格。
    pub(super) fn begin_open_file(
        &mut self,
        ctx: &egui::Context,
        path: PathBuf,
        split: Option<Direction>,
    ) {
        let mut reader = Box::<Reader>::default();
        reader.load_file(ctx, path, None);
        if let Some(error) = reader.notifications.message.take() {
            self.report_error(ctx, error);
        } else {
            self.pending_file = Some(PendingFile { reader, split });
            ctx.request_repaint();
        }
    }

    /// 首屏到达后再创建分屏或替换原终端，等待期间允许取消。
    pub(super) fn poll_open_file(&mut self, ctx: &egui::Context) {
        let Some(pending) = &mut self.pending_file else {
            return;
        };
        let documents = &mut pending.reader.documents;
        let result = if let Some(media) = documents.media_mut() {
            media.poll();
            media.open_result().map_err(str::to_owned)
        } else {
            let session = documents.source_mut().expect("文件已交给后台读取");
            session.poll();
            match session.error() {
                Some(error) => Err(format!(
                    "无法打开 {}：{error}",
                    session.path().expect("已选文件").display()
                )),
                None => Ok(session.view().is_some()),
            }
        };
        if PendingFile::cancel_requested(ctx, matches!(result, Ok(false))) {
            self.pending_file = None;
            ctx.request_repaint();
        } else if let Err(message) = result {
            self.pending_file = None;
            self.report_error(ctx, message);
        } else if result == Ok(true) {
            let pending = self.pending_file.take().expect("文件已就绪");
            let pane = Pane::Document(pending.reader);
            if let Some(direction) = pending.split {
                self.insert_split(ctx, direction, pane);
            } else {
                *self.active_pane() = pane;
                ctx.request_repaint();
            }
        }
    }

    /// 目录只更新侧栏；文件交给活动窗格，失效的树节点在替换文档前报告。
    pub(in crate::ui) fn open_current_path(&mut self, ctx: &egui::Context, path: PathBuf) {
        let metadata = path.metadata();
        if metadata.as_ref().is_ok_and(|entry| entry.is_dir()) {
            self.open_folder(ctx, path, None);
            return;
        }
        match self.active_pane() {
            Pane::Document(reader) => match metadata {
                Ok(entry) if entry.is_file() => reader.open(ctx, path),
                Ok(_) => self.report_error(ctx, format!("{} 不是普通文件或文件夹", path.display())),
                Err(error) => {
                    self.report_error(ctx, format!("无法打开 {}：{error}", path.display()))
                }
            },
            Pane::Terminal(_) => self.request_terminal_action(ctx, TerminalAction::OpenFile(path)),
        }
    }

    /// 目录树和文档会话使用相同的绝对路径，保留用户选中的符号链接名称。
    pub(super) fn open_folder(
        &mut self,
        ctx: &egui::Context,
        path: PathBuf,
        split: Option<Direction>,
    ) {
        let root = match std::path::absolute(&path).and_then(|root| {
            // “..” 可能经过符号链接，必须由文件系统解析才能确定实际的目录名。
            if root
                .components()
                .any(|part| part == std::path::Component::ParentDir)
            {
                root.canonicalize()
            } else {
                Ok(root)
            }
        }) {
            Ok(root) => root,
            Err(error) => {
                self.report_error(
                    ctx,
                    format!("无法确定目录 {} 的路径：{error}", path.display()),
                );
                return;
            }
        };
        if let Some(direction) = split {
            match Pane::new_untitled(ctx) {
                Ok(pane) => self.insert_split(ctx, direction, pane),
                Err(error) => {
                    self.report_error(ctx, error);
                    return;
                }
            }
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(root.display().to_string()));
        self.folder = Some(FolderTree::new(root));
        ctx.request_repaint();
    }

    /// 工作区只绘制一棵树。限制最大宽度，让窄窗口仍能显示编辑区。
    pub(super) fn show_folder(
        &mut self,
        ui: &mut egui::Ui,
    ) -> Option<egui::InnerResponse<Option<PathBuf>>> {
        let enabled = !self.has_modal();
        let tree = self.folder.as_mut()?;
        let selected = self.panes[&self.active]
            .reader()
            .and_then(|r| r.documents.path());
        let width = self.folder_divider.width(ui, enabled);
        let frame = egui::Frame::side_top_panel(ui.style()).inner_margin(0);
        let panel = egui::SidePanel::left("工作区目录树")
            .resizable(false)
            .show_separator_line(false)
            .exact_width(width)
            .frame(frame)
            .show_inside(ui, |ui| {
                if !enabled {
                    ui.disable();
                }
                tree.show(ui, selected)
            });
        let file = match panel.inner {
            Ok(file) => file.filter(|path| Some(path.as_path()) != selected),
            Err(error) => {
                self.report_error(ui.ctx(), error);
                None
            }
        };
        Some(egui::InnerResponse::new(file, panel.response))
    }
}

#[cfg(test)]
mod tests;
