//! 按文件类型和可见片段调度词法分析。滚动、搜索和保存独立于着色进度。

use std::sync::Arc;

use super::Session;
use crate::{
    Row, SyntaxSpan,
    highlight::{HighlightWorker, SyntaxLanguage},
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
    pub(super) fn invalidate(&mut self, unchanged_prefix: u64) {
        self.worker.invalidate(unchanged_prefix);
        self.requested_rows = None;
        self.start_error = None;
    }
}

impl Session {
    /// 当前文件的扩展名是否有关联的语法规则。
    pub fn supports_highlighting(&self) -> bool {
        SyntaxLanguage::from_path(&self.path).is_some()
    }

    /// 当前会话是否启用语法着色。
    pub fn is_highlight_enabled(&self) -> bool {
        self.highlight.is_some()
    }

    /// 开关只影响当前文件，关闭时丢弃已有结果并通知后台停止。
    pub fn set_highlight_enabled(&mut self, enabled: bool) {
        if !enabled {
            self.highlight = None;
        } else if self.highlight.is_none()
            && let Some(language) = SyntaxLanguage::from_path(&self.path)
        {
            self.highlight = Some(Highlighting::new(language, self.shared.notify.clone()));
        }
    }

    /// 仅在可见片段变更后发布请求。各行分别提供文档范围，横向裁切和超长行之间的空隙不占用结果缓存。
    pub fn request_highlight(&mut self, visible_rows: usize) {
        let Some(highlight) = self.highlight.as_ref() else {
            return;
        };
        let Some(view) = self.view.as_ref() else {
            return;
        };
        let count = visible_rows.min(view.rows.len());
        if highlight.requested_rows == Some(count) || highlight.start_error.is_some() {
            return;
        }
        let Some(document) = self.current_document().cloned() else {
            return;
        };
        let ranges = view.rows[..count]
            .iter()
            .map(Row::visible_document_range)
            .filter(|range| !range.is_empty())
            .collect();
        let highlight = self.highlight.as_mut().expect("当前会话已启用高亮");
        highlight.requested_rows = Some(count);
        if let Err(error) = highlight.worker.request(document, ranges) {
            highlight.start_error = Some(error.to_string());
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
