//! UTF-8 只在视口附近解码。显示替换字符和展开制表符时保留到原始字节的映射。

use crate::position::{DocumentOffset, WindowOffset};
use std::{io, ops::Range};
use unicode_width::UnicodeWidthChar;

const TAB_COLUMNS: usize = 4;

/// 识别最多四个文件头字节，返回 UTF-8 正文的起点，已知其他编码返回错误。
pub(crate) fn utf8_header_len(prefix: &[u8]) -> io::Result<usize> {
    for (signature, encoding) in [
        (&[0xff, 0xfe, 0, 0][..], "UTF-32LE"),
        (&[0, 0, 0xfe, 0xff][..], "UTF-32BE"),
        (&[0xff, 0xfe][..], "UTF-16LE"),
        (&[0xfe, 0xff][..], "UTF-16BE"),
    ] {
        if prefix.starts_with(signature) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Unsupported encoding: {encoding}. Open a UTF-8 file."),
            ));
        }
    }
    Ok(if prefix.starts_with(&[0xef, 0xbb, 0xbf]) {
        3
    } else {
        0
    })
}

/// 返回当前位置换行符占用的字节数；调用方须为块末尾的 CR 提供后继字节。
pub(crate) fn break_width(bytes: &[u8], at: usize) -> usize {
    match bytes.get(at) {
        Some(b'\r') => 1 + usize::from(bytes.get(at + 1) == Some(&b'\n')),
        Some(b'\n') => 1,
        _ => 0,
    }
}

struct Unit {
    glyph: char,
    bytes: usize,
    invalid: bool,
}

/// 一个无效序列只占一个显示单元。调用方须读入最多三个后继字节以区分断页和非法输入。
fn first_unit(bytes: &[u8]) -> Unit {
    let first = bytes[0];
    let expected = match first {
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => 1,
    };
    if first.is_ascii() {
        return Unit {
            glyph: char::from(first),
            bytes: 1,
            invalid: false,
        };
    }
    let prefix = &bytes[..expected.min(bytes.len())];
    match std::str::from_utf8(prefix) {
        Ok(scalar) => Unit {
            glyph: scalar.chars().next().expect("非空的单个字符"),
            bytes: expected,
            invalid: false,
        },
        Err(error) => Unit {
            glyph: '�',
            bytes: error.error_len().unwrap_or(prefix.len()),
            invalid: true,
        },
    }
}

/// 把可能位于多字节序列内部的位置退到其起点；独立非法字节仍可定位。
pub(crate) fn unit_start(bytes: &[u8], at: usize) -> usize {
    if at >= bytes.len() || bytes[at] & 0xc0 != 0x80 {
        return at;
    }
    for begin in (at.saturating_sub(3)..at).rev() {
        if bytes[begin] & 0xc0 != 0x80 {
            return if begin + first_unit(&bytes[begin..]).bytes > at {
                begin
            } else {
                at
            };
        }
    }
    at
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

/// 从已知列位置测量有限字节。到达目标列所在的字形时保留其完整边界。
pub(crate) fn measure(bytes: &[u8], byte_budget: usize, column: u64, target: u64) -> (usize, u64) {
    let prefix = &bytes[..byte_budget.min(bytes.len())];
    if prefix.is_ascii() && !prefix.contains(&b'\t') {
        let used = target.saturating_sub(column).min(prefix.len() as u64) as usize;
        return (used, column + used as u64);
    }
    let mut at = 0;
    let mut cells = column;
    while at < bytes.len().min(byte_budget) && cells < target {
        let unit = first_unit(&bytes[at..]);
        let width = display_columns_at(unit.glyph, (cells % TAB_COLUMNS as u64) as usize) as u64;
        if cells.saturating_add(width) > target {
            break;
        }
        cells = cells.saturating_add(width);
        at += unit.bytes;
    }
    (at, cells)
}

/// 列预算同时约束零宽字符的数量，防止大量组合符绕开可见区的排版上限。
pub(crate) fn prefix_length(bytes: &[u8], columns: usize) -> usize {
    prefix_at(bytes, columns, 0)
}

pub(crate) fn prefix_at(bytes: &[u8], columns: usize, column: u64) -> usize {
    let phase = (column % TAB_COLUMNS as u64) as usize;
    let mut used = 0;
    let mut cells = 0;
    for _ in 0..columns.saturating_mul(2).max(1) {
        if used == bytes.len() || matches!(bytes[used], b'\r' | b'\n') {
            break;
        }
        let unit = first_unit(&bytes[used..]);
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
pub(crate) fn suffix_start(bytes: &[u8], end: usize, columns: usize) -> usize {
    let mut start = end;
    let mut cells = 0;
    for _ in 0..columns.saturating_mul(2).max(1) {
        if start == 0 || matches!(bytes[start - 1], b'\r' | b'\n') {
            break;
        }
        let prev = unit_start(bytes, start - 1);
        let unit = first_unit(&bytes[prev..]);
        let width = display_columns_at(unit.glyph, 0);
        if start < end && cells + width > columns {
            break;
        }
        cells += width;
        start = prev;
    }
    start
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

/// 取右边缘字形及其源字节数和列宽。可见行尾的换行统一用一格背景表示。
pub(crate) fn preview_glyph(
    bytes: &[u8],
    column: usize,
    line_break_bytes: usize,
) -> (Option<char>, usize, usize) {
    if bytes.is_empty() {
        return (None, line_break_bytes, usize::from(line_break_bytes > 0));
    }
    let unit = first_unit(bytes);
    (
        Some(display_glyph(unit.glyph)),
        unit.bytes,
        display_columns_at(unit.glyph, column),
    )
}

/// 解码一段具有完整边界的行片段，并为替换字形、控制字符和制表符保留坐标。
pub(crate) fn decode(bytes: &[u8], start: u64, column: u64) -> Decoded {
    let mut decoded = Decoded {
        text: String::with_capacity(bytes.len()),
        invalid: Vec::new(),
        map: OffsetMap::default(),
        end_column: (column % TAB_COLUMNS as u64) as usize,
    };
    let mut at = 0;
    while at < bytes.len() {
        let unit = first_unit(&bytes[at..]);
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
        if decoded.text.len() - display != unit.bytes {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_headers_and_rejects_foreign_boms() {
        assert_eq!(utf8_header_len(b"").unwrap(), 0);
        assert_eq!(utf8_header_len(b"\xef\xbb\xbfA").unwrap(), 3);
        for signature in [
            &b"\xff\xfe"[..],
            b"\xfe\xff",
            b"\x00\x00\xfe\xff",
            b"\xff\xfe\x00\x00",
        ] {
            assert_eq!(
                utf8_header_len(signature).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
    }

    #[test]
    fn maps_tabs_replacements_and_multibyte_text() {
        let line = decode(b"A\t\xff\xe4\xb8\xad", 99, 0);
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
        }
    }

    #[test]
    fn snaps_only_inside_one_utf8_unit() {
        let text = b"A\xf0\x9f\x98\x80\xff\x80\xe2\x82.";
        for (at, expected) in [(2, 1), (4, 1), (5, 5), (6, 6), (8, 7), (9, 9), (10, 10)] {
            assert_eq!(unit_start(text, at), expected);
        }
    }
}
