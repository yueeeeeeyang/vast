//! 小文件使用共享 UTF-8 文本树。每个版本保留自己的树根，未修改的正文可跨版本复用。
use std::{
    collections::VecDeque,
    io::{self, Write},
    ops::Range,
};

use crate::{FileFormat, LineEnding};
use memchr::memchr_iter;
use ropey::Rope;

/// 文件头也占用额度，判断依据和保存后磁盘文件的长度相同。
pub const EDIT_LIMIT_BYTES: u64 = 64 * 1024 * 1024;
const HISTORY_BYTES: u64 = EDIT_LIMIT_BYTES;
const HISTORY_STEPS: usize = 512;

/// 可在后台读取和保存的固定版本，之后的编辑不会更改其中的文本。
#[derive(Clone)]
pub struct EditSnapshot {
    text: Rope,
    revision: u64,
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
    pub(crate) fn new(text: &str, has_bom: bool) -> Self {
        let (lf_bytes, cr_bytes) = newline_bytes(text);
        Self {
            text: Rope::from_str(text),
            revision: 0,
            has_bom,
            lf_bytes,
            cr_bytes,
        }
    }

    /// 入树前已验证 UTF-8，每个不可变版本都能直接返回完整换行格式。
    pub(crate) fn file_format(&self) -> FileFormat {
        let pairs = self.lf_bytes + self.cr_bytes - (self.text.len_lines() - 1);
        FileFormat {
            has_utf8_bom: self.has_bom,
            has_invalid_utf8: false,
            line_ending: LineEnding::from_mask(LineEnding::mask(
                self.lf_bytes > pairs,
                pairs > 0,
                self.cr_bytes > pairs,
            )),
            complete: true,
        }
    }

    /// 正文长度不含 UTF-8 BOM。
    pub fn len(&self) -> u64 {
        self.text.len_bytes() as u64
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
            writer.write_all(b"\xEF\xBB\xBF")?;
        }
        self.text.write_to(writer)
    }

    /// 视口或搜索的分块可以落在 UTF-8 标量内部，必须逐字节准确返回。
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
        let (chunks, base, _, _) = self.text.chunks_at_byte(start as usize);
        let mut skip = start as usize - base;
        for chunk in chunks {
            let bytes = &chunk.as_bytes()[skip..];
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
        Ok(self.text.line_to_byte(number as usize - 1) as u64)
    }

    /// 返回正文位置所在的一基行号，允许光标位于文末。
    pub(crate) fn line_number(&self, position: u64) -> io::Result<u64> {
        if position > self.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Line position is outside the document",
            ));
        }
        Ok(self.text.byte_to_line(position as usize) as u64 + 1)
    }
}

struct HistoryStep {
    before: EditSnapshot,
    after: EditSnapshot,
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
        let removed = range.end - range.start;
        let capacity = EDIT_LIMIT_BYTES - u64::from(before.has_bom) * 3;
        if text.len() as u64 > capacity - (before.len() - removed) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "This edit would exceed the 64 MiB limit. The document is unchanged.",
            ));
        }
        let range_bytes = range.start as usize..range.end as usize;
        let previous = before
            .text
            .get_byte_slice(range_bytes.clone())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "The edit would split a UTF-8 character",
                )
            })?;
        let caret = range.start + text.len() as u64;
        if previous == text {
            return Ok(caret);
        }
        let mut after = before.clone();
        for chunk in previous.chunks() {
            let (lf, cr) = newline_bytes(chunk);
            after.lf_bytes -= lf;
            after.cr_bytes -= cr;
        }
        let (lf, cr) = newline_bytes(text);
        after.lf_bytes += lf;
        after.cr_bytes += cr;
        let start = after.text.byte_to_char(range_bytes.start);
        let end = after.text.byte_to_char(range_bytes.end);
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
        let changed_bytes = removed + text.len() as u64;
        self.steps.push_back(HistoryStep {
            before: before.clone(),
            after: after.clone(),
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

    pub(crate) fn undo(&mut self) -> Option<u64> {
        self.applied = self.applied.checked_sub(1)?;
        let step = &self.steps[self.applied];
        self.current = step.before.clone();
        Some(step.previous_caret)
    }

    pub(crate) fn redo(&mut self) -> Option<u64> {
        let step = self.steps.get(self.applied)?;
        self.applied += 1;
        self.current = step.after.clone();
        Some(step.next_caret)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_rejects_partial_characters_and_preserves_redo_on_no_change_or_failure() {
        let mut history = EditHistory::new(EditSnapshot::new("甲乙", false));
        assert_eq!(history.replace(3..6, "中").unwrap(), 6);
        let first_revision = history.current.revision();
        assert_eq!(history.undo(), Some(6));
        for range in [1..2, 1..1, 8..8] {
            assert_eq!(
                history.replace(range, "x").unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
        assert_eq!(history.replace(3..6, "乙").unwrap(), 6);
        assert_eq!(history.current.revision(), 0);
        assert_eq!(history.redo(), Some(6));
        assert_eq!(history.current.revision(), first_revision);
        assert_eq!(history.undo(), Some(6));
        history.replace(3..3, "新").unwrap();
        assert_ne!(history.current.revision(), first_revision);
        assert_eq!(history.redo(), None);
    }

    #[test]
    fn snapshot_reads_exact_bytes_across_chunks_and_updates_mixed_line_endings() {
        let original = format!("{}\r\n乙\r丙\n", "甲".repeat(1500));
        let initial = EditSnapshot::new(&original, true);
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
        let mut history = EditHistory::new(EditSnapshot::new("", false));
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
