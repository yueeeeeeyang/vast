//! 自动换行只投影视口附近的原始字节。调整宽度重新分行，不改正文和物理行索引。

use super::{
    CHAR_CONTEXT, LINE_PROBE, MAX_COLUMNS, MAX_ROWS, Row, View, VisualRowCount, aligned,
    visible_row_count,
};
use crate::{
    document::PageCache,
    encoding::{self, TextEncoding, mapped::ChunkMap},
};
use std::{collections::VecDeque, io, ops::Range};
use unicode_segmentation::UnicodeSegmentation;

/// 前一块、当前块和后一块覆盖邻近双向滚动，远跳不会保留走过的所有行。
const CACHED_BLOCKS: usize = 3;
// 在巨型行的两侧寻找完整字素；极长的连续组合序列也不能触发无界回溯。
const GRAPHEME_CONTEXT_BYTES: u64 = 256;

#[derive(Default)]
pub(crate) struct WrappedLayout {
    columns: usize,
    blocks: VecDeque<Block>,
    total_rows: Option<VisualRowCount>,
}

#[derive(Clone, Copy)]
struct Boundary {
    byte: u64,
    continuation: bool,
}

struct Segment {
    content: Range<usize>,
    break_bytes: usize,
    column: u64,
    known_column: bool,
    continuation: bool,
}

struct Block {
    number: u64,
    start: u64,
    bytes: Vec<u8>,
    segments: Vec<Segment>,
    last: bool,
}

#[derive(Clone, Copy)]
struct Position {
    block: u64,
    row: usize,
}

/// 同一宽度的块边界与跳转历史无关，反向翻页可以直接重现相邻视觉行。
fn block_stride(encoding: TextEncoding, columns: usize) -> u64 {
    let row_bytes = columns * encoding.unit_bytes();
    (LINE_PROBE / row_bytes * row_bytes) as u64
}

/// 优先在邻近的物理行首换块。跨越整个探测范围的巨型行才使用独立的续行起点。
fn block_start(cache: &mut PageCache, nominal: u64, stride: u64) -> io::Result<Boundary> {
    if nominal == 0 {
        return Ok(Boundary {
            byte: 0,
            continuation: false,
        });
    }
    let at = aligned(cache, nominal)?;
    let encoding = cache.encoding();
    let after = cache.read(at, CHAR_CONTEXT)?;
    let line_break = encoding.break_width(&after, 0);
    if line_break > 0 {
        return Ok(Boundary {
            byte: at + line_break as u64,
            continuation: false,
        });
    }
    let base = encoding.align_unit(at.saturating_sub(stride / 2));
    let prefix = cache.read(base, (at - base) as usize)?;
    if let Some(index) = encoding.rfind_break(&prefix) {
        return Ok(Boundary {
            byte: base + (index + encoding.unit_bytes()) as u64,
            continuation: false,
        });
    }
    // 制表符之后的列相位必为零，选择该边界可精确延续原行的制表位。
    if let Some(index) = (0..prefix.len())
        .step_by(encoding.unit_bytes())
        .rev()
        .find(|&i| encoding.ascii(&prefix, i) == Some(b'\t'))
    {
        return Ok(Boundary {
            byte: base + (index + encoding.unit_bytes()) as u64,
            continuation: true,
        });
    }
    // 两个 ASCII 码元之间（CRLF 已在上面处理）必定是字素边界。
    let unit = encoding.unit_bytes();
    let byte = if encoding
        .ascii(&after, 0)
        .is_some_and(|byte| byte.is_ascii())
        && prefix
            .len()
            .checked_sub(unit)
            .and_then(|i| encoding.ascii(&prefix, i))
            .is_some_and(|byte| byte.is_ascii())
    {
        at
    } else {
        let left = aligned(cache, at.saturating_sub(GRAPHEME_CONTEXT_BYTES))?;
        let right = aligned(
            cache,
            at.saturating_add(GRAPHEME_CONTEXT_BYTES).min(cache.len()),
        )?;
        let context = cache.read(left, (right - left) as usize)?;
        let mut map = ChunkMap::default();
        let mut utf8 = Vec::new();
        map.decode(encoding, &context, &mut utf8, b'?');
        let text = std::str::from_utf8(&utf8).expect("转码器输出合法 UTF-8");
        text.grapheme_indices(true)
            .map(|(index, _)| left + map.source(index) as u64)
            .find(|&byte| byte >= at)
            .unwrap_or(at)
    };
    if byte != at {
        let after = cache.read(byte, CHAR_CONTEXT)?;
        let width = encoding.break_width(&after, 0);
        if width > 0 {
            return Ok(Boundary {
                byte: byte + width as u64,
                continuation: false,
            });
        }
    }
    Ok(Boundary {
        byte,
        continuation: true,
    })
}

/// 返回本段的 UTF-8 长度和显示格数。宽于整行的字素也只排一次，避免拆开组合符和表情。
fn segment_length(text: &str, columns: usize, column: u64) -> (usize, usize) {
    let mut used = 0;
    let mut cells = 0;
    let mut has_word = false;
    let mut word_break = None;
    let phase = (column % encoding::TAB_COLUMNS as u64) as usize;
    for cluster in text.graphemes(true) {
        if matches!(cluster, "\r\n" | "\r" | "\n") {
            break;
        }
        let mut width = 0;
        for glyph in cluster.chars() {
            width += encoding::display_columns_at(glyph, phase + cells + width);
        }
        let first = cluster.chars().next().expect("字素至少包含一个字符");
        let whitespace = first.is_whitespace();
        let wide = encoding::display_columns(first) > 1;
        if used > 0 && cells + width > columns {
            if !whitespace
                && !wide
                && let Some(boundary) = word_break
            {
                return boundary;
            }
            break;
        }
        used += cluster.len();
        cells += width;
        if whitespace {
            if has_word {
                word_break = Some((used, cells));
            }
        } else {
            has_word = true;
            if wide {
                word_break = Some((used, cells));
            }
        }
    }
    (used, cells)
}

impl Block {
    /// 只保存分段边界和原始编码；实际需要绘制的段才解码为带字节映射的 Row。
    fn read(cache: &mut PageCache, number: u64, columns: usize) -> io::Result<Self> {
        let encoding = cache.encoding();
        let stride = block_stride(encoding, columns);
        let start = block_start(cache, number * stride, stride)?;
        let last = number >= cache.len().saturating_sub(1) / stride;
        let end = if last {
            cache.len()
        } else {
            block_start(cache, (number + 1) * stride, stride)?.byte
        };
        let bytes = cache.read(start.byte, (end - start.byte) as usize)?;
        // 同一块只转码一次，字素排版后的起止位置始终映回源编码的字节。
        let mut map = ChunkMap::default();
        let mut utf8 = Vec::new();
        let raw_text = (encoding == TextEncoding::Utf8)
            .then(|| std::str::from_utf8(&bytes).ok())
            .flatten();
        let text = raw_text.unwrap_or_else(|| {
            map.decode(encoding, &bytes, &mut utf8, b'?');
            std::str::from_utf8(&utf8).expect("转码器输出合法 UTF-8")
        });
        let source = |at| {
            if raw_text.is_some() {
                at
            } else {
                map.source(at)
            }
        };
        let mut segments = Vec::new();
        let mut offset = 0;
        let mut column = 0;
        let mut continuation = start.continuation;
        let mut known_column = !continuation;
        while offset < text.len() || (last && !continuation) {
            let (used, cells) = segment_length(&text[offset..], columns, column);
            let end = offset + used;
            let tail = &text.as_bytes()[end..];
            let break_len = if tail.starts_with(b"\r\n") {
                2
            } else {
                usize::from(matches!(tail.first(), Some(b'\r' | b'\n')))
            };
            segments.push(Segment {
                content: source(offset)..source(end),
                break_bytes: source(end + break_len) - source(end),
                column,
                known_column,
                continuation,
            });
            if end == text.len() {
                break;
            }
            continuation = break_len == 0;
            if continuation {
                column += cells as u64;
            } else {
                column = 0;
                known_column = true;
            }
            offset = end + break_len;
        }
        Ok(Self {
            number,
            start: start.byte,
            bytes,
            segments,
            last,
        })
    }

    fn byte(&self, row: usize) -> u64 {
        self.start + self.segments[row].content.start as u64
    }

    fn row(&self, encoding: TextEncoding, index: usize, length: u64) -> Row {
        let segment = &self.segments[index];
        let start = self.byte(index);
        let bytes = &self.bytes[segment.content.clone()];
        let decoded = encoding.decode(bytes, start, segment.column);
        let end = start + bytes.len() as u64;
        let continues_right = segment.break_bytes == 0 && end < length;
        let width =
            (decoded.end_column - (segment.column % encoding::TAB_COLUMNS as u64) as usize) as u64;
        Row {
            start,
            text: decoded.text,
            right_preview: None,
            continues_left: segment.continuation,
            continues_right,
            width_columns: width,
            invalid: decoded.invalid,
            leading_clip: 0,
            wrap_continuation: Some(segment.continuation),
            first_display_column: segment.known_column.then_some(segment.column),
            origin: start,
            source_continues_left: segment.continuation,
            end: (!continues_right).then_some(end),
            measured_bytes: bytes.len(),
            measured_width: width,
            map: decoded.map,
            line_break_bytes: segment.break_bytes,
            edge_bytes: segment.break_bytes,
            edge_columns: usize::from(segment.break_bytes > 0),
        }
    }
}

impl WrappedLayout {
    /// 复用当前列宽下已排版的整块，避免在滚到末行时因屏幕样本变短而缩小滑块。
    fn visual_row_count(&mut self, length: u64) -> Option<VisualRowCount> {
        if let Some(count @ VisualRowCount::Exact(_)) = self.total_rows {
            return Some(count);
        }
        let rows: u64 = self
            .blocks
            .iter()
            .map(|block| block.segments.len() as u64)
            .sum();
        // 块编号从零开始且缓存中互不重复；包含末块且数量吻合就覆盖了全文。
        if self
            .blocks
            .iter()
            .any(|block| block.last && block.number + 1 == self.blocks.len() as u64)
        {
            self.total_rows = Some(VisualRowCount::Exact(rows));
        } else if self.total_rows.is_none() {
            // 以首批已排版块估算整篇，同一宽度下跨过疏密不同的段落也沿用这把比例尺。
            let bytes: u64 = self
                .blocks
                .iter()
                .map(|block| block.bytes.len() as u64)
                .sum();
            if bytes > 0 {
                self.total_rows = Some(VisualRowCount::Estimated(
                    length as f64 * (rows as f64 / bytes as f64),
                ));
            }
        }
        self.total_rows
    }

    fn block(&mut self, cache: &mut PageCache, number: u64) -> io::Result<&Block> {
        if let Some(index) = self.blocks.iter().position(|block| block.number == number) {
            return Ok(&self.blocks[index]);
        }
        let block = Block::read(cache, number, self.columns)?;
        if self.blocks.len() == CACHED_BLOCKS {
            self.blocks.pop_front();
        }
        self.blocks.push_back(block);
        Ok(self.blocks.back().expect("刚刚插入的换行块存在"))
    }

    fn locate(&mut self, cache: &mut PageCache, byte: u64) -> io::Result<Position> {
        let byte = aligned(cache, byte)?;
        let stride = block_stride(cache.encoding(), self.columns);
        let last = cache.len().saturating_sub(1) / stride;
        let mut number = (byte / stride).min(last);
        let mut block = self.block(cache, number)?;
        if byte < block.start {
            number -= 1;
            block = self.block(cache, number)?;
        } else if !block.last && byte >= block.start + block.bytes.len() as u64 {
            number += 1;
            block = self.block(cache, number)?;
        }
        let offset = (byte - block.start) as usize;
        let row = block
            .segments
            .partition_point(|segment| segment.content.start <= offset)
            .saturating_sub(1);
        Ok(Position { block: number, row })
    }

    /// 用块内视觉行下标跳过整页。触及首尾时钳制到实际存在的行。
    fn move_rows(
        &mut self,
        cache: &mut PageCache,
        mut pos: Position,
        mut delta: i32,
    ) -> io::Result<Position> {
        while delta != 0 {
            let block = self.block(cache, pos.block)?;
            if delta > 0 {
                let remaining = block.segments.len() - 1 - pos.row;
                let steps = remaining.min(delta as usize);
                pos.row += steps;
                delta -= steps as i32;
                if delta == 0 || block.last {
                    break;
                }
                pos = Position {
                    block: pos.block + 1,
                    row: 0,
                };
                delta -= 1;
            } else {
                let steps = pos.row.min(delta.unsigned_abs() as usize);
                pos.row -= steps;
                delta += steps as i32;
                if delta == 0 || pos.block == 0 {
                    break;
                }
                pos.block -= 1;
                pos.row = self.block(cache, pos.block)?.segments.len() - 1;
                delta += 1;
            }
        }
        Ok(pos)
    }

    /// 从包含目标字节的视觉行移动，按需将目标居中。超出单批滚动预算时向调用方报告错误。
    pub(crate) fn load(
        &mut self,
        cache: &mut PageCache,
        target: u64,
        row_delta: i32,
        rows: usize,
        columns: usize,
        centered: bool,
    ) -> io::Result<View> {
        if row_delta.unsigned_abs() > MAX_ROWS as u32 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "单次自动换行滚动行数超出上限",
            ));
        }
        let columns = columns.clamp(1, MAX_COLUMNS);
        if self.columns != columns {
            self.blocks.clear();
            self.columns = columns;
            self.total_rows = None;
        }
        let rows = visible_row_count(rows);
        let mut top = self.locate(cache, target)?;
        if centered {
            // 最后一行也能居中；目标下方的剩余行不足半屏时由上文补齐。
            let below = (rows.saturating_sub(1) / 2) as i32;
            let bottom = self.move_rows(cache, top, below)?;
            top = self.move_rows(cache, bottom, -(rows.saturating_sub(2) as i32))?;
        }
        top = self.move_rows(cache, top, row_delta)?;
        let encoding = cache.encoding();
        let length = cache.len();
        let anchor = self.block(cache, top.block)?.byte(top.row);
        let mut visible = Vec::with_capacity(rows);
        loop {
            let block = self.block(cache, top.block)?;
            let count = (rows - visible.len()).min(block.segments.len() - top.row);
            visible.extend((top.row..top.row + count).map(|row| block.row(encoding, row, length)));
            if visible.len() == rows || block.last {
                break;
            }
            top = Position {
                block: top.block + 1,
                row: 0,
            };
        }
        // 跨越缓存块数上限的首屏也可能容纳全文。换宽前可复用此次准确计数。
        if anchor == 0 && visible.last().is_some_and(|row| row.end == Some(length)) {
            self.total_rows = Some(VisualRowCount::Exact(visible.len() as u64));
        }
        Ok(View {
            anchor,
            word_wrap: true,
            first_line_number: (anchor == 0).then_some(1),
            estimated_first_line_number: None,
            rows: visible,
            horizontal_offset: 0,
            horizontal_max: 0,
            horizontal_pending: false,
            sampled_row_count: self.visual_row_count(length),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{document::Document, position::WindowOffset};
    use std::{
        io::{Seek, SeekFrom, Write},
        sync::Arc,
    };
    use tempfile::NamedTempFile;

    fn cache_for(bytes: &[u8], encoding: TextEncoding) -> (NamedTempFile, PageCache) {
        let mut file = NamedTempFile::new().unwrap();
        file.write_all(bytes).unwrap();
        let document = Document::open_with_encoding(file.path(), Some(encoding)).unwrap();
        (file, PageCache::new(Arc::new(document)))
    }

    #[test]
    fn wrapped_extent_counts_visual_rows_at_any_anchor_and_changes_with_width() {
        let (_file, mut cache) = cache_for(b"012345678901\n", TextEncoding::Utf8);
        let length = cache.len();
        let mut layout = WrappedLayout::default();
        for (columns, total) in [(3, 5), (6, 3), (12, 2)] {
            for anchor in [0, length - 1, length] {
                let view = layout
                    .load(&mut cache, anchor, 0, 1, columns, false)
                    .unwrap();
                assert_eq!(
                    view.visual_row_count(length),
                    Some(VisualRowCount::Exact(total))
                );
            }
        }
    }

    #[test]
    fn byte_scroll_only_reaches_the_end_on_the_final_wrapped_segment() {
        let (_file, mut cache) = cache_for(b"abcdefghijkl", TextEncoding::Utf8);
        let length = cache.len();
        let mut layout = WrappedLayout::default();
        for (target, expected) in [(0, 0), (5, 4), (length, length)] {
            let view = layout.load(&mut cache, target, 0, 10, 4, false).unwrap();
            assert_eq!(view.vertical_byte_offset(length), expected);
        }
    }

    #[test]
    fn large_wrapped_document_uses_block_density_even_at_the_last_row() {
        let stride = block_stride(TextEncoding::Utf8, 32);
        let mut bytes = vec![b'a'; stride as usize * 8];
        // 末块每字节都是独立的一行，滚到此处不能把新的局部密度当作全文密度。
        bytes[stride as usize * 7..].fill(b'\n');
        let (_file, mut cache) = cache_for(&bytes, TextEncoding::Utf8);
        let mut layout = WrappedLayout::default();
        let length = cache.len();
        for anchor in [0, length] {
            let view = layout.load(&mut cache, anchor, 0, 3, 32, false).unwrap();
            assert_eq!(
                view.visual_row_count(length),
                Some(VisualRowCount::Estimated((length / 32) as f64))
            );
        }
    }

    #[test]
    fn wrapped_full_screen_count_survives_block_eviction_and_tail_scrolling() {
        let columns = 2048;
        let bytes = vec![b'a'; block_stride(TextEncoding::Utf8, columns) as usize * 5];
        let (_file, mut cache) = cache_for(&bytes, TextEncoding::Utf8);
        let length = cache.len();
        let mut layout = WrappedLayout::default();
        for anchor in [0, length] {
            let view = layout
                .load(&mut cache, anchor, 0, 200, columns, false)
                .unwrap();
            assert_eq!(
                view.visual_row_count(length),
                Some(VisualRowCount::Exact(160))
            );
        }
    }

    #[test]
    fn words_wrap_without_losing_spaces_empty_lines_or_source_coordinates() {
        let source = b"a bb cccc\r\n\r\n1234567\n";
        let (_file, mut cache) = cache_for(source, TextEncoding::Utf8);
        let mut layout = WrappedLayout::default();
        let view = layout.load(&mut cache, 0, 0, 20, 5, false).unwrap();
        let labels: Vec<_> = view.rows.iter().map(|row| row.text.as_str()).collect();
        assert_eq!(labels, ["a bb ", "cccc", "", "12345", "67", ""]);
        assert_eq!(view.rows[0].next_line_start(), None);
        assert_eq!(view.rows[1].next_line_start(), Some(11));
        assert_eq!(view.rows[1].first_display_column(), Some(5));
        assert_eq!(view.rows[1].document_offset(WindowOffset(3)).unwrap().0, 8);
        let numbers: Vec<_> = (0..labels.len())
            .map(|i| view.logical_line_offset(i))
            .collect();
        assert_eq!(numbers, [0, 0, 1, 2, 2, 3]);
        assert!(view.rows[0].wraps_to_next());
        assert!(view.rows[1].is_wrap_continuation());
        assert!(!view.rows[1].wraps_to_next());
        assert_eq!(view.rows[0].right_preview, None);
        // 改变宽度后折行处随实际窗口变化，逻辑行号和文件字节起点仍一致。
        let narrow = layout.load(&mut cache, 8, 0, 3, 3, false).unwrap();
        assert!(narrow.rows[0].visible_document_range().contains(&8));
        assert!(narrow.rows[0].is_wrap_continuation());
        let wide = layout.load(&mut cache, 8, 0, 3, 20, false).unwrap();
        assert_eq!(wide.anchor, 0);
        assert_eq!(wide.rows[0].text.as_bytes(), &source[..9]);
    }

    #[test]
    fn every_encoding_preserves_wide_glyphs_tabs_and_crlf_when_paging_both_ways() {
        for encoding in [
            TextEncoding::Utf8,
            TextEncoding::Utf16Le,
            TextEncoding::Utf16Be,
            TextEncoding::Gbk,
            TextEncoding::Gb18030,
        ] {
            let mut bytes = Vec::new();
            encoding
                .try_encode_into("ab中\tX文Z\r\n\n尾", &mut bytes)
                .unwrap();
            let (_file, mut cache) = cache_for(&bytes, encoding);
            let mut layout = WrappedLayout::default();
            let view = layout.load(&mut cache, 0, 0, 20, 3, false).unwrap();
            let mut recovered = Vec::new();
            for (index, row) in view.rows.iter().enumerate() {
                let source_end = row.document_offset(WindowOffset(row.text.len())).unwrap().0;
                let next = row.next_line_start().unwrap_or(source_end);
                recovered.extend_from_slice(&bytes[row.start as usize..next as usize]);
                let back = layout.load(&mut cache, next, -1, 1, 3, false).unwrap();
                if index + 1 < view.rows.len() {
                    assert_eq!(back.anchor, row.start, "{encoding:?}");
                    assert_eq!(view.rows[index + 1].start, next);
                }
            }
            assert_eq!(recovered, bytes);
            assert_eq!(view.rows[0].text, "ab");
            assert_eq!(view.rows[1].text, "中");
            assert_eq!(view.rows[2].text, "    ");
            assert_eq!(view.rows[2].first_display_column(), Some(4));
        }
    }

    #[test]
    fn far_navigation_and_narrow_reflow_keep_reads_bounded_and_boundaries_reproducible() {
        let mut file = NamedTempFile::new().unwrap();
        crate::test_support::mark_sparse(file.as_file());
        let target = (150u64 << 30) + 307;
        file.seek(SeekFrom::Start(target)).unwrap();
        file.write_all("中MARK".as_bytes()).unwrap();
        file.as_file().set_len(target + 100_000).unwrap();
        let doc = Arc::new(Document::open(file.path()).unwrap());
        let mut cache = PageCache::new(doc.clone());
        let mut layout = WrappedLayout::default();
        let view = layout
            .load(&mut cache, target + 1, 0, 5, 79, false)
            .unwrap();
        assert!(view.rows[0].text.contains("中"));
        assert!(view.rows[0].is_wrap_continuation());
        let shifted = layout
            .load(&mut cache, view.anchor, 500, 5, 79, false)
            .unwrap();
        let mut fresh = PageCache::new(doc);
        let back = WrappedLayout::default()
            .load(&mut fresh, shifted.anchor, -500, 5, 79, false)
            .unwrap();
        assert_eq!(back.anchor, view.anchor);
        assert_eq!(back.rows[0].text, view.rows[0].text);
        assert!(cache.bytes_read() < 1024 * 1024);
        assert!(fresh.bytes_read() < 1024 * 1024);
    }

    #[test]
    fn visual_and_read_boundaries_keep_whole_graphemes_together() {
        let clusters = ["e\u{301}\u{301}\u{301}", "🇨🇳", "👩‍💻"];
        for cluster in clusters {
            let columns = 1;
            let seam = block_stride(TextEncoding::Utf8, columns) as usize;
            let text = format!("{}{cluster}X", "a".repeat(seam - 1));
            let (_file, mut cache) = cache_for(text.as_bytes(), TextEncoding::Utf8);
            let view = WrappedLayout::default()
                .load(&mut cache, seam as u64, 0, 2, columns, false)
                .unwrap();
            assert_eq!(view.rows[0].text, cluster);
            assert_eq!(view.rows[1].text, "X");
        }
    }

    #[test]
    fn a_far_jump_can_recover_tab_phase_from_the_previous_tab() {
        let columns = 9;
        let seam = block_stride(TextEncoding::Utf8, columns) as usize;
        let mut bytes = vec![b'x'; seam - 13];
        bytes.extend_from_slice(b"\t01234567890123\tEND");
        let (_file, mut cache) = cache_for(&bytes, TextEncoding::Utf8);
        let tab = (bytes.len() - 4) as u64;
        let view = WrappedLayout::default()
            .load(&mut cache, tab, 0, 1, columns, false)
            .unwrap();
        let row = &view.rows[0];
        let at = row
            .window_offset(crate::position::DocumentOffset(tab))
            .unwrap();
        assert!(row.text[at.0..].starts_with("  "));
        assert!(!row.text[at.0..].starts_with("   "));
    }

    #[test]
    fn malformed_bytes_combining_marks_and_overwide_glyphs_advance_at_one_column() {
        let source = [
            "中e".as_bytes(),
            "\u{301}".repeat(2500).as_bytes(),
            b"\xff\r\n",
        ]
        .concat();
        let (_file, mut cache) = cache_for(&source, TextEncoding::Utf8);
        let mut layout = WrappedLayout::default();
        let mut next = 0;
        let mut invalid = Vec::new();
        while next < source.len() as u64 {
            let view = layout.load(&mut cache, next, 0, 30, 1, false).unwrap();
            assert_eq!(view.anchor, next);
            for row in &view.rows {
                assert_eq!(row.start, next);
                let end = row.document_offset(WindowOffset(row.text.len())).unwrap().0;
                next = row.next_line_start().unwrap_or(end);
                invalid.extend_from_slice(&row.invalid);
            }
            assert!(next > view.anchor);
        }
        assert_eq!(invalid.len(), 1);
        assert_eq!(
            invalid[0],
            (source.len() - 3) as u64..(source.len() - 2) as u64
        );
        assert_eq!(
            layout
                .load(&mut cache, 0, i32::MAX, 1, 1, false)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
    }
}
