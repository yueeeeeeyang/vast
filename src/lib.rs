//! Vast 的只读文档会话。桌面端和集成测试通过同一个入口访问快照。
mod document;
mod encoding;
mod line_index;
mod position;
mod search;
mod session;
mod storage;
mod viewport;

pub use encoding::display_columns;
pub use position::{DocumentOffset, WindowOffset};
pub use search::{SearchCounts, SearchOptions, SearchStatus};
pub use session::{IndexProgress, Navigation, Session};
pub use viewport::{Row, View};
