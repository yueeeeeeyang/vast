//! Vast 的文档会话。桌面端和集成测试通过同一个入口访问快照。
mod document;
mod edit;
mod encoding;
mod format;
mod highlight;
mod line_index;
mod position;
mod save;
mod search;
mod session;
mod storage;
mod transcode;
mod viewport;

pub use edit::{EDIT_LIMIT_BYTES, EditSnapshot};
pub use encoding::{TextEncoding, display_columns, display_columns_at};
pub use format::{FileFormat, LineEnding};
pub use highlight::{SyntaxKind, SyntaxSpan};
pub use position::{DocumentOffset, WindowOffset};
pub use save::SaveTask;
pub use search::{MAX_QUERY_BYTES, SearchCounts, SearchOptions, SearchStatus};
pub use session::{
    CaretPositionTask, IndexProgress, MarkdownSource, Navigation, SelectionTask, SelectionUnit,
    Session,
};
pub use transcode::TranscodeTask;
pub use viewport::{Row, View};
