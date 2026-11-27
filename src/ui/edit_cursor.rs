//! 可编辑 UTF-8 正文中的光标和选区。位置均为去除 BOM 后的逻辑字节。

use std::{io, ops::Range};

use unicode_segmentation::{GraphemeCursor, GraphemeIncomplete, UnicodeSegmentation};
use vast::{Row, Session, WindowOffset, display_columns, display_columns_at};

const WINDOW: u64 = 8 * 1024;

#[derive(Clone, Copy)]
pub(super) enum Motion {
    Left,
    Right,
    Up,
    Down,
    LineStart,
    LineEnd,
    DocumentStart,
    DocumentEnd,
}

#[derive(Clone, Default)]
pub(super) struct Cursor {
    pub(super) anchor: u64,
    pub(super) head: u64,
    pub(super) positioned: bool,
    preferred_column: Option<usize>,
}

impl Cursor {
    /// 选区方向由两个端点保留，读取和替换统一使用升序的半开区间。
    pub(super) fn selection(&self) -> Range<u64> {
        self.anchor.min(self.head)..self.head.max(self.anchor)
    }

    /// 已知合法插入点可以直接恢复。普通定位重新确定下一次纵移的首选列。
    pub(super) fn place(&mut self, byte: u64, extend: bool) {
        self.positioned = true;
        if !extend {
            self.anchor = byte;
        }
        self.head = byte;
        self.preferred_column = None;
    }

    /// 任意字节定位先回到所在字素开头，避免水平裁切或搜索起点切开组合字符。
    pub(super) fn place_at(&mut self, doc: &Session, byte: u64, extend: bool) -> io::Result<()> {
        let target = boundary(doc, byte, Step::Floor)?;
        self.place(target, extend);
        Ok(())
    }

    /// 插入后右侧原文可能与新字符组成一个字素，光标应落在完整字素之后。
    pub(super) fn after_edit(&mut self, doc: &Session, byte: u64) -> io::Result<()> {
        self.place(boundary(doc, byte, Step::Ceil)?, false);
        Ok(())
    }

    pub(super) fn select_all(&mut self, len: u64) {
        self.anchor = 0;
        self.place(len, true);
    }

    /// 沿字素或逻辑行移动。连续上下移动保留期望显示列，经过较短行时仍能回到原列。
    pub(super) fn move_by(
        &mut self,
        doc: &Session,
        motion: Motion,
        extend: bool,
    ) -> io::Result<()> {
        let selected = self.selection();
        let mut preferred = None;
        let target = match motion {
            Motion::Left if !extend && !selected.is_empty() => selected.start,
            Motion::Right if !extend && !selected.is_empty() => selected.end,
            Motion::Left => boundary(doc, self.head, Step::Previous)?,
            Motion::Right => boundary(doc, self.head, Step::Next)?,
            Motion::DocumentStart => 0,
            Motion::DocumentEnd => length(doc)?,
            Motion::LineStart | Motion::LineEnd => {
                let line = Line::containing(doc, self.head)?;
                if matches!(motion, Motion::LineStart) {
                    line.start
                } else {
                    line.end
                }
            }
            Motion::Up | Motion::Down => {
                let line = Line::containing(doc, self.head)?;
                let next = if matches!(motion, Motion::Up) {
                    line.number.saturating_sub(1)
                } else {
                    line.number + 1
                };
                if next == 0 {
                    0
                } else if next > line.count {
                    length(doc)?
                } else {
                    let column = match self.preferred_column {
                        Some(column) => column,
                        None => advance_columns(doc, line.start..self.head, 0)?,
                    };
                    let target = Line::by_number(doc, next, line.count)?;
                    preferred = Some(column);
                    byte_at_column(doc, target.start..target.end, column)?
                }
            }
        };
        self.place(target, extend);
        self.preferred_column = preferred;
        Ok(())
    }

    /// 退格和向前删除优先作用于选区，否则返回一个完整字素；在端点返回空区间。
    pub(super) fn deletion(&self, doc: &Session, backward: bool) -> io::Result<Range<u64>> {
        let selected = self.selection();
        if !selected.is_empty() {
            return Ok(selected);
        }
        if backward {
            Ok(boundary(doc, self.head, Step::Previous)?..self.head)
        } else {
            Ok(self.head..boundary(doc, self.head, Step::Next)?)
        }
    }

    /// 新行沿用替换起点所在行的行尾；最后一行取前一行的行尾，没有样本时使用 LF。
    pub(super) fn newline(&self, doc: &Session) -> io::Result<&'static str> {
        let line = Line::containing(doc, self.selection().start)?;
        if let Some(ending) = line.ending {
            Ok(ending)
        } else if line.start > 0 {
            ending_before(doc, line.start)
        } else {
            Ok("\n")
        }
    }
}

pub(super) struct RowHit {
    pub(super) caret: u64,
    pub(super) glyph: Option<u64>,
}

/// 插入点按半格吸附，选词取指针下方的字素起点。展开的制表符共享一个源字节。
pub(super) fn row_hit(row: &Row, column: f32) -> RowHit {
    let mut left = 0;
    let mut right = 0;
    let mut start = row.start;
    for (at, cluster) in row.text.grapheme_indices(true) {
        right += cluster.chars().map(display_columns).sum::<usize>();
        if let Some(end) = row.document_offset(WindowOffset(at + cluster.len())) {
            if column < right as f32 {
                return RowHit {
                    caret: if column < (left + right) as f32 / 2.0 {
                        start
                    } else {
                        end.0
                    },
                    glyph: Some(start),
                };
            }
            start = end.0;
            left = right;
        }
    }
    RowHit {
        caret: start,
        glyph: row.right_preview.map(|_| start),
    }
}

/// 返回插入点相对于绘制片段原点的列，超出横向可见片段时返回空。
pub(super) fn row_column(row: &Row, offset: u64) -> Option<usize> {
    let end = row.document_offset(WindowOffset(row.text.len()))?.0;
    if !(row.start..=end).contains(&offset) {
        return None;
    }
    let mut column = 0;
    for (at, ch) in row.text.char_indices() {
        if row
            .document_offset(WindowOffset(at))
            .is_some_and(|pos| pos.0 == offset)
        {
            return Some(column);
        }
        column += display_columns(ch);
    }
    (offset == end).then_some(column)
}

fn not_ready() -> io::Error {
    io::Error::new(
        io::ErrorKind::WouldBlock,
        "The document or line index is not ready yet.",
    )
}

fn invalid_utf8() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "The edit range contains invalid UTF-8.",
    )
}

fn length(doc: &Session) -> io::Result<u64> {
    doc.length().ok_or_else(not_ready)
}

struct Line {
    number: u64,
    count: u64,
    start: u64,
    end: u64,
    ending: Option<&'static str>,
}

impl Line {
    fn containing(doc: &Session, byte: u64) -> io::Result<Self> {
        let count = doc.edit_snapshot()?.line_count();
        let number = doc.line_number(byte)?.ok_or_else(not_ready)?;
        Self::by_number(doc, number, count)
    }

    fn by_number(doc: &Session, number: u64, count: u64) -> io::Result<Self> {
        let start = doc.line_start(number)?.ok_or_else(not_ready)?;
        let (end, ending) = if number < count {
            let next = doc.line_start(number + 1)?.ok_or_else(not_ready)?;
            let ending = ending_before(doc, next)?;
            (next - ending.len() as u64, Some(ending))
        } else {
            (length(doc)?, None)
        };
        Ok(Self {
            number,
            count,
            start,
            end,
            ending,
        })
    }
}

fn ending_before(doc: &Session, next: u64) -> io::Result<&'static str> {
    let bytes = doc.read_bytes(next.saturating_sub(2)..next)?;
    match bytes.as_slice() {
        [.., b'\r', b'\n'] => Ok("\r\n"),
        [.., b'\n'] => Ok("\n"),
        [.., b'\r'] => Ok("\r"),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The indexed line is missing its preceding line break.",
        )),
    }
}

/// 两端按 UTF-8 标量向内收紧；调用者以返回的真实块端点续读，避免切页丢字符。
fn window(doc: &Session, range: Range<u64>) -> io::Result<(u64, String)> {
    let mut bytes = doc.read_bytes(range.clone())?;
    if bytes.len() as u64 != range.end - range.start {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "Could not read the entire edit range.",
        ));
    }
    let mut start = range.start;
    if start != 0 {
        let skip = bytes.iter().take_while(|&&b| b & 0xc0 == 0x80).count();
        if skip > 3 {
            return Err(invalid_utf8());
        }
        bytes.drain(..skip);
        start += skip as u64;
    }
    if let Err(error) = std::str::from_utf8(&bytes) {
        if error.error_len().is_some() || range.end == length(doc)? {
            return Err(invalid_utf8());
        }
        bytes.truncate(error.valid_up_to());
    }
    String::from_utf8(bytes)
        .map(|text| (start, text))
        .map_err(|_| invalid_utf8())
}

#[derive(Clone, Copy)]
enum Step {
    Floor,
    Ceil,
    Previous,
    Next,
}

/// 字素可跨越任意多块；使用分段游标只为实际需要的前后文续读，普通左右键只读附近一块。
fn boundary(doc: &Session, offset: u64, mut step: Step) -> io::Result<u64> {
    let len = length(doc)?;
    if offset > len {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The cursor is outside the document.",
        ));
    }
    if (offset == len && !matches!(step, Step::Previous))
        || (offset == 0 && !matches!(step, Step::Next))
    {
        return Ok(offset);
    }
    let (mut start, mut text) = window(
        doc,
        offset.saturating_sub(WINDOW / 2)..(offset + WINDOW / 2).min(len),
    )?;
    let mut local = (offset - start) as usize;
    while !text.is_char_boundary(local) {
        local -= 1;
    }
    let mut cursor = GraphemeCursor::new(start as usize + local, len as usize, true);
    loop {
        let result = match step {
            Step::Floor | Step::Ceil => match cursor.is_boundary(&text, start as usize) {
                Ok(true) => return Ok(cursor.cur_cursor() as u64),
                Ok(false) => {
                    step = if matches!(step, Step::Floor) {
                        Step::Previous
                    } else {
                        Step::Next
                    };
                    continue;
                }
                Err(need) => Err(need),
            },
            Step::Previous => cursor.prev_boundary(&text, start as usize),
            Step::Next => cursor.next_boundary(&text, start as usize),
        };
        match result {
            Ok(Some(at)) => return Ok(at as u64),
            Ok(None) => return Ok(cursor.cur_cursor() as u64),
            Err(GraphemeIncomplete::NextChunk) => {
                let next = start + text.len() as u64;
                (start, text) = window(doc, next..(next + WINDOW).min(len))?;
            }
            Err(GraphemeIncomplete::PrevChunk) => {
                (start, text) = window(doc, start.saturating_sub(WINDOW)..start)?;
            }
            Err(GraphemeIncomplete::PreContext(at)) => {
                let at = at as u64;
                let (base, prefix) = window(doc, at.saturating_sub(WINDOW)..at)?;
                cursor.provide_context(&prefix, base as usize);
            }
            Err(GraphemeIncomplete::InvalidOffset) => return Err(invalid_utf8()),
        }
    }
}

/// 只读取两个逻辑位置之间的显示列，不为超长行分配连续字符串。
fn advance_columns(doc: &Session, range: Range<u64>, mut column: usize) -> io::Result<usize> {
    let mut start = range.start;
    while start < range.end {
        let (_, text) = window(doc, start..(start + WINDOW).min(range.end))?;
        if text.is_empty() {
            return Err(invalid_utf8());
        }
        start += text.len() as u64;
        if text.is_ascii() && !text.as_bytes().contains(&b'\t') {
            column += text.len();
        } else {
            for ch in text.chars() {
                column += display_columns_at(ch, column);
            }
        }
    }
    Ok(column)
}

/// 先按显示格定位，再在完整字素的两端取离目标列更近的一端。
fn byte_at_column(doc: &Session, range: Range<u64>, target: usize) -> io::Result<u64> {
    let mut start = range.start;
    let mut column = 0;
    while start < range.end {
        let (_, text) = window(doc, start..(start + WINDOW).min(range.end))?;
        if text.is_empty() {
            return Err(invalid_utf8());
        }
        if text.is_ascii() && !text.as_bytes().contains(&b'\t') {
            if target < column + text.len() {
                let at = start + (target - column) as u64;
                return boundary(doc, at, Step::Floor);
            }
            column += text.len();
        } else {
            for (offset, ch) in text.char_indices() {
                let width = display_columns_at(ch, column);
                if target < column + width {
                    let at = start + offset as u64;
                    let left = boundary(doc, at, Step::Floor)?;
                    let right = boundary(doc, left, Step::Next)?;
                    let left_col = column - advance_columns(doc, left..at, 0)?;
                    let right_col = advance_columns(doc, left..right, left_col)?;
                    return Ok(if target - left_col < right_col - target {
                        left
                    } else {
                        right
                    });
                }
                column += width;
            }
        }
        start += text.len() as u64;
    }
    Ok(range.end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::Write,
        thread,
        time::{Duration, Instant},
    };
    use tempfile::NamedTempFile;

    fn open(text: &str) -> (NamedTempFile, Session) {
        let mut file = NamedTempFile::new().unwrap();
        file.write_all(text.as_bytes()).unwrap();
        let mut doc = Session::open(file.path().to_owned(), || {}).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            doc.poll();
            assert!(doc.error().is_none(), "{:?}", doc.error());
            if doc.view().is_some() && doc.line_count().is_some() {
                return (file, doc);
            }
            assert!(Instant::now() < deadline, "等待编辑视口超时");
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn cursor_deletes_and_extends_by_whole_graphemes_including_crlf() {
        let text = "e\u{301}中👩‍💻\r\n🇨🇳";
        let (_file, doc) = open(text);
        let mut cursor = Cursor::default();
        assert_eq!(cursor.deletion(&doc, true).unwrap(), 0..0);
        for (start, cluster) in text.grapheme_indices(true) {
            let range = start as u64..(start + cluster.len()) as u64;
            assert_eq!(cursor.deletion(&doc, false).unwrap(), range);
            cursor.move_by(&doc, Motion::Right, true).unwrap();
            assert_eq!(cursor.selection(), range);
            assert_eq!(cursor.deletion(&doc, true).unwrap(), range);
            cursor.move_by(&doc, Motion::Right, false).unwrap();
            assert_eq!(cursor.selection(), range.end..range.end);
            assert_eq!(cursor.deletion(&doc, true).unwrap(), range);
        }
        let len = text.len() as u64;
        assert_eq!(cursor.deletion(&doc, false).unwrap(), len..len);
        assert!(cursor.place_at(&doc, len + 1, false).is_err());
        assert_eq!(cursor.head, len);
        cursor.place_at(&doc, 2, false).unwrap();
        assert_eq!(cursor.head, 0);
        let lf = text.find('\n').unwrap() as u64;
        cursor.place_at(&doc, lf, false).unwrap();
        assert_eq!(cursor.head, lf - 1);
    }

    #[test]
    fn grapheme_crossing_many_utf8_windows_still_has_one_boundary() {
        let mut text = "a".repeat(WINDOW as usize + 3);
        let start = text.len() as u64;
        text.push('e');
        text.push_str(&"\u{301}".repeat(WINDOW as usize * 2));
        let end = text.len() as u64;
        text.push_str("👩‍💻\r\n");
        let (_file, doc) = open(&text);
        assert_eq!(boundary(&doc, start, Step::Next).unwrap(), end);
        assert_eq!(boundary(&doc, end, Step::Previous).unwrap(), start);
        assert_eq!(
            boundary(&doc, (start + end) / 2, Step::Floor).unwrap(),
            start
        );
        assert_eq!(boundary(&doc, end + 4, Step::Floor).unwrap(), end);
    }

    #[test]
    fn vertical_motion_uses_screen_columns_and_remembers_the_column_across_short_lines() {
        let text = "\t界a\r\nx\n1234567\rZ";
        let (_file, doc) = open(text);
        let mut cursor = Cursor::default();
        cursor.place(4, false);
        assert_eq!(cursor.newline(&doc).unwrap(), "\r\n");
        cursor.move_by(&doc, Motion::Down, false).unwrap();
        assert_eq!(cursor.head, text.find("x\n").unwrap() as u64 + 1);
        assert_eq!(cursor.newline(&doc).unwrap(), "\n");
        cursor.move_by(&doc, Motion::Down, false).unwrap();
        assert_eq!(cursor.head, text.find("7\r").unwrap() as u64);
        cursor.move_by(&doc, Motion::Up, false).unwrap();
        cursor.move_by(&doc, Motion::Up, false).unwrap();
        assert_eq!(cursor.head, 4);
        cursor.move_by(&doc, Motion::LineStart, false).unwrap();
        assert_eq!(cursor.head, 0);
        cursor.move_by(&doc, Motion::LineEnd, false).unwrap();
        assert_eq!(cursor.head, 5);
        cursor.move_by(&doc, Motion::DocumentEnd, false).unwrap();
        assert_eq!(cursor.newline(&doc).unwrap(), "\r");
        cursor.move_by(&doc, Motion::DocumentStart, true).unwrap();
        assert_eq!(cursor.selection(), 0..text.len() as u64);
        let (_file, single) = open("");
        assert_eq!(Cursor::default().newline(&single).unwrap(), "\n");
    }

    #[test]
    fn clicking_the_display_grid_cannot_split_a_tab_a_wide_or_a_combining_character() {
        let (_file, doc) = open("\t中e\u{301}\n");
        let row = &doc.view().unwrap().rows[0];
        for (column, position) in [
            (0.2, 0),
            (1.9, 0),
            (2.1, 1),
            (4.9, 1),
            (5.1, 4),
            (6.4, 4),
            (6.6, 7),
            (90.0, 7),
        ] {
            assert_eq!(row_hit(row, column).caret, position, "列 {column}");
        }
        for (position, column) in [(0, 0), (1, 4), (4, 6), (7, 7)] {
            assert_eq!(row_column(row, position), Some(column));
        }
        assert_eq!(row_column(row, 8), None);
    }
}
