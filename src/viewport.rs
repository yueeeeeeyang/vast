//! 只在文档锚点附近寻找行界和解码，超长行的水平片段也具有独立的字节起点。

mod horizontal;
mod wrapped;
use crate::document::PageCache;
use crate::encoding::{self, OffsetMap, TextEncoding};
use crate::position::{DocumentOffset, WindowOffset};
pub(crate) use horizontal::HorizontalLayout;
use std::{io, ops::Range};
pub(crate) use wrapped::WrappedLayout;

// 无索引的局部行导航只探测邻近区间，防止无换行输入把一次滚轮事件变成全文扫描。
const LINE_PROBE: usize = 64 * 1024;
const MAX_ROWS: usize = 512;
const MAX_COLUMNS: usize = 2048;
const CHAR_CONTEXT: usize = 4;

/// 固定单次视口的行数预算，索引补屏与首次排版使用同一上限。
pub(crate) fn visible_row_count(rows: usize) -> usize {
    rows.clamp(1, MAX_ROWS)
}

#[derive(Debug, Clone)]
pub struct Row {
    pub start: u64,
    pub text: String,
    /// 完整显示列右侧的首个字形，只用于填充视口边缘的剩余像素。
    pub right_preview: Option<char>,
    pub continues_left: bool,
    pub continues_right: bool,
    /// 本行已经发现的可浏览列宽，供界面按实际显示的行拓展横向范围。
    pub width_columns: u64,
    pub invalid: Vec<Range<u64>>,
    pub leading_clip: usize,
    // 横向裁切与自动换行均可能令行首不可见，只有后者会增加屏幕上的行。
    wrap_continuation: Option<bool>,
    // 按行首计算的首个完整字形起点；远跳时若只有局部列原点，不能把它当作绝对列。
    first_display_column: Option<u64>,
    // 垂直行锚点和初始宽度测量独立于随后投影得到的显示片段。
    origin: u64,
    source_continues_left: bool,
    end: Option<u64>,
    measured_bytes: usize,
    measured_width: u64,
    map: OffsetMap,
    line_break_bytes: usize,
    // 片段右侧的半个字形或行尾换行也能命中，两者都未写入 text。
    edge_bytes: usize,
    edge_columns: usize,
}

impl Row {
    /// 此视觉行是否续接同一逻辑行的前一段。
    pub fn is_wrap_continuation(&self) -> bool {
        self.wrap_continuation == Some(true)
    }

    /// 此行右端的字节位置是否属于下一视觉行。
    pub fn wraps_to_next(&self) -> bool {
        self.wrap_continuation.is_some() && self.continues_right
    }

    /// 返回已读到的下一行的文档字节起点。末行或尚未读到换行的片段返回空。
    pub fn next_line_start(&self) -> Option<u64> {
        self.end
            .filter(|_| self.line_break_bytes > 0)
            .map(|end| end + self.line_break_bytes as u64)
    }

    /// 返回 text 第一个字形相对逻辑行首的零基显示列，无法确认行首时返回空值。
    pub fn first_display_column(&self) -> Option<u64> {
        self.first_display_column
    }

    /// 正文未截断时，横向裁切的显示行仍可直接给出完整逻辑行及换行范围。
    pub(crate) fn known_line_at(&self, byte: u64) -> Option<Range<u64>> {
        if self.source_continues_left {
            return None;
        }
        let end = self.end?;
        let range = self.origin..end + self.line_break_bytes as u64;
        (range.contains(&byte) || (byte == end && self.line_break_bytes == 0)).then_some(range)
    }

    /// 将显示片段内的 UTF-8 边界映射回文档；位于展示替换符内部或越界时返回空。
    pub fn document_offset(&self, offset: WindowOffset) -> Option<DocumentOffset> {
        self.map.document_offset(self.start, &self.text, offset)
    }

    /// 将片段内的文档字符边界映回排版文本，片段外及字符中部返回空。
    pub fn window_offset(&self, offset: DocumentOffset) -> Option<WindowOffset> {
        self.map.window_offset(self.start, &self.text, offset)
    }

    /// 返回可着色的文档范围，包含右侧预览字形的原始字节。换行在正文中没有字形。
    pub fn visible_document_range(&self) -> Range<u64> {
        let end = self
            .document_offset(WindowOffset(self.text.len()))
            .expect("片段末尾是文档字符边界")
            .0;
        let preview_bytes = if self.right_preview.is_some() {
            self.edge_bytes
        } else {
            0
        };
        self.start..end + preview_bytes as u64
    }

    /// 返回本片段覆盖的文档字节及对应显示列，均为半开区间。片段外或空范围返回空。
    pub fn project_range(&self, range: &Range<u64>) -> Option<(Range<u64>, Range<usize>)> {
        let text_end = self.document_offset(WindowOffset(self.text.len()))?.0;
        let covered = range.start.max(self.start)..range.end.min(text_end + self.edge_bytes as u64);
        if covered.is_empty() {
            return None;
        }
        let mut matched: Option<Range<usize>> = None;
        let mut source_start = self.start;
        let mut unit_column = 0;
        let mut column = 0;
        let mut base = 0..1;
        for (at, glyph) in self.text.char_indices() {
            column += encoding::display_columns(glyph);
            let Some(end) = self.document_offset(WindowOffset(at + glyph.len_utf8())) else {
                // 一个制表符的中间空格没有源字节边界，等到最后一个空格再处理。
                continue;
            };
            if column > unit_column {
                base = unit_column..column;
            }
            if range.start < end.0 && source_start < range.end {
                // 零宽组合符覆盖前一个基字符的显示格。
                matched.get_or_insert_with(|| base.clone()).end = base.end;
            }
            if end.0 >= range.end {
                return matched.map(|columns| (covered, columns));
            }
            source_start = end.0;
            unit_column = column;
        }
        if self.edge_bytes > 0 && range.end > text_end {
            if self.edge_columns > 0 {
                base = column..column + self.edge_columns;
            }
            matched.get_or_insert_with(|| base.clone()).end = base.end;
        }
        matched.map(|columns| (covered, columns))
    }
}

/// 当前排版宽度下的整篇视觉行数。只有确切行数可用于确认正文能否全部容纳。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum VisualRowCount {
    Exact(u64),
    Estimated(f64),
}

impl VisualRowCount {
    /// 采样统计的是换行间隔，末尾还包括最后一行。
    pub(crate) fn from_line_sample(
        document_bytes: u64,
        sample: Option<(u64, u64)>,
    ) -> Option<Self> {
        let (bytes, breaks) = sample.filter(|&(bytes, breaks)| bytes > 0 && breaks > 0)?;
        Some(Self::Estimated(
            document_bytes as f64 * (breaks as f64 / bytes as f64) + 1.0,
        ))
    }
}

#[derive(Debug, Clone)]
pub struct View {
    pub anchor: u64,
    pub word_wrap: bool,
    /// 顶行的一基逻辑行号，横向裁切保留此值。前缀尚未索引时为空。
    pub first_line_number: Option<u64>,
    /// 未确认前缀时的顶行估计值，仅用于带近似标记的显示，不参与定位。
    pub estimated_first_line_number: Option<u64>,
    pub rows: Vec<Row>,
    pub horizontal_offset: u64,
    /// 此会话已读取行的最大列宽减去当前视口宽度；包含为滚动预读的行。
    pub horizontal_max: u64,
    pub horizontal_pending: bool,
    pub(crate) sampled_row_count: Option<VisualRowCount>,
}

impl View {
    /// 返回顶行在纵向字节轨道上的位置。末行起点与文件尾可能相距很远，
    /// 当正文已经不能再向下移动时用文件末尾表示滑块终点。
    pub fn vertical_byte_offset(&self, document_bytes: u64) -> u64 {
        if self.anchor > 0
            && self
                .rows
                .first()
                .is_some_and(|row| row.end == Some(document_bytes))
        {
            document_bytes
        } else {
            self.anchor
        }
    }

    /// 根据现有行边界和文档字节长度计算总视觉行数。缺少完整行距时返回空，查询无需读盘。
    pub fn visual_row_count(&self, document_bytes: u64) -> Option<VisualRowCount> {
        let last = self.rows.last()?;
        let rows = self.rows.len() as u64;
        let at_end = last.end == Some(document_bytes);
        if self.word_wrap {
            return self.sampled_row_count;
        }
        // 顶行行号可代表整个已读前缀，即使当前位置只剩一个空末行也能保留其比例。
        let last_number = |first: u64| first.saturating_add(rows - 1);
        let known_first = self.first_line_number.or((self.anchor == 0).then_some(1));
        if at_end && let Some(first) = known_first {
            return Some(VisualRowCount::Exact(last_number(first)));
        }
        if self.sampled_row_count.is_some() {
            return self.sampled_row_count;
        }
        let sample = if let Some(first) = known_first.or(self.estimated_first_line_number) {
            let number = last_number(first);
            if at_end {
                return Some(VisualRowCount::Estimated(number as f64));
            }
            match last.next_line_start() {
                Some(next) => Some((next, number)),
                None if !last.source_continues_left => Some((last.origin, number - 1)),
                None => None,
            }
        } else {
            self.line_sample()
        };
        VisualRowCount::from_line_sample(document_bytes, sample)
    }

    /// 返回给定视觉行与顶行之间经过的物理换行数。
    pub fn logical_line_offset(&self, row_index: usize) -> u64 {
        if self.word_wrap {
            self.rows
                .iter()
                .skip(1)
                .take(row_index)
                .filter(|row| !row.is_wrap_continuation())
                .count() as u64
        } else {
            row_index as u64
        }
    }

    /// 从完整行首之间取得字节数和换行数。行内起点和横向裁切偏移不能用于估算行距。
    pub(crate) fn line_sample(&self) -> Option<(u64, u64)> {
        let mut starts = self.rows.iter().filter(|row| !row.source_continues_left);
        let first = starts.next()?.origin;
        let (index, last) = starts.enumerate().last()?;
        Some((last.origin.checked_sub(first)?, index as u64 + 1))
    }
}

/// 在文档中确定可解码的字符起点，CRLF 中的 LF 与前方 CR 属于同一个换行。
pub(crate) fn aligned(cache: &mut PageCache, anchor: u64) -> io::Result<u64> {
    let anchor = anchor.min(cache.len());
    let encoding = cache.encoding();
    let size = encoding.unit_bytes();
    if encoding.is_gb() {
        let at = cache.gb_scalar_start(anchor)?;
        if at > 0 && cache.read(at - 1, 2)? == b"\r\n" {
            return Ok(at - 1);
        }
        return Ok(at);
    }
    let base = encoding.align_unit(anchor.saturating_sub(CHAR_CONTEXT as u64));
    let bytes = cache.read(base, 2 * CHAR_CONTEXT + size)?;
    let mut at = encoding.unit_start(&bytes, (anchor - base) as usize);
    if at >= size
        && encoding.ascii(&bytes, at) == Some(b'\n')
        && encoding.ascii(&bytes, at - size) == Some(b'\r')
    {
        at -= size;
    }
    Ok(base + at as u64)
}

/// 计算目标上方应展示的行数。预读行不占屏幕，遇到文件尾时用上文补满余下空间。
pub(crate) fn rows_above_target(
    cache: &mut PageCache,
    target: u64,
    requested_rows: usize,
) -> io::Result<i32> {
    let visible = visible_row_count(requested_rows).saturating_sub(1).max(1);
    let above = (visible - 1) / 2;
    let mut position = target;
    let mut window = LineWindow::new(cache, target)?;
    for remaining in (above + 1..visible).rev() {
        let (line, next) = window.line(cache, position)?;
        match next {
            Some(next) => position = next,
            None if position + line.len() as u64 == cache.len() => return Ok(remaining as i32),
            // 超长行的末尾超出本次探测范围，按常规中点立即展示目标。
            None => break,
        }
    }
    Ok(above as i32)
}

/// 纵条的字节目标只决定顶行。若局部找不到行首，直接以可解码片段为基准，保证远跳有界。
pub(crate) fn scroll_anchor(cache: &mut PageCache, target: u64) -> io::Result<u64> {
    let target = aligned(cache, target)?;
    let encoding = cache.encoding();
    let base = encoding.align_unit(target.saturating_sub(LINE_PROBE as u64));
    let prefix = cache.read(base, (target - base) as usize)?;
    Ok(encoding
        .rfind_break(&prefix)
        .map(|end| base + (end + encoding.unit_bytes()) as u64)
        .unwrap_or(if base == 0 { 0 } else { target }))
}

/// 从任意文档字节生成视口。目标所在行的前缀能够容纳时，连同行首一起显示。
pub(crate) fn load_view(
    cache: &mut PageCache,
    anchor: u64,
    rows: usize,
    columns: usize,
) -> io::Result<View> {
    let columns = columns.clamp(1, MAX_COLUMNS);
    let anchor = aligned(cache, anchor)?;
    // 每列最多容纳两个零宽或普通字符，当前支持的编码每个标量最多占四个字节。
    let encoding = cache.encoding();
    let base = encoding.align_unit(anchor.saturating_sub((8 * columns + CHAR_CONTEXT) as u64));
    let at = (anchor - base) as usize;
    let context = cache.read(base, at + CHAR_CONTEXT)?;
    let start = encoding
        .rfind_break(&context[..at])
        .map(|i| i + encoding.unit_bytes())
        .or((base == 0).then_some(0));
    let visible_start = if anchor == cache.len() || encoding.break_width(&context, at) > 0 {
        // 若已读到分隔符，行首就是可信的 GB 边界。否则将局部窗口缩到首个完整字符。
        if encoding.is_gb() {
            let aligned = if let Some(line) = start {
                line
            } else {
                let floor = cache.gb_scalar_start(base)?;
                if floor < base {
                    let head = cache.read(floor, CHAR_CONTEXT)?;
                    encoding.first_unit(&head).bytes - (base - floor) as usize
                } else {
                    0
                }
            };
            aligned + encoding.suffix_start(&context[aligned..], at - aligned, columns)
        } else {
            encoding.suffix_start(&context, at, columns)
        }
    } else if let Some(start) = start {
        let visible = encoding.prefix_length(&context[start..], columns);
        if start + visible > at { start } else { at }
    } else {
        at
    };
    load_exact_view(cache, base + visible_start as u64, rows, columns)
}

/// 从已选定的水平片段或行首构建视口。存储失效或读取失败沿调用栈返回。
pub(crate) fn load_exact_view(
    cache: &mut PageCache,
    anchor: u64,
    rows: usize,
    columns: usize,
) -> io::Result<View> {
    let rows = visible_row_count(rows);
    let columns = columns.clamp(1, MAX_COLUMNS);
    let anchor = aligned(cache, anchor)?;
    let encoding = cache.encoding();
    let size = encoding.unit_bytes();
    let continues_left = if anchor < size as u64 {
        anchor != 0
    } else {
        let previous = cache.read(anchor - size as u64, size)?;
        encoding.align_unit(anchor) != anchor || encoding.find_break(&previous).is_none()
    };
    let mut view = View {
        anchor,
        word_wrap: false,
        first_line_number: (anchor == 0).then_some(1),
        estimated_first_line_number: None,
        rows: Vec::with_capacity(rows),
        horizontal_offset: 0,
        horizontal_max: 0,
        horizontal_pending: false,
        sampled_row_count: None,
    };
    let mut position = anchor;
    let mut window = LineWindow::new(cache, anchor)?;
    for row_number in 0..rows {
        let (line, next) = window.line(cache, position)?;
        let shown = encoding.prefix_length(line, columns);
        let decoded = encoding.decode(&line[..shown], position, 0);
        let end = position + line.len() as u64;
        let line_break_bytes = next.map_or(0, |next| (next - end) as usize);
        let (right_preview, edge_bytes, edge_columns) =
            encoding.preview_glyph(&line[shown..], decoded.end_column, line_break_bytes);
        let end = (next.is_some() || end == cache.len()).then_some(end);
        // 已经读到普通长行的行尾时，一次测准宽度，拖动滚动条即可抵达末列。
        let measure_limit = if end.is_some() && line.len() <= 16 * 1024 {
            line.len()
        } else {
            (columns * 4)
                .max(512)
                .min(
                    line.len()
                        .saturating_sub(if end.is_none() { CHAR_CONTEXT } else { 0 }),
                )
        };
        let (measured_bytes, measured_width) = encoding.measure(line, measure_limit, 0, u64::MAX);
        view.rows.push(Row {
            width_columns: 0,
            origin: position,
            source_continues_left: row_number == 0 && continues_left,
            end,
            measured_bytes,
            measured_width,
            leading_clip: 0,
            wrap_continuation: None,
            first_display_column: (!(row_number == 0 && continues_left)).then_some(0),
            start: position,
            text: decoded.text,
            right_preview,
            line_break_bytes,
            edge_bytes,
            edge_columns,
            continues_left: row_number == 0 && continues_left,
            continues_right: shown < line.len()
                || (next.is_none() && position + (line.len() as u64) < cache.len()),
            invalid: decoded.invalid,
            map: decoded.map,
        });
        let Some(next) = next else {
            break;
        };
        position = next;
    }
    Ok(view)
}

/// 多行共用一次局部读取，额外的码元用作换行前瞻，避免把跨窗口的 CRLF 拆成两行。
struct LineWindow {
    base: u64,
    bytes: Vec<u8>,
}

impl LineWindow {
    fn new(cache: &mut PageCache, position: u64) -> io::Result<Self> {
        Ok(Self {
            base: position,
            bytes: cache.read(position, LINE_PROBE + cache.encoding().unit_bytes())?,
        })
    }

    /// 返回这一行当前能读到的有限前缀，以及已查明的下一行逻辑起点。
    fn line<'a>(
        &'a mut self,
        cache: &mut PageCache,
        position: u64,
    ) -> io::Result<(&'a [u8], Option<u64>)> {
        let encoding = cache.encoding();
        let mut at = (position - self.base) as usize;
        let mut limit = self.probe_limit(cache.len());
        if at > 0
            && self.base + (self.bytes.len() as u64) < cache.len()
            && (at >= limit || encoding.find_break(&self.bytes[at..limit]).is_none())
        {
            *self = Self::new(cache, position)?;
            at = 0;
            limit = self.probe_limit(cache.len());
        }
        let prefix = &self.bytes[at..limit];
        if let Some(end) = encoding.find_break(prefix) {
            let width = encoding.break_width(&self.bytes, at + end);
            return Ok((&prefix[..end], Some(position + (end + width) as u64)));
        }
        Ok((prefix, None))
    }

    fn probe_limit(&self, length: u64) -> usize {
        if self.base + (self.bytes.len() as u64) < length {
            LINE_PROBE
        } else {
            self.bytes.len()
        }
    }
}

/// 沿邻近行界移动并返回锚点；第二个值表示遇到超长行，需要从原请求通过行索引补齐。
pub(crate) fn move_rows(cache: &mut PageCache, anchor: u64, delta: i32) -> io::Result<(u64, bool)> {
    let mut position = aligned(cache, anchor)?;
    let steps = delta.unsigned_abs();
    // 合并后的快速滚动可能跨越数千行，交由稀疏索引精确完成。
    if steps > MAX_ROWS as u32 {
        return Ok((position, true));
    }
    if delta > 0 {
        let mut window = LineWindow::new(cache, position)?;
        for _ in 0..steps {
            let (prefix, next) = window.line(cache, position)?;
            let Some(next) = next else {
                return Ok((position, position + (prefix.len() as u64) < cache.len()));
            };
            position = next;
        }
    } else if delta < 0 {
        let encoding = cache.encoding();
        let mut end = position;
        let mut base = encoding.align_unit(end.saturating_sub(LINE_PROBE as u64));
        let mut bytes = cache.read(base, (end - base) as usize)?;
        for _ in 0..steps {
            let mut at = (position - base) as usize;
            // 若已走到当前探测块前端，用锚点重新定位，避免漏掉跨块的前一行。
            if base > 0 && end != position && previous_start(&bytes[..at], base, encoding).is_none()
            {
                end = position;
                base = encoding.align_unit(end.saturating_sub(LINE_PROBE as u64));
                bytes = cache.read(base, (end - base) as usize)?;
                at = bytes.len();
            }
            let Some(previous) = previous_start(&bytes[..at], base, encoding) else {
                return Ok((position, true));
            };
            if previous == position {
                break;
            }
            position = previous;
        }
    }
    Ok((position, false))
}

/// 给定锚点之前的字节，先跨过当前行开头，再定位前一行开头。
fn previous_start(prefix: &[u8], base: u64, encoding: TextEncoding) -> Option<u64> {
    let Some(mut separator) = encoding.rfind_break(prefix) else {
        return (base == 0).then_some(0);
    };
    let size = encoding.unit_bytes();
    if separator >= size
        && encoding.ascii(prefix, separator) == Some(b'\n')
        && encoding.ascii(prefix, separator - size) == Some(b'\r')
    {
        separator -= size;
    }
    encoding
        .rfind_break(&prefix[..separator])
        .map(|prev| base + (prev + size) as u64)
        .or((base == 0).then_some(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::Document;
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
    fn utf16_far_navigation_aligns_pairs_crlf_and_keeps_reads_bounded() {
        for encoding in [TextEncoding::Utf16Le, TextEncoding::Utf16Be] {
            let encode = |text: &str| {
                text.encode_utf16()
                    .flat_map(|word| {
                        if encoding == TextEncoding::Utf16Le {
                            word.to_le_bytes()
                        } else {
                            word.to_be_bytes()
                        }
                    })
                    .collect::<Vec<u8>>()
            };
            let far = 100u64 << 30;
            let mut file = NamedTempFile::new().unwrap();
            crate::test_support::mark_sparse(file.as_file());
            file.write_all(encoding.bom()).unwrap();
            file.write_all(&encode("文")).unwrap();
            file.seek(SeekFrom::Start(far + 2)).unwrap();
            file.write_all(&encode("\n上\t🌊海\r\n次行\r尾")).unwrap();
            let mut cache = PageCache::new(Arc::new(Document::open(file.path()).unwrap()));
            for offset in 6..10 {
                assert_eq!(aligned(&mut cache, far + offset).unwrap(), far + 6);
                let view = load_view(&mut cache, far + offset, 4, 12).unwrap();
                assert_eq!(view.rows[0].text, "上  🌊海");
                assert_eq!(
                    view.rows[0].project_range(&(far + 6..far + 10)),
                    Some((far + 6..far + 10, 4..6))
                );
                assert_eq!(view.rows[0].next_line_start(), Some(far + 16));
            }
            for offset in 12..16 {
                assert_eq!(aligned(&mut cache, far + offset).unwrap(), far + 12);
            }
            assert_eq!(
                move_rows(&mut cache, far + 16, -1).unwrap(),
                (far + 2, false)
            );
            assert_eq!(
                move_rows(&mut cache, far + 2, 2).unwrap(),
                (far + 22, false)
            );
            let mut view = load_exact_view(&mut cache, far + 2, 2, 2).unwrap();
            HorizontalLayout::default()
                .project(&mut cache, &mut view, Some(4), 2)
                .unwrap();
            assert_eq!(view.rows[0].text, "🌊");
            assert_eq!(
                view.rows[0].document_offset(WindowOffset(4)),
                Some(DocumentOffset(far + 10))
            );
            assert!(cache.bytes_read() < (1 << 20));
        }
    }

    #[test]
    fn jumps_scrolls_and_preserves_empty_lines() {
        let (_file, mut cache) = setup("α\r\n中\r\n\nB\rC\n".as_bytes());
        let view = load_view(&mut cache, 5, 10, 12).unwrap();
        assert_eq!(view.anchor, 4);
        assert_eq!(
            view.rows
                .iter()
                .map(|r| r.text.as_str())
                .collect::<Vec<_>>(),
            ["中", "", "B", "C", ""]
        );
        assert_eq!(
            view.rows
                .iter()
                .map(Row::next_line_start)
                .collect::<Vec<_>>(),
            [Some(9), Some(10), Some(12), Some(14), None]
        );
        assert_eq!(move_rows(&mut cache, 0, 3).unwrap(), (10, false));
        assert_eq!(move_rows(&mut cache, 10, -3).unwrap(), (0, false));
        assert_eq!(load_view(&mut cache, 3, 1, 10).unwrap().anchor, 0);
        let eof = cache.len();
        assert_eq!(load_view(&mut cache, eof, 5, 10).unwrap().rows[0].text, "");
        let (_file, mut empty) = setup(b"");
        assert_eq!(load_view(&mut empty, 10, 12, 80).unwrap().rows[0].text, "");
    }

    #[test]
    fn jumps_to_every_byte_including_malformed_utf8_and_maps_source_offsets() {
        let (_file, mut cache) = setup(b"\xef\xbb\xbfhead\n\xE2\x82X\t\xf0\x9f\x98\x80\n");
        let view = load_view(&mut cache, 6, 1, 30).unwrap();
        let row = &view.rows[0];
        assert_eq!(row.start, 5);
        assert_eq!(row.text, "�X  😀");
        assert_eq!(row.invalid, vec![5..7]);
        assert_eq!(
            row.document_offset(WindowOffset(3)),
            Some(DocumentOffset(7))
        );
        let length = cache.len();
        for target in 0..length {
            let window = load_view(&mut cache, target, 1, 3).unwrap();
            let row = &window.rows[0];
            let end = row.document_offset(WindowOffset(row.text.len())).unwrap().0;
            assert!(row.start <= target && target <= end);
        }
    }

    #[test]
    fn visible_syntax_range_includes_the_edge_glyph_and_omits_hidden_text_and_crlf() {
        let (_file, mut cache) = setup("A\t水more\r\nend\n".as_bytes());
        let view = load_exact_view(&mut cache, 0, 3, 4).unwrap();
        assert_eq!(view.rows[0].text, "A   ");
        assert_eq!(view.rows[0].right_preview, Some('水'));
        assert_eq!(view.rows[0].visible_document_range(), 0..5);
        assert_eq!(view.rows[1].visible_document_range(), 11..14);
        assert_eq!(view.rows[2].visible_document_range(), 15..15);
    }

    #[test]
    fn projects_source_matches_over_tabs_wide_and_zero_width_glyphs() {
        let mut bytes = "A\t中\u{301}".as_bytes().to_vec();
        bytes.extend_from_slice(b"\xffx\r\n\nz");
        let (_file, mut cache) = setup(&bytes);
        let view = load_view(&mut cache, 0, 3, 20).unwrap();
        let row = &view.rows[0];
        assert_eq!(row.project_range(&(1..2)), Some((1..2, 1..4)));
        assert_eq!(row.project_range(&(2..5)), Some((2..5, 4..6)));
        assert_eq!(row.project_range(&(5..7)), Some((5..7, 4..6)));
        assert_eq!(row.project_range(&(7..9)), Some((7..9, 6..8)));
        assert_eq!(row.project_range(&(10..11)), Some((10..11, 8..9)));
        let across = 8..13;
        assert_eq!(row.project_range(&across), Some((8..11, 7..9)));
        assert_eq!(view.rows[1].project_range(&across), Some((11..12, 0..1)));
        assert_eq!(view.rows[2].project_range(&across), Some((12..13, 0..1)));
        assert_eq!(row.project_range(&(11..12)), None);
        assert_eq!(row.project_range(&(1..1)), None);
        assert_eq!(view.rows[2].project_range(&(13..14)), None);
    }

    #[test]
    fn projects_partial_matches_at_both_horizontal_edges() {
        let (_file, mut cache) = setup("ab\t中xyz\nq\n".as_bytes());
        let mut view = load_exact_view(&mut cache, 0, 3, 3).unwrap();
        let row = &view.rows[0];
        // 只画得下制表符的一部分，仍按其完整列宽裁切。
        assert_eq!(row.project_range(&(1..6)), Some((1..3, 1..4)));
        let mut layout = HorizontalLayout::default();
        layout.project(&mut cache, &mut view, Some(3), 3).unwrap();
        let row = &view.rows[0];
        assert_eq!((row.text.as_str(), row.leading_clip), ("  中", 1));
        assert_eq!(row.project_range(&(1..7)), Some((2..7, 0..5)));
        assert_eq!(row.project_range(&(0..2)), None);
        // 短行的换行已随横滚离开视口。
        assert_eq!(view.rows[1].project_range(&(11..12)), None);
        layout.project(&mut cache, &mut view, Some(5), 3).unwrap();
        let row = &view.rows[0];
        assert_eq!(row.leading_clip, 1);
        assert_eq!(row.project_range(&(3..6)), Some((3..6, 0..2)));
    }

    #[test]
    fn requests_the_index_only_when_a_row_exceeds_the_local_probe() {
        let mut bytes = b"short\n".to_vec();
        bytes.resize(3 * LINE_PROBE, b'x');
        bytes.extend_from_slice(b"\nlast");
        let (_file, mut cache) = setup(&bytes);
        assert_eq!(move_rows(&mut cache, 0, 2).unwrap(), (6, true));
        assert_eq!(
            move_rows(&mut cache, 0, (MAX_ROWS + 1) as i32).unwrap(),
            (0, true)
        );
        let last = 3 * LINE_PROBE as u64 + 1;
        assert_eq!(move_rows(&mut cache, last, -1).unwrap(), (last, true));
        assert_eq!(move_rows(&mut cache, last, 1).unwrap(), (last, false));
        assert_eq!(move_rows(&mut cache, 0, -1).unwrap(), (0, false));
    }

    #[test]
    fn preserves_crlf_at_the_last_probe_byte() {
        let mut bytes = vec![b'x'; LINE_PROBE - 1];
        bytes.extend_from_slice(b"\r\nnext\n");
        let (_file, mut cache) = setup(&bytes);
        let view = load_exact_view(&mut cache, 0, 3, 8).unwrap();
        assert_eq!(view.rows.len(), 3);
        assert_eq!(view.rows[1].text, "next");
        assert_eq!(view.rows[2].text, "");
        assert_eq!(
            move_rows(&mut cache, 0, 2).unwrap(),
            (bytes.len() as u64, false)
        );
    }

    #[test]
    fn samples_only_complete_line_intervals_independent_of_horizontal_clipping() {
        let (_file, mut cache) = setup("abcdef\r\n甲\n\nzz".as_bytes());
        let mut whole = load_exact_view(&mut cache, 0, 4, 1).unwrap();
        assert_eq!(whole.line_sample(), Some((13, 3)));
        HorizontalLayout::default()
            .project(&mut cache, &mut whole, Some(2), 1)
            .unwrap();
        assert_eq!(whole.line_sample(), Some((13, 3)));
        let fragment = load_exact_view(&mut cache, 4, 3, 1).unwrap();
        assert_eq!(fragment.line_sample(), Some((4, 1)));
        let single = load_exact_view(&mut cache, 4, 2, 1).unwrap();
        assert_eq!(single.line_sample(), None);
    }

    #[test]
    fn vertical_extent_uses_document_rows_including_an_empty_last_line() {
        let line = b"abcdefghij\r\n";
        let source = line.repeat(100);
        let (_file, mut cache) = setup(&source);
        let length = cache.len();
        let mut view = load_exact_view(&mut cache, 0, 10, 2).unwrap();
        let estimate = VisualRowCount::Estimated(101.0);
        assert_eq!(view.visual_row_count(length), Some(estimate));
        HorizontalLayout::default()
            .project(&mut cache, &mut view, Some(6), 2)
            .unwrap();
        assert_eq!(view.visual_row_count(length), Some(estimate));

        let mut tail = load_exact_view(&mut cache, length, 10, 2).unwrap();
        assert_eq!(tail.visual_row_count(length), None);
        tail.estimated_first_line_number = Some(95);
        assert_eq!(
            tail.visual_row_count(length),
            Some(VisualRowCount::Estimated(95.0))
        );
        tail.first_line_number = Some(101);
        assert_eq!(
            tail.visual_row_count(length),
            Some(VisualRowCount::Exact(101))
        );

        let (_file, mut empty) = setup(b"");
        let view = load_exact_view(&mut empty, 0, 10, 2).unwrap();
        assert_eq!(view.visual_row_count(0), Some(VisualRowCount::Exact(1)));
    }

    #[test]
    fn incomplete_long_line_cannot_confirm_that_all_rows_fit() {
        let (_file, mut cache) = setup(&vec![b'x'; 2 * LINE_PROBE]);
        let view = load_exact_view(&mut cache, 0, 10, 2).unwrap();
        assert_eq!(view.rows.len(), 1);
        assert_eq!(view.visual_row_count(cache.len()), None);
    }

    #[test]
    fn byte_scroll_reaches_the_end_when_aligned_to_a_long_final_row() {
        let mut bytes = b"A\nB\n".to_vec();
        bytes.resize(50_000, b'x');
        let (_file, mut cache) = setup(&bytes);
        let length = cache.len();
        let aligned_end = scroll_anchor(&mut cache, length).unwrap();
        assert_eq!(aligned_end, 4);
        let view = load_exact_view(&mut cache, aligned_end, 5, 2).unwrap();
        assert_eq!(view.vertical_byte_offset(length), length);
        for anchor in [0, 2] {
            let view = load_exact_view(&mut cache, anchor, 5, 2).unwrap();
            assert_eq!(view.vertical_byte_offset(length), anchor);
        }
    }

    #[test]
    fn clips_wide_rows_and_keeps_horizontal_offsets() {
        let (_file, mut cache) = setup("一二三四五六\n尾".as_bytes());
        let first = load_view(&mut cache, 0, 2, 4).unwrap();
        assert_eq!(first.rows[0].text, "一二");
        assert!(first.rows[0].continues_right);
        let mut second = first;
        HorizontalLayout::default()
            .project(&mut cache, &mut second, Some(2), 4)
            .unwrap();
        assert_eq!(second.rows[0].text, "二三");
        assert!(second.rows[0].continues_left);
        assert_eq!(second.anchor, 0);
        let jump = load_view(&mut cache, 7, 1, 4).unwrap();
        assert_eq!(jump.anchor, 6);
        assert_eq!(jump.rows[0].text, "三四");
        assert_eq!(
            jump.rows[0].document_offset(WindowOffset(3)),
            Some(DocumentOffset(9))
        );
    }

    #[test]
    fn jumps_near_eof_in_a_huge_line_without_reading_its_prefix() {
        let mut file = NamedTempFile::new().unwrap();
        crate::test_support::mark_sparse(file.as_file());
        let large = (160_u64 << 30) + 113;
        file.seek(SeekFrom::Start(large)).unwrap();
        file.write_all(b"TARGET\r\ntail").unwrap();
        let mut cache = PageCache::new(Arc::new(Document::open(file.path()).unwrap()));
        let distant = load_view(&mut cache, large, 2, 48).unwrap();
        assert_eq!(distant.anchor, large);
        assert_eq!(distant.rows[0].text, "TARGET");
        assert_eq!(distant.rows[1].text, "tail");
        assert!(cache.bytes_read() < 1024 * 1024);
        let eof = cache.len();
        assert_eq!(
            load_view(&mut cache, eof, 1, 80).unwrap().rows[0].text,
            "tail"
        );
    }
}
