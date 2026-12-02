//! 可编辑正文中的光标和选区。位置均为去除 BOM 后的逻辑字节。

use std::{io, ops::Range};

use unicode_segmentation::{GraphemeCursor, GraphemeIncomplete, UnicodeSegmentation};
use vast::{DocumentOffset, Row, Session, WindowOffset, display_columns, display_columns_at};

#[cfg(test)]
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

    /// 横移按字素，纵移按当前布局中的行。连续纵移保留经过短行前的期望列。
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
            Motion::Up | Motion::Down if doc.word_wrap() => {
                let down = matches!(motion, Motion::Down);
                let visible = doc
                    .view()
                    .filter(|view| view.word_wrap && !doc.is_loading());
                let in_view = visible.and_then(|view| self.wrapped_neighbor(&view.rows, down));
                let neighbor = match in_view {
                    Some(neighbor) => Some(neighbor),
                    None => self.wrapped_neighbor(&doc.wrapped_caret_rows(self.head)?, down),
                };
                match neighbor {
                    Some((target, column)) => {
                        preferred = Some(column);
                        boundary(doc, target, Step::Floor)?
                    }
                    None if down => length(doc)?,
                    None => 0,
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

    /// 以当前视觉行的显示列为基准纵移；返回空时需补读相邻行或处理文首文末。
    fn wrapped_neighbor(&self, rows: &[Row], down: bool) -> Option<(u64, usize)> {
        let (index, column) = rows.iter().enumerate().find_map(|(index, row)| {
            row_cursor(row, self.head).map(|(column, _)| (index, column))
        })?;
        let neighbor = rows.get(if down {
            index + 1
        } else {
            index.checked_sub(1)?
        })?;
        let column = self.preferred_column.unwrap_or(column);
        let mut target = row_hit(neighbor, column as f32).caret;
        if neighbor.wraps_to_next() && target == neighbor.visible_document_range().end {
            // 续行首字节属于下一视觉行；较短的目标行把光标停在其末个字素。
            target = neighbor
                .text
                .grapheme_indices(true)
                .rev()
                .find_map(|(at, _)| neighbor.document_offset(WindowOffset(at)))?
                .0;
        }
        Some((target, column))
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

/// 视口文本已展开制表符，此处的每个 ASCII 字符都占一个显示格。
fn rendered_columns(text: &str) -> usize {
    if text.is_ascii() {
        text.len()
    } else {
        text.chars().map(display_columns).sum()
    }
}

/// 插入点按半格吸附，选词取指针下方的字素起点。展开的制表符共享一个源字节。
pub(super) fn row_hit(row: &Row, column: f32) -> RowHit {
    let mut left = 0;
    let mut right = 0;
    let mut start = row.start;
    for (at, cluster) in row.text.grapheme_indices(true) {
        right += rendered_columns(cluster);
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

/// 返回插入点的片段内显示列及其右侧文本；位置被裁掉或处于字符内部时返回空。
pub(super) fn row_cursor(row: &Row, offset: u64) -> Option<(usize, &str)> {
    let at = row.window_offset(DocumentOffset(offset))?;
    if row.wraps_to_next() && at.0 == row.text.len() {
        return None;
    }
    let (left, right) = row.text.split_at(at.0);
    Some((rendered_columns(left), right))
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
            (
                next - doc.edit_snapshot()?.encoding().try_encoded_len(ending)?,
                Some(ending),
            )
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
    let snapshot = doc.edit_snapshot()?;
    let end = snapshot.utf8_offset(next)?;
    let preceding = |distance| -> io::Result<Option<u8>> {
        let Some(at) = end.checked_sub(distance) else {
            return Ok(None);
        };
        let (chunk, base) = snapshot.utf8_chunk(at)?;
        Ok(Some(chunk.as_bytes()[(at - base) as usize]))
    };
    match (preceding(2)?, preceding(1)?) {
        (Some(b'\r'), Some(b'\n')) => Ok("\r\n"),
        (_, Some(b'\n')) => Ok("\n"),
        (_, Some(b'\r')) => Ok("\r"),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The indexed line is missing its preceding line break.",
        )),
    }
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
    let snapshot = doc.edit_snapshot()?;
    let at = snapshot.utf8_offset(offset)?;
    let len = snapshot.utf8_len();
    if (at == len && !matches!(step, Step::Previous)) || (at == 0 && !matches!(step, Step::Next)) {
        return snapshot.document_offset(at);
    }
    let mut cursor = GraphemeCursor::new(at as usize, len as usize, true);
    let mut lookup = if matches!(step, Step::Previous) {
        at.saturating_sub(1)
    } else {
        at
    };
    loop {
        let (chunk, base) = snapshot.utf8_chunk(lookup)?;
        let result = match step {
            Step::Floor | Step::Ceil => match cursor.is_boundary(chunk, base as usize) {
                Ok(true) => return snapshot.document_offset(cursor.cur_cursor() as u64),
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
            Step::Previous => cursor.prev_boundary(chunk, base as usize),
            Step::Next => cursor.next_boundary(chunk, base as usize),
        };
        match result {
            Ok(position) => {
                return snapshot.document_offset(position.unwrap_or(cursor.cur_cursor()) as u64);
            }
            Err(GraphemeIncomplete::NextChunk) => lookup = base + chunk.len() as u64,
            Err(GraphemeIncomplete::PrevChunk) => lookup = base - 1,
            Err(GraphemeIncomplete::PreContext(at)) => {
                let (previous, start) = snapshot.utf8_chunk(at as u64 - 1)?;
                cursor.provide_context(&previous[..at - start as usize], start as usize);
            }
            Err(GraphemeIncomplete::InvalidOffset) => return Err(invalid_utf8()),
        }
    }
}

/// 只读取两个逻辑位置之间的显示列，不为超长行分配连续字符串。
fn advance_columns(doc: &Session, range: Range<u64>, mut column: usize) -> io::Result<usize> {
    let snapshot = doc.edit_snapshot()?;
    let end = snapshot.utf8_offset(range.end)?;
    let mut at = snapshot.utf8_offset(range.start)?;
    while at < end {
        let (chunk, base) = snapshot.utf8_chunk(at)?;
        let text = &chunk[(at - base) as usize..chunk.len().min((end - base) as usize)];
        at += text.len() as u64;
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
    let snapshot = doc.edit_snapshot()?;
    let end = snapshot.utf8_offset(range.end)?;
    let mut start = snapshot.utf8_offset(range.start)?;
    let mut column = 0;
    while start < end {
        let (chunk, base) = snapshot.utf8_chunk(start)?;
        let text = &chunk[(start - base) as usize..chunk.len().min((end - base) as usize)];
        if text.is_ascii() && !text.as_bytes().contains(&b'\t') {
            if target < column + text.len() {
                let at = start + (target - column) as u64;
                return boundary(doc, snapshot.document_offset(at)?, Step::Floor);
            }
            column += text.len();
        } else {
            for (offset, ch) in text.char_indices() {
                let width = display_columns_at(ch, column);
                if target < column + width {
                    let at = snapshot.document_offset(start + offset as u64)?;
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
            assert_eq!(row_cursor(row, position).unwrap().0, column);
        }
        assert_eq!(row_cursor(row, 8), None);
    }

    #[test]
    fn wrapped_hit_and_caret_share_columns_but_only_the_next_row_owns_the_boundary() {
        let (_file, mut doc) = open("\t界e\u{301}x\r\n");
        doc.set_word_wrap(true);
        doc.navigate(vast::Navigation::Byte(0), 5, 6);
        let rows = doc.wrapped_caret_rows(0).unwrap();
        let (first, next) = (&rows[0], &rows[1]);
        assert!(first.wraps_to_next());
        assert!(next.is_wrap_continuation());
        assert_eq!(next.start, 4);
        for (row, column, caret, glyph) in [
            (first, 2.0, 1, Some(0)),
            (first, 5.0, 4, Some(1)),
            (first, 6.0, 4, None),
            (next, 0.4, 4, Some(4)),
            (next, 0.5, 7, Some(4)),
        ] {
            let hit = row_hit(row, column);
            assert_eq!((hit.caret, hit.glyph), (caret, glyph));
        }
        assert_eq!(row_cursor(first, 1), Some((4, "界")));
        assert_eq!(row_cursor(first, 4), None);
        assert_eq!(row_cursor(next, 4), Some((0, "e\u{301}x")));
        assert_eq!(row_cursor(next, 6), None);
        assert_eq!(row_cursor(next, 7), Some((1, "x")));
    }
}
