//! 按扩展字素选择标点，按 Unicode 标识符字符选择单词。块间不截断字素或标识符。
use super::{BLOCK, check_cancel};
use crate::{
    document::Document,
    encoding::unit_start,
    position::{DocumentOffset, WindowOffset},
    viewport::Row,
};
use std::{io, ops::Range, sync::atomic::AtomicBool};
use unicode_segmentation::{GraphemeCursor, GraphemeIncomplete, UnicodeSegmentation};

#[derive(PartialEq, Eq, Clone, Copy)]
enum Kind {
    Word,
    Space,
    Single,
}

impl Kind {
    fn includes_ascii(self, byte: u8) -> bool {
        match self {
            Self::Word => byte.is_ascii_alphanumeric() || byte == b'_',
            Self::Space => matches!(byte, b' ' | b'\t'),
            Self::Single => false,
        }
    }
}

fn kind(first: char) -> Kind {
    if regex_syntax::is_word_character(first) {
        Kind::Word
    } else if first == '\t'
        || (first.is_whitespace()
            && !first.is_control()
            && first != '\u{2028}'
            && first != '\u{2029}')
    {
        Kind::Space
    } else {
        Kind::Single
    }
}

/// 优先使用当前帧已解码的字素。选区伸向裁切边缘时交给完整快照确认。
pub(super) fn visible_range(row: &Row, byte: u64) -> Option<Range<u64>> {
    if byte < row.start || !row.invalid.is_empty() {
        return None;
    }
    let visible_end = row.document_offset(WindowOffset(row.text.len()))?.0;
    if byte >= visible_end {
        return None;
    }
    // 行首附近可能裁在字素中间，区域指示符等字符还依赖更远的前文。
    if row.continues_left && !row.text.is_ascii() {
        return None;
    }
    let mut clusters = row.text.grapheme_indices(true).peekable();
    while let Some((start, text)) = clusters.next() {
        let class = kind(text.chars().next()?);
        if class != Kind::Single {
            while clusters
                .next_if(|(_, text)| {
                    text.chars()
                        .next()
                        .is_some_and(|glyph| kind(glyph) == class)
                })
                .is_some()
            {}
        }
        let end = clusters.peek().map_or(row.text.len(), |(end, _)| *end);
        let end_byte = row.document_offset(WindowOffset(end))?.0;
        if byte < end_byte {
            if (start == 0 && row.continues_left) || (end == row.text.len() && row.continues_right)
            {
                return None;
            }
            return Some(row.document_offset(WindowOffset(start))?.0..end_byte);
        }
    }
    None
}

struct TextBlock {
    base: usize,
    text: String,
}

impl TextBlock {
    /// 两个邻块共用同一 UTF-8 边界。原始非法序列替换为相同字节数的控制字符，
    /// 使字素游标既能跨块读取，也能直接返回源字节区间。
    fn read(doc: &Document, index: usize, cancelled: &AtomicBool) -> io::Result<Self> {
        check_cancel(cancelled)?;
        let from = index * BLOCK;
        let to = (from + BLOCK).min(doc.len() as usize);
        let base = from.saturating_sub(3);
        let mut raw = doc.read(DocumentOffset(base as u64), to - base + 3)?;
        let start = unit_start(&raw, from - base);
        let end = unit_start(&raw, to - base);
        raw.truncate(end);
        raw.drain(..start);
        let mut rest = raw.as_mut_slice();
        while let Err(error) = std::str::from_utf8(rest) {
            rest = &mut rest[error.valid_up_to()..];
            let invalid = error.error_len().unwrap_or(rest.len());
            let marker = match invalid {
                1 => "\0",
                2 => "\u{0080}",
                3 => "\u{2060}",
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Unexpected length for an invalid UTF-8 sequence",
                    ));
                }
            };
            rest[..invalid].copy_from_slice(marker.as_bytes());
            rest = &mut rest[invalid..];
        }
        let text = String::from_utf8(raw)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        Ok(Self {
            base: base + start,
            text,
        })
    }

    fn end(&self) -> usize {
        self.base + self.text.len()
    }
}

struct Words<'a> {
    doc: &'a Document,
    cancelled: &'a AtomicBool,
    block: TextBlock,
}

#[derive(Clone, Copy)]
enum Step {
    Floor,
    Next,
    Previous,
}

impl Words<'_> {
    fn at(&mut self, byte: usize) -> io::Result<&TextBlock> {
        if !(self.block.base..self.block.end()).contains(&byte) {
            let index = byte / BLOCK;
            self.block = TextBlock::read(self.doc, index, self.cancelled)?;
            if byte >= self.block.end() {
                self.block = TextBlock::read(self.doc, index + 1, self.cancelled)?;
            }
        }
        Ok(&self.block)
    }

    fn kind_at(&mut self, byte: usize) -> io::Result<Kind> {
        let block = self.at(byte)?;
        let ch = block.text[byte - block.base..]
            .chars()
            .next()
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "Word boundary is outside the document",
                )
            })?;
        Ok(kind(ch))
    }

    /// 根据分段游标请求续读前一块、后一块或更早的上下文，区域旗帜和组合字符可跨越任意多块。
    fn step(&mut self, cursor: &mut GraphemeCursor, mut step: Step) -> io::Result<usize> {
        let offset = cursor.cur_cursor();
        let mut byte = match step {
            Step::Previous => offset.saturating_sub(1),
            _ => offset.min(self.doc.len() as usize - 1),
        };
        loop {
            let block = self.at(byte)?;
            let result = match step {
                Step::Floor => match cursor.is_boundary(&block.text, block.base) {
                    Ok(true) => return Ok(offset),
                    Ok(false) => {
                        step = Step::Previous;
                        byte = offset.saturating_sub(1);
                        continue;
                    }
                    Err(need) => Err(need),
                },
                Step::Next => cursor.next_boundary(&block.text, block.base),
                Step::Previous => cursor.prev_boundary(&block.text, block.base),
            };
            match result {
                Ok(position) => return Ok(position.unwrap_or(cursor.cur_cursor())),
                Err(GraphemeIncomplete::NextChunk) => byte = block.end(),
                Err(GraphemeIncomplete::PrevChunk) => byte = block.base - 1,
                Err(GraphemeIncomplete::PreContext(at)) => {
                    let prefix = self.at(at - 1)?;
                    cursor.provide_context(&prefix.text[..at - prefix.base], prefix.base);
                }
                Err(GraphemeIncomplete::InvalidOffset) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Word boundary does not match the decoded UTF-8 text",
                    ));
                }
            }
        }
    }
}

pub(super) fn range(doc: &Document, byte: u64, cancelled: &AtomicBool) -> io::Result<Range<u64>> {
    if byte == doc.len() {
        return Ok(byte..byte);
    }
    let len = usize::try_from(doc.len()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "The file is too large to locate grapheme boundaries",
        )
    })?;
    let byte = byte as usize;
    let mut words = Words {
        doc,
        cancelled,
        block: TextBlock::read(doc, byte / BLOCK, cancelled)?,
    };
    let block = words.at(byte)?;
    let aligned = block.base + block.text.floor_char_boundary(byte - block.base);
    let mut left = GraphemeCursor::new(aligned, len, true);
    let mut start = words.step(&mut left, Step::Floor)?;
    let class = words.kind_at(start)?;
    let mut right = GraphemeCursor::new(start, len, true);
    let mut end = words.step(&mut right, Step::Next)?;
    if class != Kind::Single {
        while start > 0 {
            // ASCII 标识符可能独占数 GiB。只在连续 ASCII 内部跳过字素，
            // 两端留给 Unicode 分段，以识别与块外字符结合的情形。
            let block = words.at(start - 1)?;
            let run = block.text.as_bytes()[..start - block.base]
                .iter()
                .rev()
                .take_while(|&&b| class.includes_ascii(b))
                .count();
            if run > 1 {
                start -= run - 1;
                left = GraphemeCursor::new(start, len, true);
            }
            let previous = words.step(&mut left, Step::Previous)?;
            if words.kind_at(previous)? != class {
                break;
            }
            start = previous;
        }
        while end < len && words.kind_at(end)? == class {
            let block = words.at(end)?;
            let run = block.text.as_bytes()[end - block.base..]
                .iter()
                .take_while(|&&b| class.includes_ascii(b))
                .count();
            if run > 1 {
                end += run - 1;
                right = GraphemeCursor::new(end, len, true);
            }
            end = words.step(&mut right, Step::Next)?;
        }
    }
    Ok(start as u64..end as u64)
}
