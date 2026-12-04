//! JSON 排版是独立的只读视图。光标与查找使用当前视图的坐标，保存始终使用源文档。

use super::{Reader, editor::Editor, media_preview::MediaPreview};
use eframe::egui;
use std::{mem, path::Path};
use vast::{JsonFormatTask, Session};

/// 窗格只持有一种文档，媒体文件不会进入文本解码、编辑或保存流程。
#[derive(Default)]
pub(super) struct DocumentSessions {
    current: OpenContent,
}

#[derive(Default)]
enum OpenContent {
    #[default]
    Empty,
    Text(Box<OpenDocument>),
    Media(MediaPreview),
}

impl OpenContent {
    fn text(&self) -> Option<&OpenDocument> {
        match self {
            Self::Text(document) => Some(document),
            _ => None,
        }
    }

    fn text_mut(&mut self) -> Option<&mut OpenDocument> {
        match self {
            Self::Text(document) => Some(document),
            _ => None,
        }
    }
}

struct OpenDocument {
    source: Session,
    view: DocumentView,
}

enum DocumentView {
    Source,
    FormattedJson(Box<FormattedJson>),
}

struct FormattedJson {
    display: Session,
    source_editor: Editor,
}

impl DocumentSessions {
    pub(super) fn open(&mut self, source: Session) {
        self.current = OpenContent::Text(Box::new(OpenDocument {
            source,
            view: DocumentView::Source,
        }));
    }

    pub(super) fn close(&mut self) {
        self.current = OpenContent::Empty;
    }

    pub(super) fn open_media(&mut self, preview: MediaPreview) {
        self.current = OpenContent::Media(preview);
    }

    pub(super) fn media(&self) -> Option<&MediaPreview> {
        match &self.current {
            OpenContent::Media(preview) => Some(preview),
            _ => None,
        }
    }

    pub(super) fn media_mut(&mut self) -> Option<&mut MediaPreview> {
        match &mut self.current {
            OpenContent::Media(preview) => Some(preview),
            _ => None,
        }
    }

    /// 目录树、标题栏和终端都定位到同一个原始文件。
    pub(super) fn path(&self) -> Option<&Path> {
        match &self.current {
            OpenContent::Text(document) => document.source.path(),
            OpenContent::Media(preview) => Some(preview.path()),
            OpenContent::Empty => None,
        }
    }

    /// 文件名、编码和保存都属于原文，即使窗格正在显示排版结果。
    pub(super) fn source(&self) -> Option<&Session> {
        self.current.text().map(|document| &document.source)
    }

    pub(super) fn source_mut(&mut self) -> Option<&mut Session> {
        self.current.text_mut().map(|document| &mut document.source)
    }

    /// 绘制、查找与导航使用同一份显示文本的字节坐标。
    pub(super) fn display(&self) -> Option<&Session> {
        let document = self.current.text()?;
        Some(match &document.view {
            DocumentView::Source => &document.source,
            DocumentView::FormattedJson(preview) => &preview.display,
        })
    }

    pub(super) fn display_mut(&mut self) -> Option<&mut Session> {
        let document = self.current.text_mut()?;
        Some(match &mut document.view {
            DocumentView::Source => &mut document.source,
            DocumentView::FormattedJson(preview) => &mut preview.display,
        })
    }

    pub(super) fn is_formatted_json(&self) -> bool {
        self.current
            .text()
            .is_some_and(|document| matches!(document.view, DocumentView::FormattedJson(_)))
    }
}

pub(super) struct JsonView {
    enabled: bool,
    pub(super) task: Option<JsonFormatTask>,
}

impl Default for JsonView {
    fn default() -> Self {
        Self {
            enabled: true,
            task: None,
        }
    }
}

pub(super) fn has_json_extension(path: Option<&Path>) -> bool {
    path.and_then(Path::extension)
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
}

impl Reader {
    pub(super) fn is_json_file(&self) -> bool {
        has_json_extension(self.documents.source().and_then(Session::path))
    }

    pub(super) fn json_menu(&mut self, ui: &mut egui::Ui) {
        if ui.checkbox(&mut self.json.enabled, "Format JSON").changed() {
            if !self.json.enabled {
                self.restore_json_source(ui.ctx());
            }
            self.notifications.message = None;
            ui.close();
            ui.ctx().request_repaint();
        }
    }

    /// 退出预览时恢复原光标、选区和撤销历史，同时保留窗口内刚选的显示设置。
    pub(super) fn restore_json_source(&mut self, ctx: &egui::Context) {
        self.json.task = None;
        let Some(OpenDocument {
            source,
            view: DocumentView::FormattedJson(preview),
        }) = self.documents.current.text_mut()
        else {
            return;
        };
        source.copy_highlight_settings(&preview.display);
        source.set_word_wrap(self.word_wrap);
        let editor = mem::take(&mut preview.source_editor);
        // 清理查找时显示入口仍指向预览，取消操作不会提交给原文会话。
        self.reset_viewport(ctx);
        self.documents
            .current
            .text_mut()
            .expect("重置导航保留当前文档")
            .view = DocumentView::Source;
        self.editor = editor;
        self.focus_editor_on_load = true;
        ctx.request_repaint();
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
        self.notifications.message = Some(format!("无法格式化 JSON，已显示原文。{error}"));
        ctx.request_repaint();
    }

    /// 按固定版本异步排版。失效任务不会覆盖后续编辑，格式错误保留原文供修正。
    pub(super) fn poll_json(&mut self, ctx: &egui::Context) {
        if !self.json.enabled || self.files.has_dialog() {
            return;
        }
        let Some(document) = self.documents.current.text() else {
            return;
        };
        if let DocumentView::FormattedJson(preview) = &document.view {
            if preview.display.view().is_none()
                && let Some(error) = preview.display.error().map(str::to_owned)
            {
                self.json_failed(ctx, error);
            }
            return;
        }
        let session = &document.source;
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
                    preview.copy_highlight_settings(session);
                    preview.set_word_wrap(self.word_wrap);
                    self.reset_viewport(ctx);
                    let document = self
                        .documents
                        .current
                        .text_mut()
                        .expect("格式化任务持有对应的源文档");
                    document.view = DocumentView::FormattedJson(Box::new(FormattedJson {
                        display: preview,
                        source_editor: mem::take(&mut self.editor),
                    }));
                    self.focus_editor_on_load = true;
                    ctx.request_repaint();
                }
                Err(error) => self.json_failed(ctx, error),
            }
        }
    }
}
