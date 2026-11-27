//! 文件头和当前正文的格式。只读文件从行索引已读的块中归纳，编辑快照保留精确计数。

/// 当前正文中实际出现的行尾；空文件和单行无换行文件均为 None。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineEnding {
    None,
    Lf,
    CrLf,
    Cr,
    Mixed,
}

impl LineEnding {
    /// 以三个位分别保留独立 LF、CRLF 和独立 CR，多个块可直接取并集。
    pub(crate) fn mask(lf: bool, crlf: bool, cr: bool) -> u8 {
        u8::from(lf) | (u8::from(crlf) << 1) | (u8::from(cr) << 2)
    }

    pub(crate) fn from_mask(mask: u8) -> Self {
        match mask & 0b111 {
            0 => Self::None,
            1 => Self::Lf,
            2 => Self::CrLf,
            4 => Self::Cr,
            _ => Self::Mixed,
        }
    }
}

/// 读取器始终按 UTF-8 解码。complete 之前，换行及非法字节信息仅覆盖已经检查的内容。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileFormat {
    pub has_utf8_bom: bool,
    pub has_invalid_utf8: bool,
    pub line_ending: LineEnding,
    pub complete: bool,
}
