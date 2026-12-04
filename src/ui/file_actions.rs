//! 文档切换、打开终端和关闭窗格共用离开确认，由工作区交付窗格变更。
mod encoding;
#[cfg(test)]
mod tests;

use std::{
    borrow::Cow,
    io,
    path::{Path, PathBuf},
};

use eframe::egui;
use vast::{SaveTask, Session};

use super::{PaneCommand, Reader, dialog, split::Direction};

pub(super) const UNTITLED_NAME: &str = "Untitled";

pub(super) enum OpenTarget {
    CurrentWindow,
    NewWindow,
    Split(Direction),
}

#[cfg(target_os = "macos")]
pub(super) use crate::macos_documents::choose_open_path;

/// 此平台的文件和文件夹有各自的系统选择器，取消时均保留当前窗格。
#[cfg(not(target_os = "macos"))]
pub(super) fn choose_open_path() -> io::Result<Option<PathBuf>> {
    Ok(rfd::FileDialog::new().set_title("打开文件").pick_file())
}

#[cfg(not(target_os = "macos"))]
pub(super) fn choose_open_folder() -> Option<PathBuf> {
    rfd::FileDialog::new().set_title("打开文件夹").pick_folder()
}

fn filename(path: Option<&Path>) -> Cow<'_, str> {
    path.map_or(Cow::Borrowed(UNTITLED_NAME), |path| {
        path.file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy()
    })
}

/// 另存时从原目录和文件名开始选择，未命名草稿使用窗口中显示的默认名。
fn choose_save_path(path: Option<&Path>) -> Option<PathBuf> {
    let mut dialog = rfd::FileDialog::new().set_file_name(filename(path));
    if let Some(parent) = path.and_then(Path::parent) {
        dialog = dialog.set_directory(parent);
    }
    dialog.save_file()
}

/// 反编译源码默认与原件同目录；沿用 .class 名称会把文本误认为字节码。
fn suggested_save_path(session: &Session) -> Option<PathBuf> {
    let path = session.path()?;
    Some(if session.is_decompiled() {
        path.with_extension("java")
    } else {
        path.to_owned()
    })
}

#[derive(Default)]
pub(super) struct FileActions {
    title_has_asterisk: Option<bool>,
    pending: Option<Departure>,
    save_before_leaving: bool,
    task: Option<SaveTask>,
    save_again: bool,
    close_decision: Option<bool>,
    failure: Option<String>,
}

enum Departure {
    Open(PathBuf),
    Terminal,
    Close,
}

impl Departure {
    /// 关闭窗格和改为终端都会释放编辑器，须先等待后台副本清理完成。
    fn closes_editor(&self) -> bool {
        matches!(self, Self::Terminal | Self::Close)
    }
}

impl FileActions {
    pub(super) fn has_dialog(&self) -> bool {
        self.pending.is_some()
    }

    /// 工作区消费一次关闭决定；没有决定表示仍在等待用户或后台任务。
    pub(super) fn take_close_decision(&mut self) -> Option<bool> {
        self.close_decision.take()
    }

    /// 激活其他窗格后，原生标题已经由其他文档占用，回到此窗格时需要重新提交。
    pub(super) fn invalidate_title(&mut self) {
        self.title_has_asterisk = None;
    }

    fn cancel_departure(&mut self) {
        if matches!(self.pending.take(), Some(Departure::Close)) {
            self.close_decision = Some(false);
        }
        self.save_before_leaving = false;
        self.failure = None;
    }
}

impl Reader {
    /// 只有读写所选路径或其子项的原位保存、另存和编码副本需要在回收前完成。
    pub(super) fn has_write_under(&self, path: &Path) -> bool {
        self.files
            .task
            .as_ref()
            .is_some_and(|task| task.uses_path(path))
            || self
                .copy_job
                .as_ref()
                .is_some_and(|task| task.uses_path(path))
    }

    /// 系统回收成功后让受影响的窗格脱离原路径，未写盘的编辑仍可撤销或另存。
    pub(super) fn on_tree_trashed(&mut self, ctx: &egui::Context, path: &Path) {
        if !self
            .documents
            .path()
            .is_some_and(|open| open.starts_with(path))
        {
            return;
        }
        self.restore_json_source(ctx);
        if self
            .documents
            .source_mut()
            .is_some_and(Session::detach_unsaved_file)
        {
            self.markdown.refresh_path(false);
            self.focus_editor_on_load = true;
            self.files.invalidate_title();
        } else {
            self.documents.close();
            self.start_untitled(ctx);
        }
        ctx.request_repaint();
    }

    /// 未写盘的空白文档也允许首次保存，离开未编辑过的空白文档则直接放行。
    pub(super) fn document_needs_save(&self) -> bool {
        self.documents
            .source()
            .is_some_and(|session| session.path().is_none() || session.is_dirty())
    }

    /// 已打开的只读文件也可以另存；同一文档每次只允许一个保存任务。
    pub(super) fn can_save_as(&self) -> bool {
        self.files.task.is_none() && self.documents.source().and_then(Session::length).is_some()
    }

    /// 请求打开文件时保留当前会话，直到未保存内容得到明确处置。
    pub(super) fn open(&mut self, ctx: &egui::Context, path: PathBuf) {
        self.request_departure(ctx, Departure::Open(path));
    }

    /// 工作区启动终端前保留当前文档；保存、放弃修改和取消均沿用打开文件的流程。
    pub(super) fn request_terminal(&mut self, ctx: &egui::Context) {
        self.request_departure(ctx, Departure::Terminal);
    }

    /// 终端使用源文件所在目录。未命名草稿优先使用目录树根目录，独立草稿使用用户主目录。
    pub(super) fn terminal_directory(&self, folder: Option<&Path>) -> io::Result<PathBuf> {
        let directory = match self.documents.path() {
            Some(path) => path.parent().map(Path::to_owned).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "无法确定文档所在目录")
            })?,
            None => folder
                .map(Path::to_owned)
                .or_else(std::env::home_dir)
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "无法确定用户主目录"))?,
        };
        std::path::absolute(directory)
    }

    /// 原生退出或关闭分割前，工作区须等待该窗格完成的操作或处理未保存内容。
    pub(super) fn needs_close_confirmation(&self) -> bool {
        self.files.has_dialog() || self.departure_blocked(&Departure::Close)
    }

    /// 关闭请求只作用于当前窗格，显式确认后通过工作区交付关闭结果。
    pub(super) fn request_close(&mut self, ctx: &egui::Context) {
        self.request_departure(ctx, Departure::Close);
    }

    /// 编码副本属于窗格，普通文件切换允许其继续写入；移除窗格则必须先等其结束。
    fn departure_blocked(&self, target: &Departure) -> bool {
        self.files.task.is_some()
            || self.documents.source().is_some_and(Session::is_dirty)
            || (target.closes_editor() && self.copy_job.is_some())
    }

    fn request_departure(&mut self, ctx: &egui::Context, target: Departure) {
        if self.files.pending.is_some() {
            return;
        }
        if target.closes_editor()
            && let Some(task) = &self.copy_job
        {
            task.cancel();
        }
        if self.departure_blocked(&target) {
            self.editor.suspend_input();
            self.close_find(ctx);
            self.close_jump(ctx);
            self.files.pending = Some(target);
            self.files.failure = None;
        } else {
            self.leave(ctx, target);
        }
    }

    fn leave(&mut self, ctx: &egui::Context, target: Departure) {
        match target {
            Departure::Open(path) => self.load_file(ctx, path, None),
            Departure::Terminal => {
                self.pane_command = Some(PaneCommand::OpenTerminal(OpenTarget::CurrentWindow))
            }
            Departure::Close => self.files.close_decision = Some(true),
        }
    }

    /// 连续保存合并到最新修改版本；失败仍由发起保存的文档显示原因。
    pub(super) fn save(&mut self, ctx: &egui::Context) {
        self.save_with_dialog(ctx, || choose_save_path(None));
    }

    /// 首次保存才向用户选择路径；取消时恢复当前文档，包括从离开确认发起的保存。
    pub(super) fn save_with_dialog(
        &mut self,
        ctx: &egui::Context,
        choose_path: impl FnOnce() -> Option<PathBuf>,
    ) {
        let Some(session) = self.documents.source() else {
            return;
        };
        if self.files.task.is_some() {
            self.files.save_again = true;
            return;
        }
        if session.path().is_none() {
            self.save_as_with_dialog(ctx, choose_path);
        } else if session.is_dirty() {
            self.start_save(ctx, None);
        } else if let Some(reason) = session.read_only_reason() {
            self.notifications.message = Some(format!("Read-only: {reason}"));
        }
    }

    pub(super) fn save_as(&mut self, ctx: &egui::Context) {
        let path = self.documents.source().and_then(suggested_save_path);
        self.save_as_with_dialog(ctx, || choose_save_path(path.as_deref()));
    }

    /// 即使当前文件没有改动，也让用户指定保存位置；取消后保留当前文档及其修改。
    pub(super) fn save_as_with_dialog(
        &mut self,
        ctx: &egui::Context,
        choose_path: impl FnOnce() -> Option<PathBuf>,
    ) {
        if !self.can_save_as() {
            return;
        }
        if let Some(target) = choose_path() {
            self.start_save(ctx, Some(target));
        } else {
            self.files.cancel_departure();
            ctx.request_repaint();
        }
    }

    /// 原位保存和另存共用完成通知与错误处理；记录旧路径以便成功后刷新依赖文件位置的视图。
    fn start_save(&mut self, ctx: &egui::Context, target: Option<PathBuf>) {
        let Some(session) = self.documents.source() else {
            return;
        };
        let repaint = ctx.clone();
        let notify = move || repaint.request_repaint();
        let result = match target {
            Some(path) => SaveTask::start_as(session, path, notify),
            None => SaveTask::start(session, notify),
        };
        match result {
            Ok(task) => {
                self.files.failure = None;
                self.files.task = Some(task);
            }
            Err(error) => self.save_failed(error),
        }
    }

    fn save_failed(&mut self, error: std::io::Error) {
        let message = format!("Could not save the file: {error}");
        if self.files.pending.is_some() {
            self.files.failure = Some(message);
        } else {
            self.notifications.message = Some(message);
        }
        self.files.save_before_leaving = false;
        self.files.save_again = false;
    }

    /// 每个窗格都回收自己的后台结果；文档写入与转码清理均完成后才允许关闭。
    pub(super) fn poll_file_tasks(&mut self, ctx: &egui::Context) {
        self.poll_copy();
        let source = self.documents.source_mut();
        if let (Some(pending), Some(session)) = (&self.files.task, source)
            && let Some(result) = pending.poll(session)
        {
            let dirty = session.is_dirty();
            if pending.source_path() != session.path() {
                let previously_json = super::json::has_json_extension(pending.source_path());
                self.files.invalidate_title();
                self.markdown.refresh_path(session.is_markdown());
                self.json_path_changed(ctx, previously_json);
            }
            self.files.task = None;
            // 本帧已绘制正文和状态栏，下一帧才会使用保存后的文件名及语法规则。
            ctx.request_repaint();
            match result {
                Err(error) => self.save_failed(error),
                Ok(()) => {
                    let again = std::mem::take(&mut self.files.save_again);
                    if dirty && (again || self.files.save_before_leaving) {
                        self.save(ctx);
                    }
                }
            }
        }
        if let Some(target) = self.files.pending.take() {
            if self.files.failure.is_some() || self.departure_blocked(&target) {
                self.files.pending = Some(target);
            } else {
                self.files.save_before_leaving = false;
                self.leave(ctx, target);
            }
        }
    }

    /// 打开结果就绪或文档离开、回到已保存版本时，才向原生窗口发送新标题。
    pub(super) fn update_title(&mut self, ctx: &egui::Context) {
        let path = self.documents.path();
        if self.documents.media().is_none()
            && self
                .documents
                .source()
                .is_none_or(|session| path.is_some() && session.length().is_none())
        {
            return;
        }
        // 切换文档或活动窗格时已使缓存失效，普通绘制只需比较修改标记。
        let has_asterisk = self.document_needs_save();
        if self.files.title_has_asterisk == Some(has_asterisk) {
            return;
        }
        let mut title = filename(path).into_owned();
        if has_asterisk {
            title.push('*');
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
        self.files.title_has_asterisk = Some(has_asterisk);
    }

    pub(super) fn confirm_departure(&mut self, ctx: &egui::Context) {
        if self.files.pending.is_none() {
            return;
        }
        let cancelling_copy = self
            .files
            .pending
            .as_ref()
            .is_some_and(Departure::closes_editor)
            && self.copy_job.is_some();
        let busy = self.files.task.is_some() || cancelling_copy;
        // 即使空白草稿的首次保存失败，离开确认也应允许重试该次保存。
        let needs_save = self.document_needs_save();
        let filename = filename(self.documents.path());
        let mut save = false;
        let mut discard = false;
        let mut cancel = false;
        let visuals = &ctx.style().visuals;
        let dialog = egui::Modal::new(egui::Id::new("未保存的文档"))
            .frame(dialog::surface(visuals).inner_margin(16))
            .backdrop_color(egui::Color32::from_black_alpha(if visuals.dark_mode {
                80
            } else {
                42
            }))
            .show(ctx, |ui| {
                ui.set_width((ctx.content_rect().width() - 48.0).clamp(1.0, 296.0));
                ui.horizontal(|ui| {
                    if busy {
                        ui.add(
                            egui::Spinner::new()
                                .size(15.0)
                                .color(super::ink_color(visuals.dark_mode)),
                        );
                    }
                    let title = if cancelling_copy {
                        "正在取消编码副本…"
                    } else if busy {
                        "Saving file…"
                    } else if needs_save {
                        "Save changes?"
                    } else {
                        "File saved"
                    };
                    ui.label(
                        egui::RichText::new(title)
                            .size(17.0)
                            .strong()
                            .color(visuals.strong_text_color()),
                    );
                });
                ui.add(
                    egui::Label::new(egui::RichText::new(filename.as_ref()).size(13.0).weak())
                        .truncate(),
                )
                .on_hover_text(filename.as_ref());
                if let Some(error) = &self.files.failure {
                    ui.colored_label(visuals.error_fg_color, error);
                }
                ui.add_space(12.0);
                let footer = egui::vec2(ui.available_width(), dialog::ACTION_HEIGHT);
                ui.allocate_ui_with_layout(
                    footer,
                    egui::Layout::right_to_left(egui::Align::Center),
                    |ui| {
                        if !busy {
                            if needs_save {
                                save = dialog::action(ui, "Save", true).clicked();
                            } else {
                                discard = dialog::action(ui, "Continue", true).clicked();
                            }
                        }
                        cancel = dialog::action(ui, "Cancel", false).clicked();
                        if needs_save && !busy {
                            ui.with_layout(
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    discard =
                                        dialog::action(ui, "Discard Changes", false).clicked();
                                },
                            );
                        }
                    },
                );
            });
        if cancel || dialog.should_close() {
            self.files.cancel_departure();
        } else if save {
            self.files.save_before_leaving = true;
            self.save(ctx);
        } else if discard && let Some(target) = self.files.pending.take() {
            self.files.failure = None;
            self.leave(ctx, target);
        }
    }
}
