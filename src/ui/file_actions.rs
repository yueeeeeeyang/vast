//! 文件替换和退出共用一次性离开请求。成功写入对应版本后才能自动离开。
mod encoding;

use std::path::PathBuf;

use eframe::egui;
use vast::{SaveTask, Session};

use super::{Reader, dialog};

#[derive(Default)]
pub(super) struct FileActions {
    filename: String,
    title_pending: bool,
    pending: Option<Departure>,
    save_before_leaving: bool,
    task: Option<SaveTask>,
    save_again: bool,
    allow_close: bool,
    failure: Option<String>,
}

enum Departure {
    Open(PathBuf),
    Quit,
}

impl FileActions {
    pub(super) fn opened(&mut self, filename: String) {
        *self = Self {
            filename,
            title_pending: true,
            ..Default::default()
        };
    }

    pub(super) fn has_dialog(&self) -> bool {
        self.pending.is_some()
    }
}

impl Reader {
    /// 请求打开文件时保留当前会话，直到未保存内容得到明确处置。
    pub(super) fn open(&mut self, ctx: &egui::Context, path: PathBuf) {
        self.request_departure(ctx, Departure::Open(path));
    }

    fn request_departure(&mut self, ctx: &egui::Context, target: Departure) {
        if self.files.pending.is_some() {
            return;
        }
        if self.files.task.is_some() || self.session.as_ref().is_some_and(Session::is_dirty) {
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
            Departure::Quit => {
                self.files.allow_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    /// 连续保存合并到最新修改版本；失败仍由发起保存的文档显示原因。
    pub(super) fn save(&mut self, ctx: &egui::Context) {
        let Some(session) = self.session.as_ref() else {
            return;
        };
        if self.files.task.is_some() {
            self.files.save_again = true;
        } else if session.is_dirty() {
            self.files.failure = None;
            match SaveTask::start(session, {
                let ctx = ctx.clone();
                move || ctx.request_repaint()
            }) {
                Ok(task) => self.files.task = Some(task),
                Err(error) => self.save_failed(error),
            }
        } else if let Some(reason) = session.read_only_reason() {
            self.notice = Some(format!("Read-only: {reason}"));
        }
    }

    fn save_failed(&mut self, error: std::io::Error) {
        let message = format!("Could not save the file: {error}");
        if self.files.pending.is_some() {
            self.files.failure = Some(message);
        } else {
            self.notice = Some(message);
        }
        self.files.save_before_leaving = false;
        self.files.save_again = false;
    }

    pub(super) fn poll_save_and_close(&mut self, ctx: &egui::Context) {
        if self.poll_copy(ctx) {
            return;
        }
        if let (Some(task), Some(session)) = (&mut self.files.task, &mut self.session)
            && let Some(result) = task.poll(session)
        {
            self.files.task = None;
            match result {
                Err(error) => self.save_failed(error),
                Ok(()) => {
                    let again = std::mem::take(&mut self.files.save_again);
                    if session.is_dirty() && (again || self.files.save_before_leaving) {
                        self.save(ctx);
                    } else if !session.is_dirty()
                        && let Some(target) = self.files.pending.take()
                    {
                        self.files.save_before_leaving = false;
                        self.leave(ctx, target);
                    }
                }
            }
        }
        if !self.files.allow_close
            && ctx.input(|i| i.viewport().close_requested())
            && (self.files.task.is_some() || self.session.as_ref().is_some_and(Session::is_dirty))
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.request_departure(ctx, Departure::Quit);
        }
    }

    /// 只在打开结果就绪时更换标题。打开失败返回欢迎页标题，编辑及保存不改动文件名。
    pub(super) fn update_title(&mut self, ctx: &egui::Context) {
        if !self.files.title_pending {
            return;
        }
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let title = if session.length().is_some() {
            self.files.filename.as_str()
        } else if session.error().is_some() {
            "Vast"
        } else {
            return;
        };
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.into()));
        self.files.title_pending = false;
    }

    pub(super) fn confirm_departure(&mut self, ctx: &egui::Context) {
        if self.files.pending.is_none() {
            return;
        }
        let busy = self.files.task.is_some();
        let dirty = self.session.as_ref().is_some_and(Session::is_dirty);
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
                    let title = if busy {
                        "Saving file…"
                    } else if dirty {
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
                    egui::Label::new(egui::RichText::new(&self.files.filename).size(13.0).weak())
                        .truncate(),
                )
                .on_hover_text(&self.files.filename);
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
                            if dirty {
                                save = dialog::action(ui, "Save", true).clicked();
                            } else {
                                discard = dialog::action(ui, "Continue", true).clicked();
                            }
                        }
                        cancel = dialog::action(ui, "Cancel", false).clicked();
                        if dirty && !busy {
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
            self.files.pending = None;
            self.files.save_before_leaving = false;
            self.files.failure = None;
        } else if save {
            self.files.save_before_leaving = true;
            self.save(ctx);
        } else if discard && let Some(target) = self.files.pending.take() {
            self.files.failure = None;
            self.leave(ctx, target);
        }
    }
}
