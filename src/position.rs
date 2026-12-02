use std::{fmt, io};

/// 源文件中的物理字节位置，包含可能存在的文件头。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SourceOffset(pub u64);

/// 一个文档快照中的正文位置，零对应 BOM 后的首字节。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct DocumentOffset(pub u64);

/// 已解码视口中的 UTF-8 字节位置。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct WindowOffset(pub usize);

/// 在 I/O 接口中标记可等待的字符边界与可纠正的跳转目标，保留底层读盘错误的原始原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NavigationIssue {
    PendingGbBoundary(u64),
    InvalidByte(u64),
    InvalidLine(u64),
}

impl NavigationIssue {
    pub(crate) fn cause(error: &io::Error) -> Option<Self> {
        error.get_ref()?.downcast_ref().copied()
    }
}

impl fmt::Display for NavigationIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PendingGbBoundary(at) => write!(f, "正在等待字节 {at} 处的字符边界索引"),
            Self::InvalidByte(at) => write!(f, "字节位置 {at} 超出文档范围"),
            Self::InvalidLine(0) => f.write_str("行号从 1 开始"),
            Self::InvalidLine(line) => write!(f, "行号 {line} 超出文档范围"),
        }
    }
}

impl std::error::Error for NavigationIssue {}

impl From<NavigationIssue> for io::Error {
    fn from(issue: NavigationIssue) -> Self {
        let kind = match issue {
            NavigationIssue::PendingGbBoundary(_) => io::ErrorKind::WouldBlock,
            NavigationIssue::InvalidByte(_) | NavigationIssue::InvalidLine(_) => {
                io::ErrorKind::InvalidInput
            }
        };
        Self::new(kind, issue)
    }
}
