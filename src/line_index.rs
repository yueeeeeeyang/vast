use std::io;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use memchr::memchr_iter;

use crate::document::Document;
use crate::encoding::TextEncoding;
use crate::format::{FileFormat, LineEnding};
use crate::position::DocumentOffset;

const BLOCK_BYTES: usize = 1024 * 1024;
const INVALID_ENCODING: u8 = 1 << 3;
const FORMAT_COMPLETE: u8 = 1 << 4;

/// 每块只保留一个累计换行数，内存增长与文件块数成正比。
#[derive(Default)]
pub(crate) struct LineIndex {
    cumulative_breaks: Mutex<Vec<u64>>,
    scanned_bytes: AtomicU64,
    total_lines: OnceLock<u64>,
    format_flags: AtomicU8,
}

impl LineIndex {
    /// 以同一次原子读取返回已验证的格式，轮询状态栏不会等待磁盘或索引锁。
    pub(crate) fn file_format(&self, encoding: TextEncoding, has_bom: bool) -> FileFormat {
        let flags = self.format_flags.load(Ordering::Acquire);
        FileFormat {
            encoding,
            has_bom,
            has_invalid_encoding: flags & INVALID_ENCODING != 0,
            line_ending: LineEnding::from_mask(flags),
            complete: flags & FORMAT_COMPLETE != 0,
        }
    }

    /// 创建编辑快照或解码视口时已经发现非法字节，可直接将结果交给只读会话。
    pub(crate) fn mark_invalid_encoding(&self) {
        self.format_flags
            .fetch_or(INVALID_ENCODING, Ordering::Release);
    }

    /// 在打开时确定行号所需的十进制位数。读取失败通过会话的打开错误上报。
    pub(crate) fn initial_line_number_digits(&self, document: &Document) -> io::Result<u32> {
        let length = document.len();
        let max_lines = if length <= BLOCK_BYTES as u64 {
            self.scan_next(document)?;
            self.prefixes()?.last().copied().unwrap_or(0) + 1
        } else {
            // 每个换行至少占一个码元，末尾换行还会产生空行。该上界可直接为大文件定宽。
            (length / document.encoding().unit_bytes() as u64).saturating_add(1)
        };
        Ok(max_lines.ilog10() + 1)
    }

    /// 返回已发布摘要的连续字节数，可直接用于界面进度。
    pub(crate) fn scanned(&self) -> u64 {
        self.scanned_bytes.load(Ordering::Acquire)
    }

    /// 文件末尾确认后发布准确的总行数，读取此值无需锁住后台索引。
    pub(crate) fn line_count(&self) -> Option<u64> {
        self.total_lines.get().copied()
    }

    /// 按已索引前缀的换行密度估算锚点行号。冷启动时可借用首屏或当前视口的完整行距，
    /// 全程只读内存。没有可用换行样本时返回空，锁损坏时向会话报告错误。
    pub(crate) fn estimate_line_number(
        &self,
        anchor: u64,
        local_sample: Option<(u64, u64)>,
    ) -> io::Result<Option<u64>> {
        let prefix = self.prefixes()?;
        let scanned = self.scanned();
        let breaks = prefix.last().copied().unwrap_or(0);
        let sample = if scanned > 0 && breaks > 0 {
            Some((scanned, breaks))
        } else {
            local_sample
        };
        let (base, known) = if anchor >= scanned {
            (scanned, breaks)
        } else {
            (0, 0)
        };
        Ok(sample
            .filter(|&(bytes, lines)| lines > 0 && lines <= bytes)
            .map(|(bytes, lines)| {
                // 使用整型乘除，避免数百 GiB 的偏移相乘溢出或因浮点舍入多出一行。
                let unknown = u128::from(anchor - base) * u128::from(lines) / u128::from(bytes);
                (known + unknown as u64).saturating_add(1)
            }))
    }

    /// 短时借用已发布的前缀计数，状态损坏时向会话报告错误。
    fn prefixes(&self) -> io::Result<MutexGuard<'_, Vec<u64>>> {
        self.cumulative_breaks
            .lock()
            .map_err(|_| io::Error::other("The line index is unavailable"))
    }

    /// 扫描当前文档的下一块，读盘失败不推进进度，到达文件末尾后重复调用有效。
    pub(crate) fn scan_next(&self, document: &Document) -> io::Result<()> {
        let start = self.scanned();
        if start >= document.len() {
            if document.len() == 0 {
                self.total_lines.get_or_init(|| 1);
                self.format_flags
                    .fetch_or(FORMAT_COMPLETE, Ordering::Release);
            }
            return Ok(());
        }
        let block = IndexBlock::read(document, start)?;
        let (count, mut flags) = block.break_summary();
        let validate = self.format_flags.load(Ordering::Relaxed) & INVALID_ENCODING == 0;
        let invalid = if let Document::Source {
            encoding,
            boundaries,
            ..
        } = document
            && encoding.is_gb()
        {
            // 本块可能切在连续汉字中间。前块记录的解码状态与本块正常读取的字节一起复用。
            let (_, floor) = boundaries.nearest(start)?;
            let first = block.from - (start - floor) as usize;
            let text = &block.bytes[first..];
            let end = boundaries.index_chunk(*encoding, text, floor, start + block.len as u64)?;
            validate && !encoding.is_valid(&text[..end])
        } else {
            validate && !block.is_valid()
        };
        if invalid {
            flags |= INVALID_ENCODING;
        }

        // 读盘和计数均在锁外，只有发布摘要时会与跳行查询短暂竞争。
        let mut prefixes = self.prefixes()?;
        if self.scanned() == start {
            let total = prefixes.last().copied().unwrap_or(0) + count;
            prefixes.push(total);
            let end = start + block.len as u64;
            if end == document.len() {
                self.total_lines.get_or_init(|| total + 1);
                flags |= FORMAT_COMPLETE;
            }
            self.format_flags.fetch_or(flags, Ordering::Release);
            self.scanned_bytes.store(end, Ordering::Release);
        }
        Ok(())
    }

    /// 将从 1 开始的行号转为逻辑字节位置。待扫描返回空值，非法或越界行号返回错误。
    pub(crate) fn locate(&self, document: &Document, line: u64) -> io::Result<Option<u64>> {
        if let Document::Edited(snapshot) = document {
            return snapshot.line_start(line).map(Some);
        }
        let preceding_breaks = line.checked_sub(1).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "Line numbers start at 1")
        })?;
        if preceding_breaks == 0 {
            return Ok(Some(0));
        }

        let (block_index, ordinal) = {
            let prefixes = self.prefixes()?;
            let index = prefixes.partition_point(|&total| total < preceding_breaks);
            if index == prefixes.len() {
                return if self.scanned() == document.len() {
                    Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "Line number is outside the document",
                    ))
                } else {
                    Ok(None)
                };
            }
            let prior = index.checked_sub(1).map_or(0, |before| prefixes[before]);
            (index, (preceding_breaks - prior - 1) as usize)
        };

        let start = block_index as u64 * BLOCK_BYTES as u64;
        let block = IndexBlock::read(document, start)?;
        let end = block.break_ends().nth(ordinal).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "The file contents no longer match the line index",
            )
        })?;
        Ok(Some(start + end as u64))
    }

    /// 给出锚点所属的一基逻辑行。未确立前缀时返回空值，越界或读取失败返回错误。
    /// 上一次已知的字节位置与行号可充当检查点，使相邻滚动只计数实际跨过的文本。
    pub(crate) fn line_number_at(
        &self,
        document: &Document,
        anchor: u64,
        previous: Option<(u64, u64)>,
    ) -> io::Result<Option<u64>> {
        if let Document::Edited(snapshot) = document {
            return snapshot.line_number(anchor).map(Some);
        }
        if anchor > document.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Line position is outside the document",
            ));
        }
        let block = (anchor / BLOCK_BYTES as u64) as usize;
        let start = anchor - anchor % BLOCK_BYTES as u64;
        let end = start.saturating_add(BLOCK_BYTES as u64).min(document.len());
        let (left, right) = {
            let prefixes = self.prefixes()?;
            let left_line = if block == 0 {
                Some(1)
            } else {
                prefixes.get(block - 1).map(|n| n + 1)
            };
            (
                left_line.map(|n| (start, n)),
                prefixes.get(block).map(|n| (end, n + 1)),
            )
        };
        if let (Some((_, first)), Some((_, last))) = (left, right)
            && first == last
        {
            return Ok(Some(first));
        }
        let nearest = [left, right, previous]
            .into_iter()
            .flatten()
            .min_by_key(|(at, _)| at.abs_diff(anchor));
        let Some((at, line)) = nearest.filter(|(at, _)| at.abs_diff(anchor) <= BLOCK_BYTES as u64)
        else {
            return Ok(None);
        };
        if at == anchor {
            return Ok(Some(line));
        }
        let (from, to) = (at.min(anchor), at.max(anchor));
        let (breaks, _) =
            IndexBlock::read_range(document, from, (to - from) as usize)?.break_summary();
        let number = if at < anchor {
            line.checked_add(breaks)
        } else {
            line.checked_sub(breaks)
        };
        number.filter(|&n| n > 0).map(Some).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "The line breaks no longer match the line index",
            )
        })
    }

    /// 从锚点所在逻辑行移动到相对行首，读至多两个索引块。前缀未扫完返回空值。
    /// 越过文档首尾时停在首行或末行；超出正文的输入锚点返回错误。
    pub(crate) fn move_lines(
        &self,
        document: &Document,
        anchor: u64,
        delta: i32,
    ) -> io::Result<Option<u64>> {
        let Some(current) = self.line_number_at(document, anchor, None)? else {
            return Ok(None);
        };
        if let Document::Edited(snapshot) = document {
            let number = current
                .saturating_add_signed(i64::from(delta))
                .clamp(1, snapshot.line_count());
            return snapshot.line_start(number).map(Some);
        }
        let (known_last, complete) = {
            let prefixes = self.prefixes()?;
            (
                prefixes.last().copied().unwrap_or(0) + 1,
                self.scanned() == document.len(),
            )
        };
        let target = current.saturating_add_signed(i64::from(delta)).max(1);
        if target > known_last && !complete {
            return Ok(None);
        }
        self.locate(document, target.min(known_last))
    }
}

struct IndexBlock {
    encoding: TextEncoding,
    bytes: Vec<u8>,
    from: usize,
    len: usize,
}

impl IndexBlock {
    /// 跨块 CRLF 归属 LF 完成的块，多字节字符归属其最后一个字节所在块。
    fn read(document: &Document, start: u64) -> io::Result<Self> {
        Self::read_range(document, start, BLOCK_BYTES)
    }

    /// 向两侧借一个标量的上下文并对齐首个码元，确保局部查询能识别跨块的代理对与换行。
    fn read_range(document: &Document, start: u64, maximum: usize) -> io::Result<Self> {
        let remaining = document.len().checked_sub(start).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "The line index points past the end of the document",
            )
        })?;
        let len = remaining.min(maximum as u64) as usize;
        let encoding = document.encoding();
        let base = encoding.align_unit(start.saturating_sub(4));
        let from = (start - base) as usize;
        let read_len = from + remaining.min((maximum + 4) as u64) as usize;
        let bytes = document.read(DocumentOffset(start - from as u64), read_len)?;
        if bytes.len() != read_len {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "The file size changed while the line index was in use",
            ));
        }
        Ok(Self {
            encoding,
            bytes,
            from,
            len,
        })
    }

    fn is_valid(&self) -> bool {
        let start = self.encoding.unit_start(&self.bytes, self.from);
        let end = self.encoding.unit_start(&self.bytes, self.from + self.len);
        self.encoding.is_valid(&self.bytes[start..end])
    }

    /// 单次统计行数和格式；成对的 CR/LF 跨过块边界时只把完整一对记在 LF 所在块。
    fn break_summary(&self) -> (u64, u8) {
        if self.encoding.unit_bytes() != 1 {
            let mut count = 0;
            let mut flags = 0;
            for (end, kind) in self.terminators() {
                debug_assert!(end <= self.len);
                count += 1;
                flags |= kind;
            }
            return (count, flags);
        }
        let bytes = &self.bytes[self.from..];
        let body = &bytes[..self.len];
        let lf = memchr_iter(b'\n', body).count();
        let mut lone_cr = 0;
        let mut pairs = 0;
        for offset in memchr_iter(b'\r', body) {
            if bytes.get(offset + 1) != Some(&b'\n') {
                lone_cr += 1;
            } else {
                pairs += 1;
            }
        }
        if body.last() == Some(&b'\r') && bytes.get(self.len) == Some(&b'\n') {
            pairs -= 1;
        }
        if body.first() == Some(&b'\n') && self.bytes[..self.from].last() == Some(&b'\r') {
            pairs += 1;
        }
        (
            (lf + lone_cr) as u64,
            LineEnding::mask(lf > pairs, pairs > 0, lone_cr > 0),
        )
    }

    /// 局部查询可从码元中部开始。仅统计结束在查询区间里的完整换行，CRLF 整对在 LF 后计数。
    fn terminators(&self) -> impl Iterator<Item = (usize, u8)> + '_ {
        let encoding = self.encoding;
        let size = encoding.unit_bytes();
        let limit = self.from + self.len;
        encoding.breaks(&self.bytes[..limit]).filter_map(move |at| {
            let end = at + size;
            if end <= self.from {
                return None;
            }
            let is_lf = encoding.ascii(&self.bytes, at) == Some(b'\n');
            if !is_lf && encoding.ascii(&self.bytes, end) == Some(b'\n') {
                return None;
            }
            let pair = is_lf && at >= size && encoding.ascii(&self.bytes, at - size) == Some(b'\r');
            Some((
                end - self.from,
                LineEnding::mask(is_lf && !pair, pair, !is_lf),
            ))
        })
    }

    /// 枚举块内终止符之后的位置，以便在目标块内精确定位行首。
    fn break_ends(&self) -> impl Iterator<Item = usize> + '_ {
        self.terminators().map(|(end, _)| end)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use tempfile::NamedTempFile;

    use super::*;

    fn document(bytes: &[u8]) -> (NamedTempFile, Document) {
        let mut file = NamedTempFile::new().unwrap();
        file.write_all(bytes).unwrap();
        let document = Document::open(file.path()).unwrap();
        (file, document)
    }

    #[test]
    fn format_distinguishes_pending_empty_mixed_and_cross_block_crlf() {
        let mut bytes = vec![b'x'; BLOCK_BYTES - 1];
        bytes.extend_from_slice(b"\r\nA\r\n");
        for (suffix, expected) in [
            (&b""[..], LineEnding::CrLf),
            (b"\n", LineEnding::Mixed),
            (b"\r", LineEnding::Mixed),
        ] {
            let (_file, doc) = document(&[bytes.as_slice(), suffix].concat());
            let index = LineIndex::default();
            index.scan_next(&doc).unwrap();
            assert_eq!(
                index.file_format(TextEncoding::Utf8, false).line_ending,
                LineEnding::None
            );
            assert!(!index.file_format(TextEncoding::Utf8, false).complete);
            index.scan_next(&doc).unwrap();
            assert_eq!(
                index.file_format(TextEncoding::Utf8, false).line_ending,
                expected
            );
            assert!(index.file_format(TextEncoding::Utf8, false).complete);
        }
        let (_file, empty) = document(b"");
        let index = LineIndex::default();
        index.scan_next(&empty).unwrap();
        assert_eq!(
            index.file_format(TextEncoding::Utf8, false).line_ending,
            LineEnding::None
        );
        assert!(index.file_format(TextEncoding::Utf8, false).complete);
    }

    #[test]
    fn utf8_validation_handles_split_scalars_and_truncated_input() {
        for (scalar, invalid) in [
            ("海".as_bytes(), false),
            ("🌊".as_bytes(), false),
            (&b"\xf0\x9f\x8c"[..], true),
            (b"\xe0\x80\x80", true),
            (b"\xff", true),
        ] {
            for prefix_bytes in 0..scalar.len() {
                let mut bytes = vec![b'x'; BLOCK_BYTES - prefix_bytes];
                bytes.extend_from_slice(scalar);
                let (_file, doc) = document(&[TextEncoding::Utf8.bom(), &bytes].concat());
                let index = LineIndex::default();
                while index.scanned() < doc.len() {
                    index.scan_next(&doc).unwrap();
                }
                assert_eq!(
                    index
                        .file_format(TextEncoding::Utf8, true)
                        .has_invalid_encoding,
                    invalid
                );
            }
        }
    }

    #[test]
    fn utf16_index_counts_complete_newlines_and_validates_cross_block_surrogates() {
        for encoding in [TextEncoding::Utf16Le, TextEncoding::Utf16Be] {
            for last_word in [0x000d, 0xd83c] {
                let word_bytes = |word: u16| {
                    if encoding == TextEncoding::Utf16Le {
                        word.to_le_bytes()
                    } else {
                        word.to_be_bytes()
                    }
                };
                let mut bytes = encoding.bom().to_vec();
                // “上”的低字节是 0x0a，按裸字节定位会向索引中添加假换行。
                bytes.extend(word_bytes(0x4e0a).into_iter().cycle().take(BLOCK_BYTES - 2));
                bytes.extend(word_bytes(last_word));
                bytes.extend(word_bytes(if last_word == 0x000d {
                    0x000a
                } else {
                    0xdf0a
                }));
                bytes.extend("甲\n乙".encode_utf16().flat_map(word_bytes));
                let (_file, doc) = document(&bytes);
                let index = LineIndex::default();
                index.scan_next(&doc).unwrap();
                assert_eq!(index.line_count(), None);
                index.scan_next(&doc).unwrap();
                let boundary = BLOCK_BYTES as u64;
                let pair = last_word == 0x000d;
                assert_eq!(index.line_count(), Some(if pair { 3 } else { 2 }));
                assert_eq!(
                    index.locate(&doc, 2).unwrap(),
                    Some(boundary + if pair { 2 } else { 6 })
                );
                for delta in 0..=3 {
                    assert_eq!(
                        index.line_number_at(&doc, boundary + delta, None).unwrap(),
                        Some(1 + u64::from(pair && delta >= 2))
                    );
                }
                let format = index.file_format(encoding, true);
                assert_eq!(
                    format.line_ending,
                    if pair {
                        LineEnding::Mixed
                    } else {
                        LineEnding::Lf
                    }
                );
                assert!(!format.has_invalid_encoding);
            }
        }
    }

    #[test]
    fn utf16_index_flags_unpaired_surrogates_and_odd_eof_without_counting_partial_lf() {
        for encoding in [TextEncoding::Utf16Le, TextEncoding::Utf16Be] {
            let word_bytes = |unit: u16| {
                if encoding == TextEncoding::Utf16Le {
                    unit.to_le_bytes()
                } else {
                    unit.to_be_bytes()
                }
            };
            for tail in [
                vec![0x0a],
                word_bytes(0xd800).to_vec(),
                word_bytes(0xdc0a).to_vec(),
            ] {
                let mut text = encoding.bom().to_vec();
                text.extend(word_bytes(0x4e0a).into_iter().cycle().take(BLOCK_BYTES));
                text.extend(tail);
                let (_file, doc) = document(&text);
                let index = LineIndex::default();
                index.scan_next(&doc).unwrap();
                index.scan_next(&doc).unwrap();
                let format = index.file_format(encoding, true);
                assert!(format.complete && format.has_invalid_encoding);
                assert_eq!(format.line_ending, LineEnding::None);
                assert_eq!(index.line_count(), Some(1));
            }
        }
    }

    #[test]
    fn estimates_use_only_measured_line_spacing_and_handle_large_offsets() {
        let index = LineIndex::default();
        for sample in [None, Some((0, 0)), Some((5, 0)), Some((2, 3))] {
            assert_eq!(index.estimate_line_number(100, sample).unwrap(), None);
        }
        assert_eq!(
            index
                .estimate_line_number(5 << 30, Some((1_024, 2)))
                .unwrap(),
            Some(10_485_761)
        );
        assert_eq!(
            index.estimate_line_number(u64::MAX, Some((7, 7))).unwrap(),
            Some(u64::MAX)
        );
    }

    #[test]
    fn estimates_respect_the_scanned_prefix_including_blocks_without_breaks() {
        let block = BLOCK_BYTES as u64;
        for (bytes, breaks) in [
            (b"abc\n".repeat(BLOCK_BYTES / 4), block / 4),
            (vec![b'x'; BLOCK_BYTES], 0),
        ] {
            let (_file, document) = document(&bytes);
            let index = LineIndex::default();
            index.scan_next(&document).unwrap();
            let sample = Some((8, 1));
            let extrapolated = if breaks == 0 { block / 8 } else { breaks };
            assert_eq!(
                index.estimate_line_number(2 * block, sample).unwrap(),
                Some(breaks + extrapolated + 1)
            );
        }
    }

    #[test]
    fn gutter_uses_exact_small_file_counts_and_skips_scanning_large_files() {
        for (bytes, digits) in [
            (Vec::new(), 1),
            (b"\xef\xbb\xbf".to_vec(), 1),
            (
                [b"\xef\xbb\xbf".as_slice(), b"\r\n".repeat(8).as_slice()].concat(),
                1,
            ),
            (b"\r\n".repeat(9), 2),
            (vec![b'\n'; 99], 3),
            (vec![b'x'; BLOCK_BYTES], 1),
            (vec![b'x'; BLOCK_BYTES + 1], 7),
        ] {
            let (_file, document) = document(&bytes);
            let index = LineIndex::default();
            assert_eq!(index.initial_line_number_digits(&document).unwrap(), digits);
            let expected_read = if document.len() <= BLOCK_BYTES as u64 {
                document.len()
            } else {
                0
            };
            assert_eq!(index.scanned(), expected_read);
        }
    }

    #[test]
    fn locates_mixed_endings_and_final_empty_line() {
        let (_file, document) = document(b"\xef\xbb\xbfa\r\nb\rc\n");
        let index = LineIndex::default();
        assert_eq!(index.locate(&document, 1).unwrap(), Some(0));
        assert_eq!(index.locate(&document, 2).unwrap(), None);
        assert_eq!(index.line_count(), None);
        index.scan_next(&document).unwrap();
        index.scan_next(&document).unwrap();
        assert_eq!(index.line_count(), Some(4));
        for (line, start) in [(2, 3), (3, 5), (4, 7)] {
            assert_eq!(index.locate(&document, line).unwrap(), Some(start));
        }
        for line in [0, 5, u64::MAX] {
            assert_eq!(
                index.locate(&document, line).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
    }

    #[test]
    fn empty_document_and_unterminated_line_each_have_one_line() {
        for bytes in [&b""[..], b"x"] {
            let (_file, document) = document(bytes);
            let index = LineIndex::default();
            index.scan_next(&document).unwrap();
            assert_eq!(index.scanned(), bytes.len() as u64);
            assert_eq!(index.line_count(), Some(1));
            assert_eq!(index.locate(&document, 1).unwrap(), Some(0));
            assert!(index.locate(&document, 2).is_err());
        }
    }

    #[test]
    fn distinguishes_cross_block_crlf_and_lone_cr() {
        for (suffix, expected) in [(&b"\nz"[..], BLOCK_BYTES + 1), (b"z", BLOCK_BYTES)] {
            let mut bytes = vec![b'x'; BLOCK_BYTES - 1];
            bytes.push(b'\r');
            bytes.extend_from_slice(suffix);
            let (_file, document) = document(&bytes);
            let index = LineIndex::default();
            index.scan_next(&document).unwrap();
            assert_eq!(index.scanned(), BLOCK_BYTES as u64);
            assert_eq!(index.line_count(), None);
            let first = (expected == BLOCK_BYTES).then_some(expected as u64);
            assert_eq!(index.locate(&document, 2).unwrap(), first);
            index.scan_next(&document).unwrap();
            assert_eq!(index.line_count(), Some(2));
            assert_eq!(index.locate(&document, 2).unwrap(), Some(expected as u64));
            assert!(index.locate(&document, 3).is_err());
        }
    }

    #[test]
    fn skips_empty_summaries_when_count_is_repeated() {
        let mut bytes = vec![b'x'; BLOCK_BYTES * 3];
        bytes[0] = b'\n';
        bytes[BLOCK_BYTES * 2] = b'\r';
        let (_file, document) = document(&bytes);
        let index = LineIndex::default();
        while index.scanned() < document.len() {
            index.scan_next(&document).unwrap();
        }
        assert_eq!(index.locate(&document, 2).unwrap(), Some(1));
        assert_eq!(
            index.locate(&document, 3).unwrap(),
            Some((BLOCK_BYTES * 2 + 1) as u64)
        );
    }

    #[test]
    fn byte_rank_uses_logical_offsets_and_crlf_endpoints() {
        let (_file, document) = document(b"\xef\xbb\xbf\r\n\na\rb\r\n");
        let index = LineIndex::default();
        for indexed in [false, true] {
            if indexed {
                index.scan_next(&document).unwrap();
            }
            let mut previous = None;
            // 连续锚点向左、向右都可能跨越整个、半个或零个 CRLF。
            for (anchor, line) in [
                (8, 5),
                (7, 4),
                (2, 2),
                (1, 1),
                (0, 1),
                (3, 3),
                (4, 3),
                (5, 4),
            ] {
                assert_eq!(
                    index.line_number_at(&document, anchor, previous).unwrap(),
                    Some(line)
                );
                previous = Some((anchor, line));
            }
        }
        assert!(index.line_number_at(&document, 9, None).is_err());
    }

    #[test]
    fn rank_waits_for_distant_prefix_then_handles_split_crlf() {
        let target = 2 * BLOCK_BYTES;
        let mut bytes = vec![b'x'; target + 3];
        bytes[0] = b'\n';
        bytes[target - 1..target + 1].copy_from_slice(b"\r\n");
        let (_file, document) = document(&bytes);
        let index = LineIndex::default();
        assert_eq!(
            index
                .line_number_at(&document, target as u64, None)
                .unwrap(),
            None
        );
        for _ in 0..2 {
            index.scan_next(&document).unwrap();
        }
        assert_eq!(
            index
                .line_number_at(&document, target as u64, None)
                .unwrap(),
            Some(2)
        );
        assert_eq!(
            index
                .line_number_at(&document, (target + 1) as u64, None)
                .unwrap(),
            Some(3)
        );
    }

    #[test]
    fn relative_moves_cross_long_lines_without_scanning_the_middle() {
        let mut bytes = vec![b'x'; BLOCK_BYTES * 4];
        bytes[0] = b'\n';
        bytes[BLOCK_BYTES * 3 - 1] = b'\r';
        bytes[BLOCK_BYTES * 3] = b'\n';
        bytes[BLOCK_BYTES * 3 + 8] = b'\r';
        let (_file, document) = document(&bytes);
        let index = LineIndex::default();
        let middle = (BLOCK_BYTES * 2) as u64;
        assert_eq!(index.move_lines(&document, middle, 1).unwrap(), None);
        index.scan_next(&document).unwrap();
        assert_eq!(index.move_lines(&document, 1, 1).unwrap(), None);
        while index.scanned() < document.len() {
            index.scan_next(&document).unwrap();
        }
        let crlf = (BLOCK_BYTES * 3) as u64;
        for (anchor, delta, target) in [
            (middle, -1, 0),
            (middle, 0, 1),
            (middle, 1, crlf + 1),
            (crlf, 0, 1),
            (crlf + 1, -1, 1),
            (crlf + 9, -1, crlf + 1),
            (document.len(), i32::MAX, crlf + 9),
            (crlf, i32::MIN, 0),
        ] {
            assert_eq!(
                index.move_lines(&document, anchor, delta).unwrap(),
                Some(target)
            );
        }
        assert!(index.move_lines(&document, document.len() + 1, 0).is_err());
    }

    #[test]
    fn failed_scan_preserves_published_prefix() {
        let (file, document) = document(&vec![b'x'; BLOCK_BYTES + 20]);
        let index = LineIndex::default();
        index.scan_next(&document).unwrap();
        file.as_file().set_len(BLOCK_BYTES as u64).unwrap();
        assert!(index.scan_next(&document).is_err());
        assert_eq!(index.scanned(), BLOCK_BYTES as u64);
    }

    #[test]
    #[ignore = "需要实际写入 1 GB 文件，按需运行密集换行验收"]
    fn billion_short_lines_use_one_summary_per_block() {
        use std::time::Instant;

        const BREAKS: u64 = 1_000_000_000;
        let batch = vec![b'\n'; 1_000_000];
        let mut file = NamedTempFile::new().unwrap();
        for _ in 0..BREAKS / batch.len() as u64 {
            file.write_all(&batch).unwrap();
        }
        let document = Document::open(file.path()).unwrap();
        let index = LineIndex::default();
        let started = Instant::now();
        while index.scanned() < document.len() {
            index.scan_next(&document).unwrap();
        }
        let indexed = started.elapsed();
        assert_eq!(index.scanned(), BREAKS);
        assert_eq!(
            index.cumulative_breaks.lock().unwrap().len() as u64,
            BREAKS.div_ceil(BLOCK_BYTES as u64)
        );
        for line in [2, BREAKS / 2, BREAKS + 1] {
            assert_eq!(index.locate(&document, line).unwrap(), Some(line - 1));
        }
        assert!(index.locate(&document, BREAKS + 2).is_err());
        println!(
            "十亿换行文件索引耗时 {indexed:?}，包含三次行号定位的总耗时 {:?}",
            started.elapsed()
        );
    }
}
