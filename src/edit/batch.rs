//! 按原快照坐标顺序合并修改，多行命令只发布一个版本。GB 源码中未改动的字节直接复用。

use super::{EDIT_LIMIT_BYTES, EditHistory, EditSnapshot, HistoryChange, newline_bytes};
use std::{borrow::Cow, io, ops::Range};

pub(crate) struct PreparedEdit {
    pub(crate) positions: (u64, u64),
    revision: Option<(EditSnapshot, HistoryChange)>,
}

impl PreparedEdit {
    /// 检查通过的版本一次进入历史；空操作保留重做分支。
    pub(crate) fn commit(self, history: &mut EditHistory) -> Option<u64> {
        let (after, change) = self.revision?;
        let start = change.edit_start;
        history.commit(after, change);
        Some(start)
    }
}

struct Replacement<'a> {
    bytes: Range<u64>,
    chars: Range<usize>,
    text: Cow<'a, str>,
    gb: Vec<u8>,
}

impl Replacement<'_> {
    /// 批次扫描完毕后，每种编码仅重建一次受影响区间，区间外仍共享原树和原始字节块。
    fn apply(
        self,
        before: &EditSnapshot,
        previous_caret: u64,
        next_caret: u64,
    ) -> (EditSnapshot, HistoryChange) {
        let mut after = before.clone();
        let previous = before.text.slice(self.chars.clone());
        let mut changed_bytes = previous.len_bytes() as u64 + self.text.len() as u64;
        if before.encoding.is_gb() {
            // 保留别名的原始字节块与 UTF-8 树按各自的重建范围计入历史预算。
            changed_bytes += self.bytes.end - self.bytes.start + self.gb.len() as u64;
            after.gb = before.gb.replace(
                self.bytes.start as usize..self.bytes.end as usize,
                &self.gb,
                before.encoding,
            );
        }
        for chunk in previous.chunks() {
            let (lf, cr) = newline_bytes(chunk);
            after.lf_bytes -= lf;
            after.cr_bytes -= cr;
        }
        let (lf, cr) = newline_bytes(&self.text);
        after.lf_bytes += lf;
        after.cr_bytes += cr;
        let start = self.chars.start;
        after.text.remove(self.chars);
        after.text.insert(start, &self.text);
        (
            after,
            HistoryChange {
                edit_start: self.bytes.start,
                previous_caret,
                next_caret,
                changed_bytes,
            },
        )
    }
}

pub(super) fn exceeds_limit() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "编辑结果超过 64 MiB，已保留原文。",
    )
}

/// 区间以此前修改后的坐标表示，删除内的端点停在替换处，非空选区左端可包含行首新前缀。
fn map_position(point: u64, range: &Range<u64>, inserted: u64, stick_left: bool) -> u64 {
    if point < range.start || (point == range.start && stick_left) {
        point
    } else {
        range.start + inserted + point.saturating_sub(range.end)
    }
}

impl EditSnapshot {
    /// 文件头随保存写回，只有剩余额度可交给正文缩进、粘贴或替换。
    pub(super) fn capacity_bytes(&self) -> u64 {
        EDIT_LIMIT_BYTES - u64::from(self.has_bom) * self.encoding.bom().len() as u64
    }

    /// 原编码标量内部的位置可用于浏览，但不能用作修改或选区端点。
    pub(super) fn checked_char_index(&self, position: u64) -> io::Result<usize> {
        let index = self.char_index(position)?;
        if self.char_offset(index) != position {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "编辑位置切开了编码字符",
            ));
        }
        Ok(index)
    }

    /// 顺序读取旧版本上的修改，限制新正文长度并映射选区。失败或空操作都不改变任何活跃版本。
    pub(crate) fn prepare_ranges<'a>(
        &self,
        edits: impl IntoIterator<Item = io::Result<(Range<u64>, &'a str)>>,
        anchor: u64,
        head: u64,
    ) -> io::Result<PreparedEdit> {
        let anchor_index = self.checked_char_index(anchor)?;
        let head_index = if head == anchor {
            anchor_index
        } else {
            self.checked_char_index(head)?
        };
        // 单键输入的两个区间边界通常都在光标处，复用检查结果可省去 GB 索引的重复查找。
        let char_index_at = |byte| {
            if byte == anchor {
                Ok(anchor_index)
            } else if byte == head {
                Ok(head_index)
            } else {
                self.checked_char_index(byte)
            }
        };
        let capacity = self.capacity_bytes();
        let edits = edits.into_iter();
        let is_single = edits.size_hint().1 == Some(1);
        let mut replacement: Option<Replacement<'a>> = None;
        let mut encoded = Vec::new();
        let mut delta = 0_i64;
        let mut previous_end = 0;
        let mut positions = (anchor, head);
        for edit in edits {
            let (bytes, text) = edit?;
            if bytes.start < previous_end || bytes.start > bytes.end {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "编辑区间必须升序且不能重叠",
                ));
            }
            previous_end = bytes.end;
            let first = char_index_at(bytes.start)?;
            let last = if bytes.is_empty() {
                first
            } else {
                char_index_at(bytes.end)?
            };
            let chars = first..last;
            if self.text.slice(chars.clone()) == text {
                continue;
            }
            let start = bytes
                .start
                .checked_add_signed(delta)
                .expect("已验证的正文位置");
            // 单次输入已知整个尾部会保留，巨量粘贴可在申请 GB 编码缓冲前拒绝。
            let retained_tail = if is_single { self.len() - bytes.end } else { 0 };
            let available = capacity
                .checked_sub(start + retained_tail)
                .ok_or_else(exceeds_limit)?;
            // 新文本的原编码至少需要其 UTF-8 长度的四分之一，提前拒绝任意大的外部输入。
            let utf8_bytes = text.len() as u64;
            if utf8_bytes.div_ceil(4) > available || (utf8_bytes > available && text.is_ascii()) {
                return Err(exceeds_limit());
            }
            let inserted = if self.encoding.is_gb() {
                self.encoding.try_encode_into(text, &mut encoded)?;
                encoded.len() as u64
            } else {
                self.encoding.try_encoded_len(text)?
            };
            if inserted > available {
                return Err(exceeds_limit());
            }
            let removed = bytes.end - bytes.start;
            let mapped = start..start + removed;
            positions.0 = map_position(positions.0, &mapped, inserted, anchor < head);
            positions.1 = map_position(positions.1, &mapped, inserted, head < anchor);
            delta += inserted as i64 - removed as i64;
            if let Some(batch) = &mut replacement {
                // 按顺序追加两次改动之间的原文；每段只复制一次，内存按正文大小而非行数增长。
                let output = batch.text.to_mut();
                for chunk in self.text.slice(batch.chars.end..chars.start).chunks() {
                    output.push_str(chunk);
                }
                output.push_str(text);
                if self.encoding.is_gb() {
                    self.gb.append_range(
                        batch.bytes.end as usize..bytes.start as usize,
                        &mut batch.gb,
                    );
                    batch.gb.extend_from_slice(&encoded);
                }
                batch.chars.end = chars.end;
                batch.bytes.end = bytes.end;
            } else {
                replacement = Some(Replacement {
                    bytes,
                    chars,
                    text: Cow::Borrowed(text),
                    gb: std::mem::take(&mut encoded),
                });
            }
        }
        if self
            .len()
            .checked_add_signed(delta)
            .is_none_or(|len| len > capacity)
        {
            return Err(exceeds_limit());
        }
        let revision = replacement.map(|batch| batch.apply(self, head, positions.1));
        Ok(PreparedEdit {
            positions,
            revision,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TextEncoding;

    fn bytes(snapshot: &EditSnapshot) -> Vec<u8> {
        let mut output = Vec::new();
        snapshot.write_to(&mut output).unwrap();
        output
    }

    #[test]
    fn batch_preserves_gb_aliases_mixed_endings_reverse_selection_and_history() {
        let original = b"\x80\r\n  \xa2\xe3\n\t\xd6\xd0\r";
        let expected = b"// \x80\r\n  // \xa2\xe3\n\t// \xd6\xd0\r";
        for encoding in [TextEncoding::Gbk, TextEncoding::Gb18030] {
            let snapshot = EditSnapshot::from_bytes(original, encoding, false).unwrap();
            let mut history = EditHistory::new(snapshot);
            let edit = history
                .current
                .prepare_ranges(
                    [Ok((0..0, "// ")), Ok((5..5, "// ")), Ok((9..9, "// "))],
                    original.len() as u64,
                    0,
                )
                .unwrap();
            assert_eq!(edit.positions, (expected.len() as u64, 0));
            assert_eq!(edit.commit(&mut history), Some(0));
            assert_eq!(bytes(&history.current), expected);
            assert_eq!(
                history.current.file_format().line_ending,
                crate::LineEnding::Mixed
            );
            assert_eq!(history.undo(), Some(0..0));
            assert_eq!(bytes(&history.current), original);
            assert_eq!(history.undo(), None);
            assert_eq!(history.redo(), Some(0..0));
            assert_eq!(bytes(&history.current), expected);
        }
    }

    #[test]
    fn invalid_late_edit_or_scanning_error_keeps_the_current_version_and_redo_branch() {
        let snapshot = EditSnapshot::new("甲乙", TextEncoding::Gbk, false);
        let mut history = EditHistory::new(snapshot);
        let edit = history
            .current
            .prepare_ranges([Ok((0..0, "    "))], 0, 0)
            .unwrap();
        assert_eq!(edit.positions, (4, 4));
        assert_eq!(edit.commit(&mut history), Some(0));
        assert_eq!(history.undo(), Some(0..0));
        for edits in [
            [Ok((0..0, "x")), Ok((3..4, ""))],
            [Ok((0..2, "")), Ok((0..0, "x"))],
            [Ok((0..0, "x")), Ok((4..4, "🌊"))],
            [Ok((0..0, "x")), Err(io::Error::other("行前缀读取失败"))],
        ] {
            assert!(history.current.prepare_ranges(edits, 0, 4).is_err());
        }
        assert!(
            history
                .current
                .prepare_ranges([Ok((0..0, "x"))], 1, 4)
                .is_err()
        );
        let empty = history
            .current
            .prepare_ranges([Ok((0..2, "甲"))], 2, 2)
            .unwrap();
        assert_eq!(empty.commit(&mut history), None);
        assert_eq!(history.current.revision(), 0);
        assert_eq!(history.redo(), Some(0..4));
    }

    #[test]
    fn utf16_batch_maps_selection_to_encoded_offsets_and_keeps_bom() {
        for encoding in [TextEncoding::Utf16Le, TextEncoding::Utf16Be] {
            let snapshot = EditSnapshot::new("    中\r\n  🌊", encoding, true);
            let mut history = EditHistory::new(snapshot);
            let edit = history
                .current
                .prepare_ranges([Ok((0..8, "")), Ok((14..18, ""))], 4, 22)
                .unwrap();
            assert_eq!(edit.positions, (0, 10));
            edit.commit(&mut history);
            assert_eq!(
                bytes(&history.current),
                bytes(&EditSnapshot::new("中\r\n🌊", encoding, true))
            );
            assert_eq!(history.undo(), Some(0..22));
            assert_eq!(history.redo(), Some(0..10));
        }
    }
}
