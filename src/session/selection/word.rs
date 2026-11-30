//! 按扩展字素选择标点，按 Unicode 标识符字符选择单词。块间不截断字素或标识符。
use super::{BLOCK, check_cancel};
use crate::{
    document::Document,
    encoding::{TextEncoding, mapped::ChunkMap},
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
    index: usize,
    base: usize,
    source: Range<usize>,
    map: Option<ChunkMap>,
    text: String,
}

impl TextBlock {
    /// 两个邻块共用同一 UTF-8 边界。原始非法序列替换为相同字节数的控制字符，
    /// 使字素游标既能跨块读取，也能直接返回源字节区间。
    fn read(doc: &Document, index: usize, cancelled: &AtomicBool) -> io::Result<Self> {
        check_cancel(cancelled)?;
        let encoding = doc.encoding();
        let from = index * BLOCK;
        let to = (from + BLOCK).min(doc.len() as usize);
        let base = if encoding.is_gb() {
            doc.scalar_start_cancellable(from as u64, || check_cancel(cancelled).is_ok())? as usize
        } else {
            encoding.align_unit(from.saturating_sub(4) as u64) as usize
        };
        let mut raw = doc.read(DocumentOffset(base as u64), to - base + 4)?;
        let start = encoding.unit_start(&raw, from - base);
        let end = encoding.unit_start(&raw, to - base);
        let source = base + start..base + end;
        if encoding != TextEncoding::Utf8 {
            let mut map = ChunkMap::default();
            let mut utf8 = Vec::new();
            map.decode(encoding, &raw[start..end], &mut utf8, 0);
            // 远跳时仅知道当前块前后的相对 UTF-8 长度。真实文件端点放置控制字符，
            // 使字素游标在那里取得确定的边界，同时跨块仍按完整 Unicode 规则读取。
            if source.start == 0 {
                utf8.insert(0, 0);
            }
            if source.end == doc.len() as usize {
                utf8.push(0);
            }
            let text = String::from_utf8(utf8)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            return Ok(Self {
                index,
                base: 0,
                text,
                map: Some(map),
                source,
            });
        }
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
            index,
            base: source.start,
            text,
            map: None,
            source,
        })
    }

    fn source_at(&self, offset: usize) -> usize {
        let local = offset - self.base;
        self.source.start
            + self.map.as_ref().map_or(local, |map| {
                map.source(local.saturating_sub(usize::from(self.source.start == 0)))
            })
    }

    fn floor(&self, byte: usize) -> usize {
        let delta = byte - self.source.start;
        let local = self.map.as_ref().map_or_else(
            || self.text.floor_char_boundary(delta),
            |map| {
                let ceil = map.ceil(delta);
                let prefix = usize::from(self.source.start == 0);
                if map.source(ceil) == delta {
                    prefix + ceil
                } else {
                    self.text.floor_char_boundary(prefix + ceil - 1)
                }
            },
        );
        self.base + local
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
    /// 相邻源块的 UTF-8 起点由前一块的实际长度确定，分段游标能在两个方向请求前后文。
    fn at(&mut self, byte: usize) -> io::Result<&TextBlock> {
        if self.block.map.is_none() && !(self.block.base..self.block.end()).contains(&byte) {
            let index = byte / BLOCK;
            self.block = TextBlock::read(self.doc, index, self.cancelled)?;
            if byte >= self.block.end() && self.block.source.end < self.doc.len() as usize {
                self.block = TextBlock::read(self.doc, index + 1, self.cancelled)?;
            }
        }
        while byte < self.block.base {
            let index = self.block.index.checked_sub(1).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Grapheme context precedes the document",
                )
            })?;
            let mut previous = TextBlock::read(self.doc, index, self.cancelled)?;
            previous.base = self.block.base - previous.text.len();
            self.block = previous;
        }
        while byte >= self.block.end() && self.block.source.end < self.doc.len() as usize {
            let mut next = TextBlock::read(self.doc, self.block.index + 1, self.cancelled)?;
            next.base = self.block.end();
            self.block = next;
        }
        Ok(&self.block)
    }

    fn source_at(&mut self, virtual_offset: usize) -> io::Result<usize> {
        Ok(self.at(virtual_offset)?.source_at(virtual_offset))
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
            _ => offset,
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
    let mut block = TextBlock::read(doc, byte / BLOCK, cancelled)?;
    if byte >= block.source.end {
        block = TextBlock::read(doc, block.index + 1, cancelled)?;
    }
    let virtual_len = if block.map.is_some() {
        // GB 的单字节欧元符号占三个 UTF-8 字节，按最大膨胀率留出双向分段坐标。
        let scale = if doc.encoding().is_gb() { 3 } else { 2 };
        let limit = len
            .checked_mul(scale)
            .and_then(|n| n.checked_add(3))
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "The file is too large to locate grapheme boundaries",
                )
            })?;
        block.base = block.source.start * scale + 1;
        limit
    } else {
        len
    };
    let aligned = block.floor(byte);
    let mut words = Words {
        doc,
        cancelled,
        block,
    };
    let mut left = GraphemeCursor::new(aligned, virtual_len, true);
    let mut start = words.step(&mut left, Step::Floor)?;
    let class = words.kind_at(start)?;
    let mut right = GraphemeCursor::new(start, virtual_len, true);
    let mut end = words.step(&mut right, Step::Next)?;
    let mut source_start = words.source_at(start)?;
    if class != Kind::Single {
        // 向左查找很长的标识符后，右边界应从原块继续，避免再次转码已遍历的前缀。
        let right_index = words.at(end)?.index;
        let right_base = words.block.base;
        while source_start > 0 {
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
                left = GraphemeCursor::new(start, virtual_len, true);
            }
            let previous = words.step(&mut left, Step::Previous)?;
            if words.kind_at(previous)? != class {
                break;
            }
            start = previous;
            source_start = words.source_at(start)?;
        }
        // ASCII 快跳也可能直接抵达另一个类别，其剩余一字素之前即为选区起点。
        source_start = words.source_at(start)?;
        if words.block.index != right_index {
            words.block = TextBlock::read(doc, right_index, cancelled)?;
            words.block.base = right_base;
        }
        while words.source_at(end)? < len && words.kind_at(end)? == class {
            let block = words.at(end)?;
            let run = block.text.as_bytes()[end - block.base..]
                .iter()
                .take_while(|&&b| class.includes_ascii(b))
                .count();
            if run > 1 {
                end += run - 1;
                right = GraphemeCursor::new(end, virtual_len, true);
            }
            end = words.step(&mut right, Step::Next)?;
        }
    }
    Ok(source_start as u64..words.source_at(end)? as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::EditSnapshot;

    #[test]
    fn malformed_utf16_remains_a_single_selectable_source_unit() {
        use std::io::Write;
        for encoding in [TextEncoding::Utf16Le, TextEncoding::Utf16Be] {
            let mut file = tempfile::NamedTempFile::new().unwrap();
            file.write_all(encoding.bom()).unwrap();
            for unit in [65u16, 0xd802, 66] {
                let bytes = if encoding == TextEncoding::Utf16Le {
                    unit.to_le_bytes()
                } else {
                    unit.to_be_bytes()
                };
                file.write_all(&bytes).unwrap();
            }
            file.write_all(&[10]).unwrap();
            let doc = Document::open(file.path()).unwrap();
            for (byte, expected) in [(1, 0..2), (2, 2..4), (3, 2..4), (4, 4..6), (6, 6..7)] {
                assert_eq!(
                    range(&doc, byte, &AtomicBool::new(false)).unwrap(),
                    expected
                );
            }
        }
    }

    #[test]
    fn gb_word_selection_crosses_ambiguous_block_edges_and_keeps_alias_lengths() {
        use std::io::Write;
        for encoding in [TextEncoding::Gbk, TextEncoding::Gb18030] {
            let mut bytes = vec![b'!'];
            bytes.extend([0x81, b'A'].repeat(BLOCK));
            let end = bytes.len() as u64;
            bytes.extend_from_slice(b"\x80\xa2\xe3");
            if encoding == TextEncoding::Gb18030 {
                bytes.extend_from_slice(b"\x94\x39\xda\x33");
            }
            let mut file = tempfile::NamedTempFile::new().unwrap();
            file.write_all(&bytes).unwrap();
            let document = Document::open_with_encoding(file.path(), Some(encoding)).unwrap();
            for (at, expected) in [
                (BLOCK as u64, 1..end),
                (end, end..end + 1),
                (end + 2, end + 1..end + 3),
            ] {
                assert_eq!(
                    range(&document, at, &AtomicBool::new(false)).unwrap(),
                    expected
                );
            }
            if encoding == TextEncoding::Gb18030 {
                assert_eq!(
                    range(&document, end + 5, &AtomicBool::new(false)).unwrap(),
                    end + 3..end + 7
                );
            }
        }
    }

    #[test]
    fn utf16_selection_uses_grapheme_context_across_blocks_in_both_directions() {
        let prefixes = [
            // 长区域指示符序列的奇偶性决定末尾两个标量是否同属一个旗帜。
            ("🇨".repeat(BLOCK / 2 + 1), "🇳", "🇺🇸"),
            // ZWJ 后的目标表情与块外的基字符属于同一字素。
            (format!("!👩{}", "\u{301}".repeat(BLOCK)), "\u{200d}👦", "!"),
            // 长标识符由开头字母和跨块的组合字符组成。
            (format!("A{}", "\u{301}".repeat(BLOCK)), "中", "!"),
            (String::new(), "𠮷", "abc"),
            ("甲".into(), "\r", "\n"),
        ];
        for encoding in [TextEncoding::Utf16Le, TextEncoding::Utf16Be] {
            for (prefix, middle, suffix) in &prefixes {
                let text = format!("{prefix}{middle}{suffix}");
                let doc = Document::Edited(EditSnapshot::new(&text, encoding, true));
                let pos = encoding.try_encoded_len(prefix).unwrap();
                let mut bounds = Vec::new();
                let mut at = 0u64;
                for group in text.graphemes(true) {
                    let class = kind(group.chars().next().unwrap());
                    let end = at + encoding.try_encoded_len(group).unwrap();
                    if class != Kind::Single
                        && bounds.last().is_some_and(|(prev, _)| *prev == class)
                    {
                        let (_, range): &mut (Kind, Range<u64>) = bounds.last_mut().unwrap();
                        range.end = end;
                    } else {
                        bounds.push((class, at..end));
                    }
                    at = end;
                }
                let (_, expected) = bounds
                    .iter()
                    .find(|(_, range)| range.contains(&pos))
                    .unwrap();
                for inside in [pos, pos + 1] {
                    assert_eq!(
                        range(&doc, inside, &AtomicBool::new(false)).unwrap(),
                        *expected
                    );
                }
            }
        }
    }
}
