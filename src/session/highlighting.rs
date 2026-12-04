//! 按文件类型和可见片段调度词法分析。滚动、搜索和保存独立于着色进度。

use std::sync::Arc;

use super::Session;
use crate::{
    Row, SyntaxSpan,
    document::Document,
    highlight::{HighlightWorker, LanguageMode, SyntaxLanguage},
};

pub(super) struct Highlighting {
    worker: HighlightWorker,
    pub(super) requested_rows: Option<usize>,
    start_error: Option<String>,
}

impl Highlighting {
    pub(super) fn new(language: SyntaxLanguage, notify: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self {
            worker: HighlightWorker::new(language, notify),
            requested_rows: None,
            start_error: None,
        }
    }

    /// 在下一版可见前作废已着色的文本。变更起点之前的字节仍可供后台复用。
    pub(super) fn invalidate(&mut self, unchanged_prefix: u64, unchanged_lines_end: u64) {
        self.worker
            .invalidate(unchanged_prefix, unchanged_lines_end);
        self.requested_rows = None;
        self.start_error = None;
    }

    /// 为指定版本的可见行发起请求。新视口交付时也走同一页预算与错误处理。
    pub(super) fn request(&mut self, document: Arc<Document>, rows: &[Row]) {
        if self.requested_rows == Some(rows.len()) || self.start_error.is_some() {
            return;
        }
        let ranges = rows
            .iter()
            .map(Row::visible_document_range)
            .filter(|range| !range.is_empty())
            .collect();
        self.requested_rows = Some(rows.len());
        if let Err(error) = self.worker.request(document, ranges) {
            self.start_error = Some(error.to_string());
        }
    }

    pub(super) fn is_complete(&self) -> bool {
        self.start_error.is_some() || self.worker.is_complete()
    }
}

impl Session {
    /// 返回当前语言的行注释前缀。没有行注释语法或尚未识别语言时返回空值，关闭着色不影响结果。
    pub fn line_comment_prefix(&self) -> Option<&'static str> {
        use SyntaxLanguage::*;
        match self.highlight_language()? {
            C | CHeader | Cpp | Go | Java | JavaScript | Jsonc | ObjectiveC | Rust | Tsx
            | TypeScript => Some("//"),
            Properties | Python | Shell | Toml => Some("#"),
            Sql => Some("--"),
            Css | Html | Json | Log | Markdown | ThreadDump | Xml => None,
        }
    }

    /// 按文档格式启用 Markdown 视图，关闭源码着色后仍可阅读预览。
    pub fn is_markdown(&self) -> bool {
        self.detected_language == Some(SyntaxLanguage::Markdown)
    }

    /// 文件自动识别或手选的当前语言是否有关联的语法规则。
    pub fn supports_highlighting(&self) -> bool {
        self.highlight_language().is_some()
    }

    /// 当前会话是否启用语法着色。
    pub fn is_highlight_enabled(&self) -> bool {
        self.highlight.is_some()
    }

    /// 返回综合用户选择和文件识别的实际语言，纯文本没有词法规则。
    pub fn highlight_language(&self) -> Option<SyntaxLanguage> {
        match self.language_mode {
            LanguageMode::Auto => self.detected_language,
            LanguageMode::PlainText => None,
            LanguageMode::Manual(language) => Some(language),
        }
    }

    /// 返回当前文件的自动或手动选择，用于在菜单中标记选中项。
    pub fn language_mode(&self) -> LanguageMode {
        self.language_mode
    }

    /// 手选语言或恢复自动时立即应用着色，保留文档内容、光标和编辑历史。
    pub fn set_language_mode(&mut self, mode: LanguageMode) {
        self.language_mode = mode;
        self.set_highlight_enabled(true);
    }

    /// 同一文档的重新解码或排版视图沿用用户设置，各自按自己的原文识别语言。
    pub fn copy_highlight_settings(&mut self, source: &Session) {
        self.language_mode = source.language_mode;
        self.set_highlight_enabled(source.highlight_requested);
    }

    /// 开关只影响当前文件，关闭时丢弃已有结果并通知后台停止。
    pub fn set_highlight_enabled(&mut self, enabled: bool) {
        self.highlight_requested = enabled;
        self.refresh_highlighter();
    }

    /// 后台取样和另存为更新自动识别结果，即使手选了其他语言也可随时恢复自动。
    pub(super) fn set_detected_language(&mut self, language: Option<SyntaxLanguage>) {
        self.detected_language = language;
        self.refresh_highlighter();
    }

    fn refresh_highlighter(&mut self) {
        let language = self
            .highlight_language()
            .filter(|_| self.highlight_requested && self.shared.failure.get().is_none());
        if language
            == self
                .highlight
                .as_ref()
                .map(|highlight| highlight.worker.language())
        {
            return;
        }
        self.highlight = None;
        if let Some(frame) = &mut self.edit_frame {
            frame.colors = Arc::default();
        }
        self.finish_edit_view();
        self.highlight =
            language.map(|language| Highlighting::new(language, self.shared.notify.clone()));
    }

    /// 仅在可见片段变更后发布请求。各行分别提供文档范围，横向裁切和超长行之间的空隙不占用结果缓存。
    pub fn request_highlight(&mut self, visible_rows: usize) {
        if self.highlight.is_none() {
            return;
        }
        let Some(document) = self.current_document().cloned() else {
            return;
        };
        if let (Some(highlight), Some(view)) = (&mut self.highlight, &self.view) {
            highlight.request(document, &view.rows[..visible_rows.min(view.rows.len())]);
        }
    }

    /// 返回当前快照已确认的着色区间。后台尚未完成的片段可立即按纯文本绘制。
    pub fn highlight_spans(&self) -> Arc<[SyntaxSpan]> {
        self.highlight
            .as_ref()
            .map_or_else(Arc::default, |highlight| highlight.worker.spans())
    }

    /// 着色失败单独显示，保留正文浏览和编辑能力。
    pub fn highlight_error(&self) -> Option<String> {
        let highlight = self.highlight.as_ref()?;
        highlight
            .start_error
            .clone()
            .or_else(|| highlight.worker.error())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn line_comment_prefix_follows_the_document_language_with_highlighting_disabled() {
        let mut session = Session::untitled(|| {}).unwrap();
        assert_eq!(session.line_comment_prefix(), None);
        session.set_highlight_enabled(false);
        for (filename, expected) in [
            ("main.c", Some("//")),
            ("view.H", Some("//")),
            ("main.cpp", Some("//")),
            ("View.m", Some("//")),
            ("theme.css", None),
            ("main.go", Some("//")),
            ("script.js", Some("//")),
            ("Cargo.toml", Some("#")),
            ("main.ts", Some("//")),
            ("main.tsx", Some("//")),
            ("Main.java", Some("//")),
            ("config.jsonc", Some("//")),
            ("main.rs", Some("//")),
            ("local.properties", Some("#")),
            ("script.PY", Some("#")),
            ("build.sh", Some("#")),
            ("query.sql", Some("--")),
            ("index.html", None),
            ("config.json", None),
            ("app.log", None),
            ("README.md", None),
            ("dump.jstack", None),
            ("config.xml", None),
            ("README", None),
        ] {
            session.set_detected_language(SyntaxLanguage::from_path(Path::new(filename)));
            assert_eq!(session.line_comment_prefix(), expected, "{filename}");
            assert!(!session.is_highlight_enabled());
        }
    }
}
