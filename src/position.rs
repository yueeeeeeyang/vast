/// 源文件中的物理字节位置，包含可能存在的文件头。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SourceOffset(pub u64);

/// 一个文档快照中的正文位置，零对应 BOM 后的首字节。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct DocumentOffset(pub u64);

/// 已解码视口中的 UTF-8 字节位置。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct WindowOffset(pub usize);
