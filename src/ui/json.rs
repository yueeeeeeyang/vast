//! JSON 排版是独立的只读视图。光标与查找使用当前视图的坐标，保存始终使用源文档。

use super::{Reader, editor::Editor};
use eframe::egui;
use std::{mem, path::Path};
use vast::{JsonFormatTask, Session};

pub(super) struct SourceView {
    pub(super) session: Session,
    editor: Editor,
}

pub(super) struct JsonView {
    enabled: bool,
    pub(super) task: Option<JsonFormatTask>,
    pub(super) source: Option<SourceView>,
}

impl Default for JsonView {
    fn default() -> Self {
        Self {
            enabled: true,
            task: None,
            source: None,
        }
    }
}

pub(super) fn has_json_extension(path: Option<&Path>) -> bool {
    path.and_then(Path::extension)
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
}

impl Reader {
    /// 文件操作与窗口标题使用原文，包括进入预览前尚未保存的编辑。
    pub(super) fn source_session(&self) -> Option<&Session> {
        self.json
            .source
            .as_ref()
            .map(|source| &source.session)
            .or(self.session.as_ref())
    }

    pub(super) fn is_json_file(&self) -> bool {
        has_json_extension(self.source_session().and_then(Session::path))
    }

    pub(super) fn json_menu(&mut self, ui: &mut egui::Ui) {
        if ui.checkbox(&mut self.json.enabled, "Format JSON").changed() {
            if !self.json.enabled {
                self.restore_json_source(ui.ctx());
            }
            self.notice = None;
            ui.close();
            ui.ctx().request_repaint();
        }
    }

    /// 退出预览时恢复原光标、选区和撤销历史，同时保留窗口内刚选的显示设置。
    fn restore_json_source(&mut self, ctx: &egui::Context) {
        self.json.task = None;
        if let Some(mut source) = self.json.source.take() {
            self.reset_viewport(ctx);
            if let Some(preview) = &self.session {
                source
                    .session
                    .set_highlight_enabled(preview.is_highlight_enabled());
            }
            source.session.set_word_wrap(self.word_wrap);
            self.session = Some(source.session);
            self.editor = source.editor;
            self.focus_editor_on_load = true;
            ctx.request_repaint();
        }
    }

    /// 另存后重新绑定真实文件，首次获得 JSON 文件名时使用默认显示方式。
    pub(super) fn json_path_changed(&mut self, ctx: &egui::Context, previously_json: bool) {
        self.restore_json_source(ctx);
        if !previously_json {
            self.json.enabled = true;
        }
    }

    fn json_failed(&mut self, ctx: &egui::Context, error: impl std::fmt::Display) {
        self.restore_json_source(ctx);
        self.json.enabled = false;
        self.notice = Some(format!("无法格式化 JSON，已显示原文。{error}"));
        ctx.request_repaint();
    }

    /// 按固定版本异步排版。失效任务不会覆盖后续编辑，格式错误保留原文供修正。
    pub(super) fn poll_json(&mut self, ctx: &egui::Context) {
        if !self.json.enabled || self.files.has_dialog() {
            return;
        }
        let Some(session) = self.session.as_ref() else {
            return;
        };
        if self.json.source.is_some() {
            if session.view().is_none()
                && let Some(error) = session.error().map(str::to_owned)
            {
                self.json_failed(ctx, error);
            }
            return;
        }
        if !has_json_extension(session.path()) || session.length().is_none() {
            return;
        }
        if self
            .json
            .task
            .as_ref()
            .is_some_and(|task| task.revision() != session.revision())
        {
            self.json.task = None;
        }
        if self.json.task.is_none() {
            match JsonFormatTask::start(session) {
                Ok(task) => self.json.task = Some(task),
                Err(error) => self.json_failed(ctx, error),
            }
            return;
        }
        if let Some(result) = self.json.task.as_ref().and_then(|task| task.poll(session)) {
            self.json.task = None;
            match result {
                Ok(mut preview) => {
                    preview.set_highlight_enabled(session.is_highlight_enabled());
                    preview.set_word_wrap(self.word_wrap);
                    self.reset_viewport(ctx);
                    let source = self
                        .session
                        .replace(preview)
                        .expect("格式化任务有对应源文档");
                    self.json.source = Some(SourceView {
                        session: source,
                        editor: mem::take(&mut self.editor),
                    });
                    self.focus_editor_on_load = true;
                    ctx.request_repaint();
                }
                Err(error) => self.json_failed(ctx, error),
            }
        }
    }
}
