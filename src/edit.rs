//! 小文件使用共享 UTF-8 文本树。每个版本保留自己的树根，未修改的正文可跨版本复用。
mod gb_bytes;

use std::{
    collections::VecDeque,
    io::{self, Write},
    ops::Range,
};

use crate::{FileFormat, LineEnding, encoding::TextEncoding};
use gb_bytes::GbBytes;
use memchr::memchr_iter;
use ropey::Rope;

/// 文件头也占用额度，判断依据和保存后磁盘文件的长度相同。
pub const EDIT_LIMIT_BYTES: u64 = 64 * 1024 * 1024;
// 撤销记录按被替换和插入的字节计费，可编辑文件大小与历史内存预算分别调整。
const HISTORY_BYTES: u64 = 64 * 1024 * 1024;
const HISTORY_STEPS: usize = 512;

/// 可在后台读取和保存的固定版本，之后的编辑不会更改其中的文本。
#[derive(Clone)]
pub struct EditSnapshot {
    text: Rope,
    revision: u64,
    encoding: TextEncoding,
    gb: GbBytes,
    has_bom: bool,
    lf_bytes: usize,
    cr_bytes: usize,
}

/// 只计原始 CR/LF。成对数量可由 Rope 的逻辑行数反推，替换两端跨片段合并时也成立。
fn newline_bytes(text: &str) -> (usize, usize) {
    let bytes = text.as_bytes();
    (
        memchr_iter(b'\n', bytes).count(),
        memchr_iter(b'\r', bytes).count(),
    )
}

impl EditSnapshot {
    /// 只有整份正文均可无损解码时才允许建立可编辑快照。
    pub(crate) fn from_bytes(
        bytes: &[u8],
        encoding: TextEncoding,
        has_bom: bool,
    ) -> io::Result<Self> {
        let text = encoding.decode_strict(bytes)?;
        let (lf_bytes, cr_bytes) = newline_bytes(&text);
        Ok(Self {
            text: Rope::from_str(&text),
            revision: 0,
            encoding,
            gb: if encoding.is_gb() {
                GbBytes::new(bytes, encoding)
            } else {
                GbBytes::default()
            },
            has_bom,
            lf_bytes,
            cr_bytes,
        })
    }

    #[cfg(test)]
    pub(crate) fn new(text: &str, encoding: TextEncoding, has_bom: bool) -> Self {
        let mut bytes = Vec::new();
        encoding.try_encode_into(text, &mut bytes).unwrap();
        Self::from_bytes(&bytes, encoding, has_bom).unwrap()
    }

    /// 入树前已验证原编码，每个不可变版本都能直接返回完整换行格式。
    pub(crate) fn file_format(&self) -> FileFormat {
        let pairs = self.lf_bytes + self.cr_bytes - (self.text.len_lines() - 1);
        FileFormat {
            encoding: self.encoding,
            has_bom: self.has_bom,
            has_invalid_encoding: false,
            line_ending: LineEnding::from_mask(LineEnding::mask(
                self.lf_bytes > pairs,
                pairs > 0,
                self.cr_bytes > pairs,
            )),
            complete: true,
        }
    }

    /// 正文长度按打开时的编码计量，不含 BOM。
    pub fn len(&self) -> u64 {
        match self.encoding {
            TextEncoding::Utf8 => self.utf8_len(),
            TextEncoding::Utf16Le | TextEncoding::Utf16Be => self.text.len_utf16_cu() as u64 * 2,
            TextEncoding::Gbk | TextEncoding::Gb18030 => self.gb.len() as u64,
        }
    }
    /// 返回持久化编码，编辑和撤销均保留该设置。
    pub fn encoding(&self) -> TextEncoding {
        self.encoding
    }

    /// 返回文本树的内存 UTF-8 长度，供按字素定位。
    pub fn utf8_len(&self) -> u64 {
        self.text.len_bytes() as u64
    }

    /// 按原始字节边界截取 UTF-8 树切片，预览一页只需复制该页文字。
    pub(crate) fn utf8_text(&self, range: Range<u64>) -> io::Result<String> {
        let start = self.char_index(range.start)?;
        let end = self.char_index(range.end)?;
        Ok(self.text.slice(start..end).to_string())
    }

    /// 源字节位于标量中间时取该标量的起点；树索引可直接定位到对应 UTF-8 块。
    pub fn utf8_offset(&self, document_byte: u64) -> io::Result<u64> {
        Ok(self.text.char_to_byte(self.char_index(document_byte)?) as u64)
    }

    /// 从内存 UTF-8 位置定位其标量的原编码起点。位于文末时返回文档长度。
    pub fn document_offset(&self, utf8_byte: u64) -> io::Result<u64> {
        if utf8_byte > self.utf8_len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "UTF-8 position is outside the document",
            ));
        }
        Ok(self.char_offset(self.text.byte_to_char(utf8_byte as usize)))
    }

    /// 返回包含 UTF-8 偏移的树块及其起点，文末取最后一块，越界则报错。
    pub fn utf8_chunk(&self, at: u64) -> io::Result<(&str, u64)> {
        usize::try_from(at)
            .ok()
            .and_then(|at| self.text.get_chunk_at_byte(at))
            .map(|(text, start, _, _)| (text, start as u64))
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "UTF-8 position is outside the document",
                )
            })
    }

    /// 将原编码的任意字节落到包含它的标量，代理对中间也回到高代理项。
    fn char_index(&self, position: u64) -> io::Result<usize> {
        if position > self.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Position is outside the document",
            ));
        }
        Ok(match self.encoding {
            TextEncoding::Utf8 => self.text.byte_to_char(position as usize),
            TextEncoding::Utf16Le | TextEncoding::Utf16Be => {
                self.text.utf16_cu_to_char((position / 2) as usize)
            }
            TextEncoding::Gbk | TextEncoding::Gb18030 => {
                self.gb.char_at(position as usize, self.encoding)
            }
        })
    }

    fn char_offset(&self, index: usize) -> u64 {
        match self.encoding {
            TextEncoding::Utf8 => self.text.char_to_byte(index) as u64,
            TextEncoding::Utf16Le | TextEncoding::Utf16Be => {
                self.text.char_to_utf16_cu(index) as u64 * 2
            }
            TextEncoding::Gbk | TextEncoding::Gb18030 => {
                self.gb.byte_at(index, self.encoding) as u64
            }
        }
    }
    /// 只有 BOM 的文件也有空正文。
    pub fn is_empty(&self) -> bool {
        self.text.len_bytes() == 0
    }
    /// 版本号在撤销时回到原值，使保存结果能与确切的文本版本对应。
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// 快照创建时已有完整的行计数，结尾换行产生的空行也占一行。
    pub fn line_count(&self) -> u64 {
        self.text.len_lines() as u64
    }

    /// 顺序输出文件头与所有正文块，写入失败时返回底层错误。
    pub fn write_to(&self, writer: &mut impl Write) -> io::Result<()> {
        if self.has_bom {
            writer.write_all(self.encoding.bom())?;
        }
        if self.encoding == TextEncoding::Utf8 {
            return self.text.write_to(writer);
        }
        if self.encoding.is_gb() {
            return self.gb.write_to(writer);
        }
        let mut bytes = Vec::new();
        for chunk in self.text.chunks() {
            self.encoding.try_encode_into(chunk, &mut bytes)?;
            writer.write_all(&bytes)?;
        }
        Ok(())
    }

    /// 视口或搜索可切入多字节标量内部，仍须按原编码逐字节返回。
    pub(crate) fn read_exact(&self, start: u64, mut output: &mut [u8]) -> io::Result<()> {
        if start > self.len() || output.len() as u64 > self.len() - start {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Read range is outside the document",
            ));
        }
        if output.is_empty() {
            return Ok(());
        }
        let (chunks, chunk_start) = match self.encoding {
            TextEncoding::Utf8 => {
                let (chunks, byte, _, _) = self.text.chunks_at_byte(start as usize);
                (chunks, byte as u64)
            }
            TextEncoding::Utf16Le | TextEncoding::Utf16Be => {
                let (chunks, _, first_char, _) = self.text.chunks_at_char(self.char_index(start)?);
                (chunks, self.char_offset(first_char))
            }
            TextEncoding::Gbk | TextEncoding::Gb18030 => {
                self.gb.read(start as usize, output);
                return Ok(());
            }
        };
        let mut skip = (start - chunk_start) as usize;
        let mut encoded = Vec::new();
        for chunk in chunks {
            let bytes = if self.encoding == TextEncoding::Utf8 {
                chunk.as_bytes()
            } else {
                self.encoding.try_encode_into(chunk, &mut encoded)?;
                &encoded
            };
            let bytes = &bytes[skip..];
            let count = bytes.len().min(output.len());
            output[..count].copy_from_slice(&bytes[..count]);
            output = &mut output[count..];
            if output.is_empty() {
                return Ok(());
            }
            skip = 0;
        }
        Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "The document snapshot ended before the requested range",
        ))
    }

    /// 返回一基行号的正文字节起点，越界时返回输入错误。
    pub(crate) fn line_start(&self, number: u64) -> io::Result<u64> {
        if number == 0 || number > self.line_count() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Line number is outside the document",
            ));
        }
        Ok(self.char_offset(self.text.line_to_char(number as usize - 1)))
    }

    /// 返回正文位置所在的一基行号，允许光标位于文末。
    pub(crate) fn line_number(&self, position: u64) -> io::Result<u64> {
        Ok(self.text.char_to_line(self.char_index(position)?) as u64 + 1)
    }
}

struct HistoryStep {
    before: EditSnapshot,
    after: EditSnapshot,
    edit_start: u64,
    previous_caret: u64,
    next_caret: u64,
    changed_bytes: u64,
}

pub(crate) struct EditHistory {
    pub(crate) current: EditSnapshot,
    steps: VecDeque<HistoryStep>,
    applied: usize,
    retained_bytes: u64,
    next_revision: u64,
}

impl EditHistory {
    pub(crate) fn new(snapshot: EditSnapshot) -> Self {
        Self {
            current: snapshot,
            steps: VecDeque::new(),
            applied: 0,
            retained_bytes: 0,
            next_revision: 1,
        }
    }

    /// 完成所有区间与容量检查才发布新树根，拒绝的粘贴保留原版本、撤销和重做历史。
    pub(crate) fn replace(&mut self, range: Range<u64>, text: &str) -> io::Result<u64> {
        let before = &self.current;
        if range.start > range.end || range.end > before.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Edit range is outside the document",
            ));
        }
        let start = before.char_index(range.start)?;
        let end = before.char_index(range.end)?;
        if before.char_offset(start) != range.start || before.char_offset(end) != range.end {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "The edit would split an encoded character",
            ));
        }
        let previous = before.text.slice(start..end);
        if previous == text {
            // 相同文本可能有更短的规范写法。空操作保留原字节，同时保留正确的末端光标。
            return Ok(range.end);
        }
        let removed = range.end - range.start;
        let capacity =
            EDIT_LIMIT_BYTES - u64::from(before.has_bom) * before.encoding.bom().len() as u64;
        let available = capacity - (before.len() - removed);
        let limit_error = || {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "This edit would exceed the 64 MiB limit. The document is unchanged.",
            )
        };
        // 一个源字节至多表示四个 UTF-8 字节，先排除明显超限的输入，避免按任意大小的粘贴分配。
        if (text.len() as u64).div_ceil(4) > available {
            return Err(limit_error());
        }
        let mut encoded = Vec::new();
        let inserted = if before.encoding.is_gb() {
            before.encoding.try_encode_into(text, &mut encoded)?;
            encoded.len() as u64
        } else {
            before.encoding.try_encoded_len(text)?
        };
        if inserted > available {
            return Err(limit_error());
        }
        let caret = range.start + inserted;
        let mut after = before.clone();
        if before.encoding.is_gb() {
            after.gb = before.gb.replace(
                range.start as usize..range.end as usize,
                &encoded,
                before.encoding,
            );
        }
        for chunk in previous.chunks() {
            let (lf, cr) = newline_bytes(chunk);
            after.lf_bytes -= lf;
            after.cr_bytes -= cr;
        }
        let (lf, cr) = newline_bytes(text);
        after.lf_bytes += lf;
        after.cr_bytes += cr;
        after.text.remove(start..end);
        after.text.insert(start, text);
        after.revision = self.next_revision;
        self.next_revision += 1;
        while self.steps.len() > self.applied {
            self.retained_bytes -= self
                .steps
                .pop_back()
                .expect("存在待移除的重做步骤")
                .changed_bytes;
        }
        // GB 编辑还留存原始字节以保留别名，与 UTF-8 文本一起计入历史预算。
        let changed_bytes = previous.len_bytes() as u64
            + text.len() as u64
            + if before.encoding.is_gb() {
                removed + inserted
            } else {
                0
            };
        self.steps.push_back(HistoryStep {
            before: before.clone(),
            after: after.clone(),
            edit_start: range.start,
            previous_caret: range.end,
            next_caret: caret,
            changed_bytes,
        });
        self.retained_bytes += changed_bytes;
        // 即使一次替换占满预算，也保留最近一步，允许撤销整篇删除或粘贴。
        while self.steps.len() > 1
            && (self.retained_bytes > HISTORY_BYTES || self.steps.len() > HISTORY_STEPS)
        {
            self.retained_bytes -= self
                .steps
                .pop_front()
                .expect("保留了多个撤销步骤")
                .changed_bytes;
        }
        self.applied = self.steps.len();
        self.current = after;
        Ok(caret)
    }

    /// 返回受影响范围的起点和恢复后的光标，用于局部失效和光标复位。
    pub(crate) fn undo(&mut self) -> Option<Range<u64>> {
        self.applied = self.applied.checked_sub(1)?;
        let step = &self.steps[self.applied];
        self.current = step.before.clone();
        Some(step.edit_start..step.previous_caret)
    }

    pub(crate) fn redo(&mut self) -> Option<Range<u64>> {
        let step = self.steps.get(self.applied)?;
        self.applied += 1;
        self.current = step.after.clone();
        Some(step.edit_start..step.next_caret)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_rejects_partial_characters_and_preserves_redo_on_no_change_or_failure() {
        let mut history = EditHistory::new(EditSnapshot::new("甲乙", TextEncoding::Utf8, false));
        assert_eq!(history.replace(3..6, "中").unwrap(), 6);
        let first_revision = history.current.revision();
        assert_eq!(history.undo(), Some(3..6));
        for range in [1..2, 1..1, 8..8] {
            assert_eq!(
                history.replace(range, "x").unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
        assert_eq!(history.replace(3..6, "乙").unwrap(), 6);
        assert_eq!(history.current.revision(), 0);
        assert_eq!(history.redo(), Some(3..6));
        assert_eq!(history.current.revision(), first_revision);
        assert_eq!(history.undo(), Some(3..6));
        history.replace(3..3, "新").unwrap();
        assert_ne!(history.current.revision(), first_revision);
        assert_eq!(history.redo(), None);
    }

    #[test]
    fn snapshot_reads_exact_bytes_across_chunks_and_updates_mixed_line_endings() {
        let original = format!("{}\r\n乙\r丙\n", "甲".repeat(1500));
        let initial = EditSnapshot::new(&original, TextEncoding::Utf8, true);
        let mut history = EditHistory::new(initial.clone());
        history.replace(4500..4501, "").unwrap();
        assert_eq!(history.current.line_count(), 4);
        assert_eq!(history.current.line_start(2).unwrap(), 4501);
        assert_eq!(history.current.line_start(3).unwrap(), 4505);
        assert_eq!(initial.line_start(2).unwrap(), 4502);
        assert_eq!(initial.line_number(4501).unwrap(), 1);
        let mut slice = [0; 2113];
        initial.read_exact(1, &mut slice).unwrap();
        assert_eq!(&slice, &original.as_bytes()[1..2114]);
        let mut output = vec![];
        history.current.write_to(&mut output).unwrap();
        assert_eq!(
            output,
            format!("\u{feff}{}", original.replacen('\r', "", 1)).as_bytes()
        );
    }

    #[test]
    fn oldest_history_is_evicted_while_recent_steps_remain_navigable() {
        let mut history = EditHistory::new(EditSnapshot::new("", TextEncoding::Utf8, false));
        for _ in 0..HISTORY_STEPS + 1 {
            history.replace(0..0, "x").unwrap();
        }
        for _ in 0..HISTORY_STEPS {
            assert!(history.undo().is_some());
        }
        assert_eq!(history.undo(), None);
        assert_eq!(history.current.len(), 1);
        for _ in 0..HISTORY_STEPS {
            assert!(history.redo().is_some());
        }
        assert_eq!(history.redo(), None);
        assert_eq!(history.current.len(), HISTORY_STEPS as u64 + 1);
    }
}
