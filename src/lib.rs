//! Vast 的文档会话。桌面端和集成测试通过同一个入口访问快照。
mod class_preview;
mod document;
mod edit;
mod encoding;
mod format;
mod highlight;
mod json_format;
mod line_index;
mod position;
mod save;
mod search;
mod session;
mod storage;
mod task;
#[cfg(test)]
#[path = "../tests/support/mod.rs"]
mod test_support;
mod transcode;
mod viewport;

pub use class_preview::run_class_worker;
pub use edit::{EDIT_LIMIT_BYTES, EditSnapshot};
pub use encoding::{TextEncoding, display_columns, display_columns_at};
pub use format::{FileFormat, LineEnding};
pub use highlight::{LanguageMode, SyntaxKind, SyntaxLanguage, SyntaxSpan};
pub use position::{DocumentOffset, WindowOffset};
pub use save::SaveTask;
pub use search::{MAX_QUERY_BYTES, SearchCounts, SearchOptions, SearchStatus};
pub use session::{
    CaretPositionTask, IndexProgress, JsonFormatTask, MARKDOWN_PAGE_BYTES, MarkdownPageSearch,
    MarkdownSource, Navigation, SelectionTask, SelectionUnit, Session, markdown_footnote_anchor,
    markdown_footnote_link, markdown_page_count, markdown_visible_html,
};
pub use task::ReadTask;
pub use transcode::TranscodeTask;
pub use viewport::{Row, View, VisualRowCount};
