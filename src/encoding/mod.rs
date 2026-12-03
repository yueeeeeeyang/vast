//! 视口按活动编码在锚点附近解码。显示替换字符和展开制表符时保留到原始字节的映射。

pub(crate) mod detect;
mod encode;
mod gb;
pub(crate) mod mapped;
mod utf16;
mod utf8;

use crate::position::{DocumentOffset, WindowOffset};
use memchr::memchr2_iter;
use std::{io, ops::Range};
use unicode_width::UnicodeWidthChar;

pub(crate) const INDENT: &str = "    ";
pub(crate) const TAB_COLUMNS: usize = INDENT.len();

/// 正文使用的编码；BOM 是否存在由文件格式另行保存。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TextEncoding {
    #[default]
    Utf8,
    Utf16Le,
    Utf16Be,
    Gbk,
    Gb18030,
}

/// 识别文件头；无签名时返回空，重叠的 UTF-32 文件头优先报告错误。
pub(crate) fn detect_bom(prefix: &[u8]) -> io::Result<Option<TextEncoding>> {
    for (signature, name) in [
        (&[0xff, 0xfe, 0, 0][..], "UTF-32LE"),
        (&[0, 0, 0xfe, 0xff], "UTF-32BE"),
    ] {
        if prefix.starts_with(signature) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Unsupported encoding: {name}"),
            ));
        }
    }
    for encoding in [
        TextEncoding::Utf8,
        TextEncoding::Utf16Le,
        TextEncoding::Utf16Be,
    ] {
        if prefix.starts_with(encoding.bom()) {
            return Ok(Some(encoding));
        }
    }
    Ok(None)
}

pub(crate) struct Unit {
    pub(crate) glyph: char,
    pub(crate) bytes: usize,
    pub(crate) invalid: bool,
}

impl TextEncoding {
    /// 文件状态和错误文案共用的编码名称。
    pub fn name(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Utf16Le => "UTF-16LE",
            Self::Utf16Be => "UTF-16BE",
            Self::Gbk => "GBK",
            Self::Gb18030 => "GB18030",
        }
    }

    /// GB 编码的字符长度不固定，随机读取时须从已确认的边界解码。
    pub fn is_gb(self) -> bool {
        matches!(self, Self::Gbk | Self::Gb18030)
    }

    /// CR、LF 各占一个编码单元，UTF-16 的读取起点须按此宽度对齐。
    pub(crate) fn unit_bytes(self) -> usize {
        match self {
            Self::Utf8 | Self::Gbk | Self::Gb18030 => 1,
            _ => 2,
        }
    }

    /// 在随机读取的局部缓冲区前补齐码元，避免把奇数位置当作 UTF-16 双字节起点。
    pub(crate) fn align_unit(self, offset: u64) -> u64 {
        offset - offset % self.unit_bytes() as u64
    }

    /// 从字符边界读取一个标量或一个无效序列；块尾须提供后继字节，文件末尾允许截断。
    pub(crate) fn first_unit(self, bytes: &[u8]) -> Unit {
        match self {
            Self::Utf8 => utf8::first_unit(bytes),
            Self::Gbk | Self::Gb18030 => self.gb_unit(bytes),
            Self::Utf16Le | Self::Utf16Be => self.utf16_unit(bytes),
        }
    }

    /// 单元对齐的切片中，将指向字符内部的位置退至开头，文档末尾仍保留为可定位位置。
    pub(crate) fn unit_start(self, bytes: &[u8], at: usize) -> usize {
        match self {
            Self::Utf8 => utf8::unit_start(bytes, at),
            Self::Gbk | Self::Gb18030 => self.gb_start(bytes, at),
            Self::Utf16Le | Self::Utf16Be => self.utf16_start(bytes, at),
        }
    }

    /// 枚举单元对齐区间内的 CR 和 LF。只对候选字节校验端序和另一半，普通长行可直接跳过。
    pub(crate) fn breaks(self, bytes: &[u8]) -> impl DoubleEndedIterator<Item = usize> + '_ {
        memchr2_iter(b'\r', b'\n', bytes).filter_map(move |at| match self {
            Self::Utf8 | Self::Gbk | Self::Gb18030 => Some(at),
            Self::Utf16Le if at % 2 == 0 && bytes.get(at + 1) == Some(&0) => Some(at),
            Self::Utf16Be if at % 2 == 1 && bytes[at - 1] == 0 => Some(at - 1),
            _ => None,
        })
    }

    pub(crate) fn find_break(self, bytes: &[u8]) -> Option<usize> {
        self.breaks(bytes).next()
    }
    pub(crate) fn rfind_break(self, bytes: &[u8]) -> Option<usize> {
        self.breaks(bytes).next_back()
    }

    /// 识别给定位置的 ASCII 码元。于 UTF-16 截断处返回空。
    pub(crate) fn ascii(self, bytes: &[u8], at: usize) -> Option<u8> {
        match self {
            Self::Utf8 | Self::Gbk | Self::Gb18030 => bytes.get(at).copied(),
            Self::Utf16Le if bytes.get(at + 1) == Some(&0) => Some(bytes[at]),
            Self::Utf16Be if bytes.get(at) == Some(&0) => bytes.get(at + 1).copied(),
            _ => None,
        }
    }

    /// 返回当前位置的换行字节数，块末尾的 CR 需要后继码元以判断 CRLF。
    pub(crate) fn break_width(self, bytes: &[u8], at: usize) -> usize {
        let size = self.unit_bytes();
        match self.ascii(bytes, at) {
            Some(b'\n') => size,
            Some(b'\r') if self.ascii(bytes, at + size) == Some(b'\n') => 2 * size,
            Some(b'\r') => size,
            _ => 0,
        }
    }

    /// 验证首尾已对齐的完整原文字节，索引线程使用此方法记录非法输入。
    pub(crate) fn is_valid(self, bytes: &[u8]) -> bool {
        match self {
            Self::Utf8 => std::str::from_utf8(bytes).is_ok(),
            Self::Gbk | Self::Gb18030 => self.valid_gb(bytes),
            Self::Utf16Le | Self::Utf16Be => self.valid_utf16(bytes),
        }
    }

    /// 顺序枚举从边界开始的一段完整字符，保留每个字符的原始字节宽度。
    pub(crate) fn units(self, mut bytes: &[u8]) -> impl Iterator<Item = Unit> {
        std::iter::from_fn(move || {
            if bytes.is_empty() {
                return None;
            }
            let unit = self.first_unit(bytes);
            bytes = &bytes[unit.bytes..];
            Some(unit)
        })
    }
}

/// 返回已展开制表符的显示字符宽度，供视口裁切、横向定位和正文绘制共用。
pub fn display_columns(glyph: char) -> usize {
    if glyph.is_control() {
        1
    } else {
        glyph.width().unwrap_or(1)
    }
}

/// 从给定显示列起测量原字符，光标与视口使用相同的制表位。
pub fn display_columns_at(glyph: char, column: usize) -> usize {
    if glyph == '\t' {
        TAB_COLUMNS - column % TAB_COLUMNS
    } else {
        display_columns(glyph)
    }
}

impl TextEncoding {
    /// 从已知列位置测量有限字节。到达目标列所在的字形时保留其完整边界。
    pub(crate) fn measure(
        self,
        bytes: &[u8],
        byte_budget: usize,
        column: u64,
        target: u64,
    ) -> (usize, u64) {
        let prefix = &bytes[..byte_budget.min(bytes.len())];
        if self.unit_bytes() == 1 && prefix.is_ascii() && !prefix.contains(&b'\t') {
            let used = target.saturating_sub(column).min(prefix.len() as u64) as usize;
            return (used, column + used as u64);
        }
        let mut at = 0;
        let mut cells = column;
        while at < bytes.len().min(byte_budget) && cells < target {
            let unit = self.first_unit(&bytes[at..]);
            let width =
                display_columns_at(unit.glyph, (cells % TAB_COLUMNS as u64) as usize) as u64;
            if cells.saturating_add(width) > target {
                break;
            }
            cells = cells.saturating_add(width);
            at += unit.bytes;
        }
        (at, cells)
    }

    /// 列预算同时约束零宽字符的数量，防止大量组合符绕开可见区的排版上限。
    pub(crate) fn prefix_length(self, bytes: &[u8], columns: usize) -> usize {
        self.prefix_at(bytes, columns, 0)
    }

    pub(crate) fn prefix_at(self, bytes: &[u8], columns: usize, column: u64) -> usize {
        let phase = (column % TAB_COLUMNS as u64) as usize;
        let mut used = 0;
        let mut cells = 0;
        for _ in 0..columns.saturating_mul(2).max(1) {
            if used == bytes.len() || self.break_width(bytes, used) > 0 {
                break;
            }
            let unit = self.first_unit(&bytes[used..]);
            let width = display_columns_at(unit.glyph, phase + cells);
            if used > 0 && cells + width > columns {
                break;
            }
            used += unit.bytes;
            cells += width;
        }
        used
    }

    /// 向左取不超过预算的相邻片段，定位不依赖整行长度。
    pub(crate) fn suffix_start(self, bytes: &[u8], end: usize, columns: usize) -> usize {
        if self.is_gb() {
            return self.gb_suffix_start(bytes, end, columns);
        }
        let mut start = end;
        let mut cells = 0;
        for _ in 0..columns.saturating_mul(2).max(1) {
            if start == 0 {
                break;
            }
            let prev = self.unit_start(bytes, start - 1);
            if self.break_width(bytes, prev) > 0 {
                break;
            }
            let unit = self.first_unit(&bytes[prev..]);
            let width = display_columns_at(unit.glyph, 0);
            if start < end && cells + width > columns {
                break;
            }
            cells += width;
            start = prev;
        }
        start
    }
}

/// 只记录编码长度或可命中边界发生变化的显示单元，其余字节保持线性映射。
#[derive(Debug, Clone)]
struct Remapped {
    display: Range<usize>,
    document: Range<u64>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct OffsetMap(Vec<Remapped>);

impl OffsetMap {
    /// 将正文中的字符边界映回显示字符串。制表符和替换字符按整个显示单元处理。
    pub(crate) fn window_offset(
        &self,
        start: u64,
        text: &str,
        at: DocumentOffset,
    ) -> Option<WindowOffset> {
        let seen = self
            .0
            .partition_point(|change| change.document.start < at.0);
        let (source, display) = seen.checked_sub(1).map_or((start, 0), |index| {
            let change = &self.0[index];
            (change.document.end, change.display.end)
        });
        let delta = usize::try_from(at.0.checked_sub(source)?).ok()?;
        let offset = display.checked_add(delta)?;
        text.is_char_boundary(offset)
            .then_some(WindowOffset(offset))
    }

    /// 屏幕文本的 UTF-8 边界映回正文；制表符展开后的内部位置不能作为文本边界。
    pub(crate) fn document_offset(
        &self,
        start: u64,
        text: &str,
        at: WindowOffset,
    ) -> Option<DocumentOffset> {
        if !text.is_char_boundary(at.0) {
            return None;
        }
        let seen = self.0.partition_point(|change| change.display.start < at.0);
        if let Some(change) = seen.checked_sub(1).map(|n| &self.0[n]) {
            if at.0 < change.display.end {
                return None;
            }
            return Some(DocumentOffset(
                change.document.end + (at.0 - change.display.end) as u64,
            ));
        }
        Some(DocumentOffset(start + at.0 as u64))
    }
}

pub(crate) struct Decoded {
    pub(crate) text: String,
    pub(crate) invalid: Vec<Range<u64>>,
    pub(crate) map: OffsetMap,
    /// 从最近的制表位算起，供紧跟片段的预览字符沿用同一制表位。
    pub(crate) end_column: usize,
}

/// 将控制字符变成可见符号，制表符填充所需列数由解码器计算。
fn display_glyph(glyph: char) -> char {
    match glyph {
        '\t' => ' ',
        c @ '\0'..='\u{1f}' => {
            char::from_u32(0x2400 + u32::from(c)).expect("控制图形位于有效码位范围内")
        }
        '\u{7f}' => '␡',
        c => c,
    }
}

impl TextEncoding {
    /// 取右边缘字形及其源字节数和列宽。可见行尾的换行统一用一格背景表示。
    pub(crate) fn preview_glyph(
        self,
        bytes: &[u8],
        column: usize,
        line_break_bytes: usize,
    ) -> (Option<char>, usize, usize) {
        if bytes.is_empty() {
            return (None, line_break_bytes, usize::from(line_break_bytes > 0));
        }
        let unit = self.first_unit(bytes);
        (
            Some(display_glyph(unit.glyph)),
            unit.bytes,
            display_columns_at(unit.glyph, column),
        )
    }

    /// 解码一段具有完整边界的行片段，并为替换字形、控制字符和制表符保留坐标。
    pub(crate) fn decode(self, bytes: &[u8], start: u64, column: u64) -> Decoded {
        let mut decoded = Decoded {
            text: String::with_capacity(bytes.len()),
            invalid: Vec::new(),
            map: OffsetMap::default(),
            end_column: (column % TAB_COLUMNS as u64) as usize,
        };
        let mut at = 0;
        while at < bytes.len() {
            let unit = self.first_unit(&bytes[at..]);
            let display = decoded.text.len();
            let width = display_columns_at(unit.glyph, decoded.end_column);
            if unit.glyph == '\t' {
                decoded.text.extend(std::iter::repeat_n(' ', width));
            } else {
                decoded.text.push(display_glyph(unit.glyph));
            }
            let document = start + at as u64..start + (at + unit.bytes) as u64;
            if unit.invalid {
                decoded.invalid.push(document.clone());
            }
            if decoded.text.len() - display != unit.bytes || (unit.glyph == '\t' && width > 1) {
                decoded.map.0.push(Remapped {
                    display: display..decoded.text.len(),
                    document,
                });
            }
            decoded.end_column += width;
            at += unit.bytes;
        }
        decoded
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_headers_and_rejects_foreign_boms() {
        assert_eq!(detect_bom(b"").unwrap(), None);
        for (header, encoding) in [
            (b"\xef\xbb\xbfA".as_slice(), TextEncoding::Utf8),
            (b"\xff\xfe", TextEncoding::Utf16Le),
            (b"\xfe\xff", TextEncoding::Utf16Be),
        ] {
            assert_eq!(detect_bom(header).unwrap(), Some(encoding));
        }
        for header in [b"\x00\x00\xfe\xff", b"\xff\xfe\x00\x00"] {
            assert_eq!(
                detect_bom(header).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
    }

    #[test]
    fn maps_tabs_replacements_and_multibyte_text() {
        let line = TextEncoding::Utf8.decode(b"A\t\xff\xe4\xb8\xad", 99, 0);
        assert_eq!(line.text, "A   �中");
        assert_eq!(line.invalid, vec![101..102]);
        for (pos, expected) in [
            (1, Some(100)),
            (2, None),
            (4, Some(101)),
            (5, None),
            (7, Some(102)),
            (10, Some(105)),
            (11, None),
        ] {
            assert_eq!(
                line.map
                    .document_offset(99, &line.text, WindowOffset(pos))
                    .map(|p| p.0),
                expected
            );
            if let Some(byte) = expected {
                assert_eq!(
                    line.map.window_offset(99, &line.text, DocumentOffset(byte)),
                    Some(WindowOffset(pos))
                );
            }
        }
        for byte in [98, 103, 104, 106, u64::MAX] {
            assert_eq!(
                line.map.window_offset(99, &line.text, DocumentOffset(byte)),
                None
            );
        }
    }

    #[test]
    fn utf16_maps_tabs_pairs_and_malformed_tail_to_original_bytes() {
        for encoding in [TextEncoding::Utf16Le, TextEncoding::Utf16Be] {
            let mut bytes: Vec<u8> = "xx\t上🌊"
                .encode_utf16()
                .chain([0xd800, 0xdcff, 0xdc01, 0xd912])
                .flat_map(|word| {
                    if encoding == TextEncoding::Utf16Le {
                        word.to_le_bytes()
                    } else {
                        word.to_be_bytes()
                    }
                })
                .collect();
            bytes.push(0xe2);
            let decoded = encoding.decode(&bytes, 100, 0);
            assert!(decoded.text.starts_with("xx  上🌊"));
            // 宽度恰好为 2 的制表符，其展开长度恰好等于 UTF-16 字节数，内部仍不可命中。
            for (screen, raw) in [
                (0, 100),
                (1, 102),
                (2, 104),
                (4, 106),
                (7, 108),
                (11, 112),
                (15, 116),
                (18, 118),
                (21, 120),
                (24, 121),
            ] {
                assert_eq!(
                    decoded
                        .map
                        .window_offset(100, &decoded.text, DocumentOffset(raw)),
                    Some(WindowOffset(screen))
                );
                assert_eq!(
                    decoded
                        .map
                        .document_offset(100, &decoded.text, WindowOffset(screen)),
                    Some(DocumentOffset(raw))
                );
            }
            assert_eq!(
                decoded
                    .map
                    .document_offset(100, &decoded.text, WindowOffset(3)),
                None
            );
            assert_eq!(
                decoded
                    .map
                    .window_offset(100, &decoded.text, DocumentOffset(105)),
                None
            );
            assert_eq!(decoded.invalid, [116..118, 118..120, 120..121]);
            for offset in 8..12 {
                assert_eq!(encoding.unit_start(&bytes, offset), 8);
            }
            assert!(!encoding.is_valid(&bytes));
            assert!(encoding.is_valid(&bytes[..16]));
        }
    }

    #[test]
    fn snaps_only_inside_one_utf8_unit() {
        let text = b"A\xf0\x9f\x98\x80\xff\x80\xe2\x82.";
        for (at, expected) in [(2, 1), (4, 1), (5, 5), (6, 6), (8, 7), (9, 9), (10, 10)] {
            assert_eq!(TextEncoding::Utf8.unit_start(text, at), expected);
        }
    }
}
