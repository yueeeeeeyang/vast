//! 每行按同一显示列投影。稀疏检查点仅属于当前视口，原文件仍按页读取。

use super::{CHAR_CONTEXT, MAX_COLUMNS, Row, View, aligned};
use crate::{document::PageCache, encoding, position::WindowOffset};
use std::{collections::HashMap, io, ops::Range};

const BLOCK: usize = 4096;
const BATCH: usize = 16;
const MAX_POINTS: usize = 256;

#[derive(Clone, Copy, Debug)]
struct Point {
    byte: u64,
    column: u64,
}

/// 长行宽度可渐进确认；最近一次定位的检查点使相邻横滚无需从行首重扫。
struct LineWidth {
    checkpoints: Vec<Point>,
    frontier: Point,
    cursor: Point,
    end: Option<u64>,
    stride: u64,
    used: bool,
    visible_bytes: Range<u64>,
}

impl LineWidth {
    fn new(base: u64, row: &Row) -> Self {
        let first = Point {
            byte: base,
            column: 0,
        };
        let frontier = if base == row.origin {
            Point {
                byte: base + row.measured_bytes as u64,
                column: row.measured_width,
            }
        } else {
            first
        };
        Self {
            checkpoints: vec![first],
            end: row.end,
            frontier,
            cursor: first,
            stride: BLOCK as u64,
            used: true,
            visible_bytes: base..base,
        }
    }

    fn record(&mut self, point: Point) {
        if point.byte - self.checkpoints.last().expect("行首始终有一个检查点").byte < self.stride
        {
            return;
        }
        if self.checkpoints.len() == MAX_POINTS {
            self.checkpoints = self.checkpoints.iter().step_by(2).copied().collect();
            self.stride *= 2;
        }
        self.checkpoints.push(point);
    }

    /// 只跨过同一行的完整字符。多预读一个标量可覆盖页尾的字符或代理对。
    fn advance(
        &mut self,
        cache: &mut PageCache,
        from: Point,
        goal: u64,
    ) -> io::Result<(Point, bool)> {
        let end = self.end.unwrap_or(cache.len());
        let size = (end - from.byte).min((BLOCK + CHAR_CONTEXT) as u64) as usize;
        let bytes = cache.read(from.byte, size)?;
        let encoding = cache.encoding();
        let terminator = encoding.find_break(&bytes);
        let length = terminator.unwrap_or(bytes.len());
        if terminator.is_some() || from.byte + length as u64 == end {
            self.end = Some(from.byte + length as u64);
        }
        let (used, column) = encoding.measure(&bytes[..length], BLOCK, from.column, goal);
        let point = Point {
            byte: from.byte + used as u64,
            column,
        };
        Ok((
            point,
            used < length.min(BLOCK) || column == goal || self.end == Some(point.byte),
        ))
    }

    fn extend(&mut self, cache: &mut PageCache, goal: u64) -> io::Result<()> {
        for _ in 0..BATCH {
            if self.frontier.column >= goal || self.end == Some(self.frontier.byte) {
                break;
            }
            let (next, _) = self.advance(cache, self.frontier, u64::MAX)?;
            self.record(next);
            self.frontier = next;
        }
        Ok(())
    }

    /// 目标处于宽字或制表符中间时，返回该字符的实际列和起点，交给绘制层裁切。
    fn locate(&mut self, cache: &mut PageCache, target: u64) -> io::Result<(Point, bool)> {
        let index = self.checkpoints.partition_point(|p| p.column <= target);
        let mut point = self.checkpoints[index.saturating_sub(1)];
        for candidate in [self.cursor, self.frontier] {
            if candidate.column <= target && candidate.byte > point.byte {
                point = candidate;
            }
        }
        for _ in 0..BATCH {
            if point.column == target || self.end == Some(point.byte) {
                self.cursor = point;
                return Ok((point, true));
            }
            let (next, ready) = self.advance(cache, point, target)?;
            point = next;
            if ready {
                self.cursor = point;
                return Ok((point, true));
            }
        }
        self.cursor = point;
        Ok((point, false))
    }
}

struct Fragment {
    row_origin: u64,
    anchor: u64,
    base: u64,
    default_column: u64,
    more_left: bool,
    prefix_combining_marks: usize,
}

impl Fragment {
    /// 左侧尚有未探测的字节但本块全为零宽字符时，保留一步横滚来请求前一块。
    fn left_step(&self) -> u64 {
        u64::from(self.more_left && self.default_column == 0)
    }
}

/// 文件中间的字节跳转先建立可解码的局部列原点；向左抵达边缘时再向前扩一块。
fn preceding(cache: &mut PageCache, anchor: u64) -> io::Result<Fragment> {
    let base = aligned(cache, anchor.saturating_sub(BLOCK as u64))?;
    let bytes = cache.read(base, (anchor - base) as usize)?;
    let encoding = cache.encoding();
    let separator = encoding.rfind_break(&bytes);
    let at = separator.map_or(0, |n| n + encoding.unit_bytes());
    let prefix = &bytes[at..];
    let prefix_combining_marks = if encoding == encoding::TextEncoding::Utf8 && prefix.is_ascii() {
        0
    } else {
        encoding
            .units(prefix)
            .filter(|unit| encoding::display_columns(unit.glyph) == 0)
            .count()
    };
    let (_, width) = encoding.measure(prefix, prefix.len(), 0, u64::MAX);
    Ok(Fragment {
        row_origin: anchor,
        anchor,
        base: base + at as u64,
        default_column: width,
        more_left: base > 0 && separator.is_none(),
        prefix_combining_marks,
    })
}

#[derive(Default)]
pub(crate) struct HorizontalLayout {
    lines: HashMap<u64, LineWidth>,
    fragment: Option<Fragment>,
    previous_offset: u64,
    previous_columns: usize,
    widest_columns: u64,
}

impl HorizontalLayout {
    /// 确定居中目标的横向列。命中已在屏内时保留横向位置，超长行只测量目标附近的字节。
    pub(crate) fn reveal_byte(
        &mut self,
        cache: &mut PageCache,
        view: &View,
        target: u64,
        columns: usize,
    ) -> io::Result<u64> {
        let target = aligned(cache, target)?;
        let Some(row) = view.rows.iter().rev().find(|row| row.origin <= target) else {
            return Ok(self.previous_offset);
        };
        if row.end.is_some_and(|end| target > end) {
            return Ok(self.previous_offset);
        }
        let columns = columns.clamp(1, MAX_COLUMNS);
        let base = self
            .fragment
            .as_ref()
            .filter(|f| f.row_origin == row.origin)
            .map_or(row.origin, |f| f.base);
        if columns >= self.previous_columns
            && self
                .lines
                .get(&base)
                .is_some_and(|width| width.visible_bytes.contains(&target))
        {
            // 同一超长行内的下一处命中已经露出时，沿用原来的局部列原点。
            return Ok(self.previous_offset);
        }
        let mut fragment = preceding(cache, target)?;
        if !fragment.more_left && fragment.base > row.origin {
            // 新导航打断补屏时，可见的最后一行可能是目标行前面的未读完的长行。
            return Ok(self.previous_offset);
        }
        fragment.row_origin = row.origin;
        let previous = self.previous_offset;
        let column = fragment.default_column + fragment.left_step();
        let visible = !fragment.more_left
            && fragment.prefix_combining_marks < columns
            && (previous..previous.saturating_add(columns as u64)).contains(&column);
        self.fragment = Some(fragment);
        Ok(if visible { previous } else { column })
    }

    /// 已确认的横轴用于所有可见行。空目标恢复字节跳转的局部列，未完成的远跳可分批重试。
    pub(crate) fn project(
        &mut self,
        cache: &mut PageCache,
        view: &mut View,
        horizontal: Option<u64>,
        columns: usize,
    ) -> io::Result<()> {
        let columns = columns.clamp(1, MAX_COLUMNS);
        let keep_fragment = horizontal.is_some()
            && self.fragment.as_ref().is_some_and(|fragment| {
                view.rows
                    .iter()
                    .any(|row| row.origin == fragment.row_origin)
            });
        if !keep_fragment {
            self.fragment = if view
                .rows
                .first()
                .is_some_and(|row| row.source_continues_left)
            {
                Some(preceding(cache, view.anchor)?)
            } else {
                None
            };
        }

        let left_step = self.fragment.as_ref().map_or(0, Fragment::left_step);
        let mut target = horizontal
            .unwrap_or_else(|| self.fragment.as_ref().map_or(0, |f| f.default_column) + left_step);
        if let Some(fragment) = &mut self.fragment
            && horizontal.is_some()
            && fragment.more_left
            && target <= columns as u64
            && target < self.previous_offset
        {
            let before = preceding(cache, fragment.base)?;
            fragment.base = before.base;
            fragment.default_column += before.default_column;
            fragment.more_left = before.more_left;
            fragment.prefix_combining_marks = fragment
                .prefix_combining_marks
                .saturating_add(before.prefix_combining_marks);
            target += before.default_column;
        }
        let target = target.saturating_sub(left_step);
        let left_step = self.fragment.as_ref().map_or(0, Fragment::left_step);
        for width in self.lines.values_mut() {
            width.used = false;
        }
        let mut pending = false;
        for row in &mut view.rows {
            let fragment = self
                .fragment
                .as_ref()
                .filter(|f| f.row_origin == row.origin);
            let base = fragment.map_or(row.origin, |fragment| fragment.base);
            let width = self
                .lines
                .entry(base)
                .or_insert_with(|| LineWidth::new(base, row));
            width.used = true;
            if let Some(end) = row.end {
                width.end = Some(end);
            }
            let room = target.saturating_add(2 * columns as u64);
            width.extend(cache, room)?;
            let more = width.end != Some(width.frontier.byte);
            row.width_columns = if more {
                width.frontier.column.max(columns as u64 + 1)
            } else {
                width.frontier.column
            };
            if let Some(fragment) = fragment
                && (fragment.prefix_combining_marks >= columns || left_step > 0)
            {
                // 若前缀中的组合符可能耗尽解码预算，允许从精确锚点开始显示。
                // 仍保留完整的左侧行程，用户可随时横滚回跳转位置之前。
                row.width_columns = row
                    .width_columns
                    .max(fragment.default_column + columns as u64);
            }
            self.widest_columns = self.widest_columns.max(row.width_columns);
            row.width_columns += left_step;
            pending |=
                target > 0 && more && width.frontier.column < target.saturating_add(columns as u64);
        }
        self.lines.retain(|_, width| width.used);
        let maximum = self.widest_columns.saturating_sub(columns as u64);
        let displayed = target.min(maximum);
        view.horizontal_offset = displayed + left_step;
        view.horizontal_max = maximum + left_step;
        view.horizontal_pending = pending;
        self.previous_offset = view.horizontal_offset;
        self.previous_columns = columns;
        for row in &mut view.rows {
            let fragment = self
                .fragment
                .as_ref()
                .filter(|f| f.row_origin == row.origin);
            let base = fragment.map_or(row.origin, |fragment| fragment.base);
            let width = self.lines.get_mut(&base).expect("可见行刚完成宽度测量");
            if displayed == 0
                && base == row.origin
                && row.start == row.origin
                && row.leading_clip == 0
                && !fragment.is_some_and(|f| f.default_column == 0 && f.anchor != base)
            {
                let end = row
                    .document_offset(WindowOffset(row.text.len()))
                    .expect("行末是有效的解码边界");
                width.visible_bytes = row.start..end.0;
                continue;
            }
            let (point, ready) = match fragment {
                // 组合字符使多个字节边界共用同一列，精确锚点优先于按列反查。
                Some(fragment) if displayed == fragment.default_column => (
                    Point {
                        byte: fragment.anchor,
                        column: displayed,
                    },
                    true,
                ),
                _ => width.locate(cache, displayed)?,
            };
            let unknown_prefix = fragment.map_or(row.source_continues_left, |part| part.more_left);
            row.first_display_column = (!unknown_prefix).then_some(point.column);
            view.horizontal_pending |= !ready;
            let limit = (8 * columns + 32) as u64;
            let length = (width.end.unwrap_or(cache.len()) - point.byte).min(limit) as usize;
            let bytes = cache.read(point.byte, length)?;
            let encoding = cache.encoding();
            let end = encoding.find_break(&bytes).unwrap_or(bytes.len());
            let clip = if width.end == Some(point.byte) || !ready {
                0
            } else {
                (displayed - point.column).min(3) as usize
            };
            let shown = encoding.prefix_at(&bytes[..end], columns + clip, point.column);
            width.visible_bytes = point.byte..point.byte + shown as u64;
            let decoded = encoding.decode(&bytes[..shown], point.byte, point.column);
            row.start = point.byte;
            row.leading_clip = clip;
            row.continues_left = point.byte > base || fragment.is_some_and(|f| f.more_left);
            row.continues_right = shown < end
                || (end == bytes.len()
                    && width.end.unwrap_or(cache.len()) > point.byte + end as u64);
            let visible_break =
                if !row.continues_right && view.horizontal_offset <= row.width_columns {
                    row.line_break_bytes
                } else {
                    0
                };
            (row.right_preview, row.edge_bytes, row.edge_columns) =
                encoding.preview_glyph(&bytes[shown..end], decoded.end_column, visible_break);
            row.text = decoded.text;
            row.invalid = decoded.invalid;
            row.map = decoded.map;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        document::Document,
        position::WindowOffset,
        viewport::{load_exact_view, load_view},
    };
    use std::{
        io::{Seek, SeekFrom, Write},
        sync::Arc,
    };
    use tempfile::NamedTempFile;

    fn setup(bytes: &[u8]) -> (NamedTempFile, PageCache) {
        let mut file = NamedTempFile::new().unwrap();
        file.write_all(bytes).unwrap();
        let cache = PageCache::new(Arc::new(Document::open(file.path()).unwrap()));
        (file, cache)
    }

    #[test]
    fn a_truncated_preceding_row_cannot_receive_the_following_rows_highlight() {
        let mut bytes = vec![b'x'; 128 * 1024];
        bytes.extend_from_slice(b"\nnext row");
        let (_file, mut cache) = setup(&bytes);
        let view = load_exact_view(&mut cache, 0, 8, 16).unwrap();
        assert_eq!(view.rows.len(), 1);
        let mut layout = HorizontalLayout::default();
        assert_eq!(
            layout
                .reveal_byte(&mut cache, &view, bytes.len() as u64 - 1, 16)
                .unwrap(),
            0
        );
        assert!(layout.fragment.is_none());
    }

    #[test]
    fn scrollbar_measures_ordinary_long_rows_and_reaches_their_last_character() {
        let mut bytes = b"x\n".to_vec();
        bytes.extend(std::iter::repeat_n(b'y', 4999));
        bytes.extend_from_slice(b"!\n");
        let (_file, mut cache) = setup(&bytes);
        let mut layout = HorizontalLayout::default();
        let mut baseline = load_exact_view(&mut cache, 0, 3, 80).unwrap();
        layout.project(&mut cache, &mut baseline, None, 80).unwrap();
        assert_eq!(baseline.horizontal_max, 4920);
        layout
            .project(&mut cache, &mut baseline, Some(4920), 80)
            .unwrap();
        assert_eq!(baseline.anchor, 0);
        assert_eq!(baseline.rows[0].text, "");
        assert_eq!(baseline.rows[1].text.len(), 80);
        assert!(baseline.rows[1].text.ends_with('!'));
        assert!(!baseline.rows[1].continues_right);
    }

    #[test]
    fn right_edge_previews_a_partial_wide_glyph_and_can_scroll_it_fully_into_view() {
        let (_file, mut cache) = setup("ab中\nab\tQ".as_bytes());
        let mut view = load_exact_view(&mut cache, 0, 2, 3).unwrap();
        assert_eq!(
            (view.rows[0].text.as_str(), view.rows[0].right_preview),
            ("ab", Some('中'))
        );
        assert_eq!(view.rows[1].right_preview, Some(' '));
        let mut layout = HorizontalLayout::default();
        layout.project(&mut cache, &mut view, Some(1), 3).unwrap();
        assert_eq!(
            (view.rows[0].text.as_str(), view.rows[0].right_preview),
            ("b中", None)
        );
        assert_eq!(view.rows[0].width_columns, 4);
        assert_eq!(view.rows[1].right_preview, Some('Q'));
    }

    #[test]
    fn one_column_origin_clips_tabs_and_double_width_characters_in_all_rows() {
        let (_file, mut cache) = setup("a\tabcdefgh\n中文xyz\nZ".as_bytes());
        let mut view = load_exact_view(&mut cache, 0, 3, 5).unwrap();
        HorizontalLayout::default()
            .project(&mut cache, &mut view, Some(3), 5)
            .unwrap();
        assert_eq!(view.anchor, 0);
        assert_eq!(view.horizontal_offset, 3);
        assert_eq!((view.rows[0].start, view.rows[0].leading_clip), (1, 2));
        assert_eq!(view.rows[0].text, "   abcd");
        assert_eq!(view.rows[0].first_display_column(), Some(1));
        assert_eq!(view.rows[1].first_display_column(), Some(2));
        assert_eq!(view.rows[2].first_display_column(), Some(1));
        assert_eq!(view.rows[0].document_offset(WindowOffset(3)).unwrap().0, 2);
        assert_eq!(
            (view.rows[1].text.as_str(), view.rows[1].leading_clip),
            ("文xyz", 1)
        );
        assert_eq!(view.rows[2].text, "");
    }

    #[test]
    fn absolute_byte_jump_keeps_target_and_can_pan_left_beyond_the_initial_fragment() {
        let mut file = NamedTempFile::new().unwrap();
        crate::test_support::mark_sparse(file.as_file());
        let target = (150u64 << 30) + 301;
        file.seek(SeekFrom::Start(target)).unwrap();
        file.write_all("中MARK".as_bytes()).unwrap();
        file.as_file().set_len(target + 1_000_000).unwrap();
        let mut cache = PageCache::new(Arc::new(Document::open(file.path()).unwrap()));
        let mut layout = HorizontalLayout::default();
        let mut view = load_view(&mut cache, target + 1, 2, 80).unwrap();
        layout.project(&mut cache, &mut view, None, 80).unwrap();
        assert_eq!(view.anchor, target);
        assert_eq!(view.rows[0].start, target);
        assert_eq!(view.rows[0].first_display_column(), None);
        assert!(view.rows[0].text.starts_with("中MARK"));
        let hit = target..target + "中MARK".len() as u64;
        assert_eq!(view.rows[0].project_range(&hit), Some((hit, 0..6)));
        let mut previous = target;
        for _ in 0..4 {
            let mut view = load_exact_view(&mut cache, target, 2, 80).unwrap();
            layout.project(&mut cache, &mut view, Some(0), 80).unwrap();
            assert!(view.rows[0].start < previous);
            previous = view.rows[0].start;
        }
        assert!(previous <= target - 4 * BLOCK as u64);
        let mut return_to_byte = load_exact_view(&mut cache, target, 2, 80).unwrap();
        layout
            .project(&mut cache, &mut return_to_byte, None, 80)
            .unwrap();
        assert!(return_to_byte.rows[0].text.starts_with("中MARK"));
        assert!(cache.bytes_read() < 1024 * 1024);
    }

    #[test]
    fn byte_navigation_keeps_a_match_after_a_dense_run_of_combining_marks() {
        for prefix in [String::new(), "a".repeat(100), "先".into()] {
            let mut text = format!("{prefix}{}", "\u{301}".repeat(1500));
            let target = text.len() as u64;
            text.push_str("找到");
            let (_file, mut cache) = setup(text.as_bytes());
            let mut view = load_view(&mut cache, target, 1, 40).unwrap();
            let mut layout = HorizontalLayout::default();
            layout.project(&mut cache, &mut view, None, 40).unwrap();
            let hit = target..target + 6;
            let (shown, columns) = view.rows[0]
                .project_range(&hit)
                .expect("跳转后命中必须可见");
            assert_eq!(shown, hit);
            assert_eq!(columns.len(), 4);
            if !prefix.is_empty() {
                assert!(view.horizontal_offset > 0);
                let mut previous = load_exact_view(&mut cache, target, 1, 40).unwrap();
                layout
                    .project(&mut cache, &mut previous, Some(0), 40)
                    .unwrap();
                assert!(
                    previous.rows[0]
                        .text
                        .starts_with(prefix.chars().next().unwrap())
                );
            }
        }
        let text = format!("{}\u{301}\n{}", "a".repeat(300), "b".repeat(600));
        let (_file, mut cache) = setup(text.as_bytes());
        let mut view = load_view(&mut cache, 300, 2, 40).unwrap();
        HorizontalLayout::default()
            .project(&mut cache, &mut view, None, 40)
            .unwrap();
        assert_eq!(
            view.rows[0].project_range(&(300..302)),
            Some((300..302, 0..1))
        );
    }

    #[test]
    fn horizontal_scroll_crosses_zero_width_blocks_before_a_match() {
        let prefix = "a".repeat(100);
        let mut text = format!("{prefix}{}", "\u{301}".repeat(7000));
        let target = text.len() as u64;
        text.push_str("命中");
        let (_file, mut cache) = setup(text.as_bytes());
        let mut layout = HorizontalLayout::default();
        let mut view = load_view(&mut cache, target, 1, 40).unwrap();
        layout.project(&mut cache, &mut view, None, 40).unwrap();
        assert_eq!(view.rows[0].text, "命中");
        // 左移每次最多再探测一块；经过纯零宽段后仍能继续到真正的行首。
        for _ in 0..target.div_ceil(BLOCK as u64) + 1 {
            if view.horizontal_offset == 0 {
                break;
            }
            view = load_exact_view(&mut cache, target, 1, 40).unwrap();
            layout.project(&mut cache, &mut view, Some(0), 40).unwrap();
        }
        assert_eq!(view.horizontal_offset, 0);
        assert_eq!(view.rows[0].text, "a".repeat(40));
        assert!(cache.bytes_read() < 1024 * 1024);
    }

    #[test]
    fn incremental_column_seek_resumes_and_giant_rows_do_not_require_measuring_their_tail() {
        let (_file, mut cache) = setup(&vec![b'x'; 2_000_000]);
        let mut layout = HorizontalLayout::default();
        let mut view = load_exact_view(&mut cache, 0, 1, 80).unwrap();
        layout.project(&mut cache, &mut view, None, 80).unwrap();
        assert!(!view.horizontal_pending);
        assert!(view.horizontal_max < 100_000);
        let expected = 300_000;
        let mut attempts = 0;
        loop {
            let mut view = load_exact_view(&mut cache, 0, 1, 80).unwrap();
            layout
                .project(&mut cache, &mut view, Some(expected), 80)
                .unwrap();
            attempts += 1;
            if !view.horizontal_pending {
                assert_eq!(view.rows[0].start, expected);
                assert_eq!(view.horizontal_offset, expected);
                break;
            }
            assert!(attempts < 16);
        }
        assert!(attempts > 1);
        let mut back = load_exact_view(&mut cache, 0, 1, 80).unwrap();
        layout.project(&mut cache, &mut back, Some(17), 80).unwrap();
        assert_eq!(back.rows[0].start, 17);
        assert!(cache.bytes_read() < 1024 * 1024);
    }
}
