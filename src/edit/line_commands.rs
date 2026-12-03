//! 行命令只修改前缀，选区和编辑范围均使用原文件编码的字节坐标。
use std::{io, ops::Range};

use ropey::RopeSlice;

use super::{EditSnapshot, batch::exceeds_limit};
use crate::{
    Session,
    encoding::{INDENT, TAB_COLUMNS, display_columns_at},
};

impl EditSnapshot {
    /// 返回一基逻辑行的行尾。末行没有换行时返回空值，越界行号报错。
    pub fn line_ending(&self, number: u64) -> io::Result<Option<&'static str>> {
        let line = number
            .checked_sub(1)
            .and_then(|index| usize::try_from(index).ok())
            .and_then(|index| self.text.get_line(index))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "行号超出文档范围"))?;
        let mut bytes = line.bytes_at(line.len_bytes());
        Ok(match bytes.prev() {
            Some(b'\n') if bytes.prev() == Some(b'\r') => Some("\r\n"),
            Some(b'\n') => Some("\n"),
            Some(b'\r') => Some("\r"),
            _ => None,
        })
    }

    /// 生成替换选区的换行和缩进。只继承起点左侧的行首空白，超过原编码大小上限时报错。
    pub fn indented_newline(&self, selection: Range<u64>) -> io::Result<String> {
        if selection.start > selection.end {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "换行选区的起点超出终点",
            ));
        }
        let caret = self.checked_char_index(selection.start)?;
        self.checked_char_index(selection.end)?;
        let line = self.text.char_to_line(caret);
        // 末行没有自己的换行符，有前一行时沿用它的样式。
        let reference = if line > 0 && line + 1 == self.text.len_lines() {
            line
        } else {
            line + 1
        };
        let ending = self.line_ending(reference as u64)?.unwrap_or("\n");
        let start = self.text.line_to_char(line);
        let columns = self
            .text
            .slice(start..caret)
            .chars()
            .take_while(|ch| matches!(ch, ' ' | '\t'))
            .fold(0, |column, ch| column + display_columns_at(ch, column));
        // 旧文件可能以整行硬制表符缩进，展开前按原编码核对空间，避免为注定超限的输入分配内存。
        let new_bytes = (ending.len() + columns) as u64 * self.encoding.unit_bytes() as u64;
        if self.len() - (selection.end - selection.start) + new_bytes > self.capacity_bytes() {
            return Err(exceeds_limit());
        }
        let mut text = String::with_capacity(ending.len() + columns);
        text.push_str(ending);
        text.extend(std::iter::repeat_n(' ', columns));
        Ok(text)
    }

    /// 半开选区止于下一行行首时，该行留给下次编辑。空选区始终作用于光标所在行。
    fn selected_lines(&self, anchor: u64, head: u64) -> io::Result<Range<usize>> {
        let first = self.checked_char_index(anchor.min(head))?;
        let end = self.checked_char_index(anchor.max(head))?;
        let last = if first == end { end } else { end - 1 };
        Ok(self.text.char_to_line(first)..self.text.char_to_line(last) + 1)
    }

    /// 顺序枚举选中行及其首字符索引，行数不影响迭代器的额外存储。
    fn selected_rows(&self, lines: Range<usize>) -> impl Iterator<Item = (usize, RopeSlice<'_>)> {
        self.text.lines_at(lines.start).take(lines.len()).scan(
            self.text.line_to_char(lines.start),
            |start, line| {
                let current = *start;
                *start += line.len_chars();
                Some((current, line))
            },
        )
    }
}

/// 反缩进只删除第一个制表位内的空白；旧文件中空格后接硬制表符也能对齐。
fn outdent_width(line: RopeSlice<'_>) -> usize {
    let mut removed = 0;
    for byte in line.bytes().take(TAB_COLUMNS) {
        match byte {
            b' ' => removed += 1,
            b'\t' => return removed + 1,
            _ => break,
        }
    }
    removed
}

struct CommentPosition {
    indent: usize,
    marker_len: usize,
    blank: bool,
}

/// 注释符位于每行自身缩进之后，只连带去掉一个由命令插入的分隔空格。
fn comment_position(line: RopeSlice<'_>, prefix: &str) -> CommentPosition {
    let mut bytes = line.bytes().peekable();
    let mut indent = 0;
    while bytes.next_if(|ch| matches!(ch, b' ' | b'\t')).is_some() {
        indent += 1;
    }
    let blank = matches!(bytes.peek(), None | Some(b'\r' | b'\n'));
    let marker_len = if prefix.bytes().all(|ch| bytes.next() == Some(ch)) {
        prefix.len() + usize::from(bytes.next() == Some(b' '))
    } else {
        0
    };
    CommentPosition {
        indent,
        marker_len,
        blank,
    }
}

impl Session {
    /// Tab 在插入点写入四个空格；有选区时逐行调整。返回原方向的两个端点，失败保留原文。
    pub fn indent_lines(
        &mut self,
        anchor: u64,
        head: u64,
        outdent: bool,
    ) -> io::Result<(u64, u64)> {
        if !outdent && anchor == head {
            let caret = self.replace(head..head, INDENT)?;
            return Ok((caret, caret));
        }
        let snapshot = self.edit_snapshot()?;
        let lines = snapshot.selected_lines(anchor, head)?;
        let unit = snapshot.encoding.unit_bytes() as u64;
        if !outdent
            && snapshot.len() + lines.len() as u64 * TAB_COLUMNS as u64 * unit
                > snapshot.capacity_bytes()
        {
            return Err(exceeds_limit());
        }
        let edits = snapshot.selected_rows(lines).filter_map(|(start, line)| {
            let at = snapshot.char_offset(start);
            if outdent {
                let removed = outdent_width(line) as u64 * unit;
                (removed > 0).then_some(Ok((at..at + removed, "")))
            } else {
                Some(Ok((at..at, INDENT)))
            }
        });
        self.replace_ranges(edits, anchor, head)
    }

    /// 当所有参与的行都已注释时统一取消，否则统一增加一层；多行中的空白行保留原样。
    pub fn toggle_line_comment(&mut self, anchor: u64, head: u64) -> io::Result<(u64, u64)> {
        let Some(prefix) = self.line_comment_prefix() else {
            return Ok((anchor, head));
        };
        let snapshot = self.edit_snapshot()?;
        let lines = snapshot.selected_lines(anchor, head)?;
        let single_line = lines.len() == 1;
        let uncomment = snapshot.selected_rows(lines.clone()).all(|(_, line)| {
            let position = comment_position(line, prefix);
            (!single_line && position.blank) || position.marker_len > 0
        });
        let marker = format!("{prefix} ");
        let mut available = snapshot.capacity_bytes() - snapshot.len();
        let marker_bytes = marker.len() as u64 * snapshot.encoding.unit_bytes() as u64;
        let edits = snapshot.selected_rows(lines).filter_map(|(start, line)| {
            let position = comment_position(line, prefix);
            if position.blank && !single_line {
                return None;
            }
            let at = snapshot.char_offset(start + position.indent);
            if uncomment {
                let width = position.marker_len as u64 * snapshot.encoding.unit_bytes() as u64;
                Some(Ok((at..at + width, "")))
            } else if available >= marker_bytes {
                available -= marker_bytes;
                Some(Ok((at..at, marker.as_str())))
            } else {
                Some(Err(exceeds_limit()))
            }
        });
        self.replace_ranges(edits, anchor, head)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EDIT_LIMIT_BYTES, TextEncoding, edit::EditHistory};
    use std::{
        thread,
        time::{Duration, Instant},
    };

    #[test]
    fn newline_rejects_reversed_outside_or_partial_encoded_ranges() {
        let source = " \t🌊\r\n";
        for encoding in [
            TextEncoding::Utf8,
            TextEncoding::Utf16Le,
            TextEncoding::Gb18030,
        ] {
            let snapshot = EditSnapshot::new(source, encoding, false);
            let start = encoding.try_encoded_len(" \t").unwrap();
            let end = encoding.try_encoded_len(" \t🌊").unwrap();
            for range in [
                Range {
                    start: end,
                    end: start,
                },
                start + 1..end,
                start..start + 1,
                end..snapshot.len() + 1,
            ] {
                assert_eq!(
                    snapshot.indented_newline(range).unwrap_err().kind(),
                    io::ErrorKind::InvalidInput
                );
            }
            assert_eq!(snapshot.indented_newline(end..end).unwrap(), "\r\n    ");
        }
    }

    #[test]
    fn outdent_removes_only_the_first_hard_or_soft_tab_stop() {
        let source = "   \t\tA\n    \tB\n\t C\n   D\n    E\n     F";
        let expected = "\tA\n\tB\n C\nD\nE\n F";
        let mut session = Session::untitled(|| {}).unwrap();
        let end = session.replace(0..0, source).unwrap();
        assert_eq!(
            session.indent_lines(end, 0, true).unwrap(),
            (expected.len() as u64, 0)
        );
        assert_eq!(
            session.read_text(0..expected.len() as u64).unwrap(),
            expected
        );
    }

    #[test]
    fn comment_toggles_empty_lines_and_round_trips_mixed_comments() {
        let file = tempfile::Builder::new().suffix(".rs").tempfile().unwrap();
        let consumer = thread::current();
        let mut session = Session::open(file.path().into(), move || consumer.unpark()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !session.is_editable() {
            session.poll();
            assert!(session.error().is_none(), "{:?}", session.error());
            assert!(Instant::now() < deadline, "等待可编辑文档超时");
            thread::park_timeout(Duration::from_millis(10));
        }
        assert_eq!(session.toggle_line_comment(0, 0).unwrap(), (3, 3));
        assert_eq!(session.read_text(0..3).unwrap(), "// ");
        assert_eq!(session.toggle_line_comment(3, 3).unwrap(), (0, 0));
        let source = "  // 原注释\r\n \t\n代码\r";
        let expected = "  // // 原注释\r\n \t\n// 代码\r";
        let end = session.replace(0..0, source).unwrap();
        let (anchor, head) = session.toggle_line_comment(end, 0).unwrap();
        assert_eq!(session.read_text(0..anchor).unwrap(), expected);
        assert_eq!(session.toggle_line_comment(anchor, head).unwrap(), (end, 0));
        assert_eq!(session.read_text(0..end).unwrap(), source);
        assert_eq!(
            session.toggle_line_comment(end, end).unwrap(),
            (end + 3, end + 3)
        );
        assert_eq!(session.read_text(end..end + 3).unwrap(), "// ");
    }

    #[test]
    fn full_utf16_document_rejects_indentation_without_losing_redo_or_selection() {
        // 拼接共享的树根即可抵达真实编码上限，同时计入 BOM，不需要创建大文件。
        let mut snapshot = EditSnapshot::new("x", TextEncoding::Utf16Le, true);
        while snapshot.len() < EDIT_LIMIT_BYTES {
            snapshot.text.append(snapshot.text.clone());
        }
        snapshot.text.remove(0..1);
        let end = snapshot.len();
        let mut history = EditHistory::new(snapshot);
        let select = (end, end - 2);
        let deletion = history
            .current
            .prepare_ranges([Ok((end - 2..end, ""))], select.0, select.1)
            .unwrap();
        let next_positions = deletion.positions;
        deletion.commit(&mut history);
        assert_eq!(history.undo(), Some(end - 2..select.1));
        assert!(history.current.indented_newline(end..end).is_err());
        assert!(
            history
                .current
                .prepare_ranges([Ok((0..0, INDENT))], select.0, select.1)
                .is_err()
        );
        assert_eq!(history.current.revision(), 0);
        assert_eq!(history.current.utf8_text(select.1..select.0).unwrap(), "x");
        assert_eq!(history.redo(), Some(end - 2..next_positions.1));
    }
}
