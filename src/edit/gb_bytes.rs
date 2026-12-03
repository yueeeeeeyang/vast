//! GB 编码存在同一字符的不同原始写法。编辑版本共享原始字节块，只编码新插入的文本。
use std::{
    io::{self, Write},
    ops::Range,
    sync::Arc,
};

use crate::TextEncoding;

// 块内偏移可放入 u16。稀疏标量索引将单次定位限制在一个短区间内。
const BLOCK_BYTES: usize = 32 * 1024;
const STRIDE: usize = 128;

struct Block {
    bytes: Box<[u8]>,
    chars: usize,
    checkpoints: Box<[u16]>,
}

#[derive(Clone)]
struct Entry {
    end: usize,
    chars_end: usize,
    block: Arc<Block>,
}

#[derive(Clone, Default)]
pub(super) struct GbBytes(Arc<[Entry]>);

impl Block {
    /// 输入已严格验证，也可从原文标量边界处开始。只在完整字符后切块。
    fn from_prefix(bytes: &[u8], target: usize, encoding: TextEncoding) -> Self {
        let mut end = target;
        let mut chars = target;
        let mut checkpoints = Vec::new();
        if !bytes[..target].is_ascii() {
            end = 0;
            chars = 0;
            while end < target {
                if chars.is_multiple_of(STRIDE) {
                    checkpoints.push(end as u16);
                }
                end += encoding.gb_unit_len(&bytes[end..]);
                chars += 1;
            }
        }
        Self {
            bytes: bytes[..end].into(),
            chars,
            checkpoints: checkpoints.into_boxed_slice(),
        }
    }

    fn char_at(&self, offset: usize, encoding: TextEncoding) -> usize {
        if self.bytes.len() == self.chars {
            return offset;
        }
        let group = self
            .checkpoints
            .partition_point(|&byte| usize::from(byte) <= offset)
            - 1;
        let mut byte = usize::from(self.checkpoints[group]);
        let mut index = group * STRIDE;
        while byte < offset {
            let next = byte + encoding.gb_unit_len(&self.bytes[byte..]);
            if next > offset {
                break;
            }
            byte = next;
            index += 1;
        }
        index
    }

    fn byte_at(&self, index: usize, encoding: TextEncoding) -> usize {
        if self.bytes.len() == self.chars {
            return index;
        }
        let mut byte = usize::from(self.checkpoints[index / STRIDE]);
        for _ in 0..index % STRIDE {
            byte += encoding.gb_unit_len(&self.bytes[byte..]);
        }
        byte
    }
}

/// 每个版本仅复制块目录及编辑两端的块。均分新块并合并短块，连续编辑不会累积碎片。
impl GbBytes {
    pub(super) fn new(bytes: &[u8], encoding: TextEncoding) -> Self {
        let mut entries = Vec::new();
        Self::append_bytes(&mut entries, bytes, encoding);
        Self(entries.into())
    }

    fn push(entries: &mut Vec<Entry>, block: Arc<Block>) {
        let (start, chars_start) = entries
            .last()
            .map_or((0, 0), |last| (last.end, last.chars_end));
        entries.push(Entry {
            end: start + block.bytes.len(),
            chars_end: chars_start + block.chars,
            block,
        });
    }

    fn append_bytes(entries: &mut Vec<Entry>, mut bytes: &[u8], encoding: TextEncoding) {
        while !bytes.is_empty() {
            let groups = bytes.len().div_ceil(BLOCK_BYTES);
            let target = bytes.len().div_ceil(groups);
            let block = Arc::new(Block::from_prefix(bytes, target, encoding));
            bytes = &bytes[block.bytes.len()..];
            Self::push(entries, block);
        }
    }

    pub(super) fn len(&self) -> usize {
        self.0.last().map_or(0, |entry| entry.end)
    }

    fn block_at(&self, at: usize) -> usize {
        self.0.partition_point(|entry| entry.end <= at)
    }

    fn start(&self, index: usize) -> usize {
        index.checked_sub(1).map_or(0, |i| self.0[i].end)
    }

    pub(super) fn char_at(&self, at: usize, encoding: TextEncoding) -> usize {
        let index = self.block_at(at);
        let Some(entry) = self.0.get(index) else {
            return self.0.last().map_or(0, |last| last.chars_end);
        };
        entry.chars_end - entry.block.chars + entry.block.char_at(at - self.start(index), encoding)
    }

    pub(super) fn byte_at(&self, index: usize, encoding: TextEncoding) -> usize {
        let slot = self.0.partition_point(|entry| entry.chars_end <= index);
        let Some(entry) = self.0.get(slot) else {
            return self.len();
        };
        let first_char = entry.chars_end - entry.block.chars;
        self.start(slot) + entry.block.byte_at(index - first_char, encoding)
    }

    pub(super) fn replace(
        &self,
        range: Range<usize>,
        inserted: &[u8],
        encoding: TextEncoding,
    ) -> Self {
        if self.0.is_empty() {
            return Self::new(inserted, encoding);
        }
        let mut first = self.block_at(range.start).min(self.0.len() - 1);
        let mut end = (self.block_at(range.end) + 1).min(self.0.len());
        let rebuilt = self.start(end) - self.start(first) - range.len() + inserted.len();
        if rebuilt < BLOCK_BYTES / 2 {
            if end < self.0.len() {
                end += 1
            } else {
                first = first.saturating_sub(1)
            }
        }
        let mut edges =
            Vec::with_capacity(self.start(end) - self.start(first) - range.len() + inserted.len());
        self.append_range(self.start(first)..range.start, &mut edges);
        edges.extend_from_slice(inserted);
        self.append_range(range.end..self.start(end), &mut edges);
        let mut entries = self.0[..first].to_vec();
        Self::append_bytes(&mut entries, &edges, encoding);
        for entry in &self.0[end..] {
            Self::push(&mut entries, entry.block.clone());
        }
        Self(entries.into())
    }

    fn slices(&self, range: Range<usize>) -> impl Iterator<Item = &[u8]> {
        let first = self.block_at(range.start);
        self.0[first..]
            .iter()
            .map(|entry| (entry.end - entry.block.bytes.len(), entry))
            .take_while(move |(start, _)| *start < range.end)
            .map(move |(start, entry)| {
                &entry.block.bytes
                    [range.start.saturating_sub(start)..range.end.min(entry.end) - start]
            })
    }

    pub(super) fn append_range(&self, range: Range<usize>, output: &mut Vec<u8>) {
        for part in self.slices(range) {
            output.extend_from_slice(part);
        }
    }

    pub(super) fn read(&self, start: usize, mut output: &mut [u8]) {
        for part in self.slices(start..start + output.len()) {
            let (target, rest) = output.split_at_mut(part.len());
            target.copy_from_slice(part);
            output = rest;
        }
    }

    pub(super) fn write_to(&self, writer: &mut impl Write) -> io::Result<()> {
        for entry in self.0.iter() {
            writer.write_all(&entry.block.bytes)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variable_width_blocks_retain_byte_coordinates_across_replacements() {
        let encoding = TextEncoding::Gb18030;
        let pattern = [
            b"\x80".as_slice(),
            b"\xa2\xe3",
            b"x",
            b"\x94\x39\xb0\x38",
            b"\xd6\xd0",
        ];
        let mut chars: Vec<_> = pattern.repeat(20_000);
        let original = chars.concat();
        let old = GbBytes::new(&original, encoding);
        let mut current = old.clone();
        for (start, removed, added) in [
            (0, 0, 6),
            (32_767, 0, 3),
            (50_000, 27_900, 10),
            (100, 1, 0),
            (72_117, 0, 1),
        ] {
            let byte = chars[..start].iter().map(|unit| unit.len()).sum::<usize>();
            let width = chars[start..start + removed]
                .iter()
                .map(|unit| unit.len())
                .sum::<usize>();
            let replacement = pattern.repeat(added);
            current = current.replace(byte..byte + width, &replacement.concat(), encoding);
            chars.splice(start..start + removed, replacement);
            let expected = chars.concat();
            assert_eq!(current.len(), expected.len());
            let mut read = vec![0; current.len()];
            current.read(0, &mut read);
            assert_eq!(read, expected);
            let mut byte = 0;
            for (index, unit) in chars.iter().enumerate() {
                if index % 127 == 0 || (start..=start + added).contains(&index) {
                    assert_eq!(current.byte_at(index, encoding), byte);
                    for inside in byte..byte + unit.len() {
                        assert_eq!(current.char_at(inside, encoding), index);
                    }
                }
                byte += unit.len();
            }
            assert_eq!(current.byte_at(chars.len(), encoding), byte);
            assert_eq!(current.char_at(byte, encoding), chars.len());
        }
        let mut unchanged = Vec::new();
        old.write_to(&mut unchanged).unwrap();
        assert_eq!(unchanged, original);
        let empty = current.replace(0..current.len(), &[], encoding);
        assert_eq!(empty.len(), 0);
        assert_eq!(empty.replace(0..0, &original, encoding).len(), old.len());
    }
}
