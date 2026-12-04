use std::{ops::Range, sync::Arc};

use eframe::egui::{Color32, FontId, Galley, Painter, Pos2, TextFormat, Visuals, text::LayoutJob};
use vast::{DocumentOffset, Row, SyntaxKind, SyntaxSpan, WindowOffset, display_columns};

/// 词元只决定字体颜色。选区、搜索和输入法仍使用视口原有的格坐标与图层。
pub(super) struct RowInk<'a> {
    row: &'a Row,
    spans: &'a [SyntaxSpan],
    pub(super) plain: Color32,
    dark: bool,
    marked_bytes: Range<usize>,
    marked_preview: bool,
}

impl<'a> RowInk<'a> {
    pub(super) fn new(
        row: &'a Row,
        spans: &'a [SyntaxSpan],
        visuals: &Visuals,
        marked_columns: Option<Range<usize>>,
    ) -> Self {
        let plain = editor_text_color(visuals);
        let spans = if spans.is_empty() {
            spans
        } else {
            overlapping(spans, row.visible_document_range())
        };
        let (marked_bytes, marked_preview) = marked_columns
            .filter(|columns| !columns.is_empty() && !spans.is_empty())
            .map_or((0..0, false), |columns| marked_glyphs(&row.text, columns));
        Self {
            row,
            spans,
            plain,
            dark: visuals.dark_mode,
            marked_bytes,
            marked_preview,
        }
    }

    /// 仅在底纹与词元相交时切分，保留两端原色和单色片段的整段排版。
    fn ink_sections(
        &self,
        kind: SyntaxKind,
        bytes: Range<usize>,
    ) -> impl Iterator<Item = (Range<usize>, Color32)> {
        let (color, marked_color) = syntax_inks(kind, self.dark);
        let start = self.marked_bytes.start.max(bytes.start);
        let end = self.marked_bytes.end.min(bytes.end);
        let (start, end) = if start < end && color != marked_color {
            (start, end)
        } else {
            (bytes.end, bytes.end)
        };
        [
            (bytes.start..start, color),
            (start..end, marked_color),
            (end..bytes.end, color),
        ]
        .into_iter()
        .filter(|(range, _)| !range.is_empty())
    }

    /// 将一个已确定网格位置的片段交给 egui。即使颜色在片段内变化，字形仍共用一次排版。
    fn layout(&self, painter: &Painter, font: &FontId, run: Range<usize>) -> Arc<Galley> {
        let text = &self.row.text[run.clone()];
        let uniform = |color| painter.layout_no_wrap(text.to_owned(), font.clone(), color);
        if self.spans.is_empty() {
            return uniform(self.plain);
        }
        let document = |offset| {
            self.row
                .document_offset(WindowOffset(offset))
                .expect("排版片段位于源字形边界")
                .0
        };
        let source = document(run.start)..document(run.end);
        let spans = overlapping(self.spans, source.clone());
        let Some(first) = spans.first() else {
            return uniform(self.plain);
        };
        if first.range.start <= source.start
            && first.range.end >= source.end
            && let Some((range, color)) = self.ink_sections(first.kind, run.clone()).next()
            && range == run
        {
            return uniform(color);
        }

        let mut job = LayoutJob {
            text: String::with_capacity(text.len()),
            break_on_newline: false,
            ..Default::default()
        };
        let mut append = |bytes: Range<usize>, color| {
            if !bytes.is_empty() {
                job.append(
                    &self.row.text[bytes],
                    0.0,
                    TextFormat::simple(font.clone(), color),
                );
            }
        };
        let mut cursor = run.start;
        for span in spans {
            let start = self
                .row
                .window_offset(DocumentOffset(span.range.start.max(source.start)));
            let end = self
                .row
                .window_offset(DocumentOffset(span.range.end.min(source.end)));
            if let (Some(start), Some(end)) = (start, end) {
                append(cursor..start.0, self.plain);
                for (bytes, color) in self.ink_sections(span.kind, start.0..end.0) {
                    append(bytes, color);
                }
                cursor = end.0;
            }
        }
        append(cursor..run.end, self.plain);
        painter.layout_job(job)
    }

    /// 返回边缘预览字形的颜色，它的源字节紧跟已排版片段。
    pub(super) fn preview_color(&self) -> Color32 {
        let Some(last) = self.spans.last() else {
            return self.plain;
        };
        let preview_end = self.row.visible_document_range().end;
        if last.range.end >= preview_end {
            let (normal, marked) = syntax_inks(last.kind, self.dark);
            if self.marked_preview { marked } else { normal }
        } else {
            self.plain
        }
    }

    /// 绘制已裁切的行并返回所占列数。普通 ASCII 行继续共用单个字形布局。
    pub(super) fn paint(&self, painter: &Painter, origin: Pos2, font: &FontId, cell: f32) -> usize {
        let text = &self.row.text;
        if text.is_ascii() {
            painter.galley(
                origin,
                self.layout(painter, font, 0..text.len()),
                self.plain,
            );
            return text.len();
        }
        let mut chars = text.char_indices().peekable();
        let mut column = 0;
        while let Some((start, glyph)) = chars.next() {
            let mut width = display_columns(glyph);
            if glyph.is_ascii() {
                while chars.next_if(|(_, next)| next.is_ascii()).is_some() {
                    width += 1;
                }
            }
            // 组合符与基字符一起排版，后继字符仍从原定的显示列开始。
            while chars
                .next_if(|(_, next)| display_columns(*next) == 0)
                .is_some()
            {}
            let end = chars.peek().map_or(text.len(), |(at, _)| *at);
            let pos = Pos2::new(origin.x + column as f32 * cell, origin.y);
            painter.galley(pos, self.layout(painter, font, start..end), self.plain);
            column += width;
        }
        column
    }
}

/// 复用底纹的显示列，宽字符及其组合符一起着色，片段右侧的预览字形单独绘制。
fn marked_glyphs(text: &str, columns: Range<usize>) -> (Range<usize>, bool) {
    let len = text.len();
    if text.is_ascii() {
        return (
            columns.start.min(len)..columns.end.min(len),
            columns.end > len,
        );
    }
    let mut column = 0;
    let mut start = if columns.start == 0 { 0 } else { len };
    for (at, glyph) in text.char_indices() {
        let width = display_columns(glyph);
        if width == 0 {
            continue;
        }
        if column >= columns.end {
            return (start..at, false);
        }
        column += width;
        if start == len && column > columns.start {
            start = at;
        }
    }
    (start..len, columns.end > column)
}

/// 高亮结果按文档字节有序，横向远跳时可直接定位屏内词元。
fn overlapping(spans: &[SyntaxSpan], range: Range<u64>) -> &[SyntaxSpan] {
    let first = spans.partition_point(|span| span.range.end <= range.start);
    let remaining = &spans[first..];
    &remaining[..remaining.partition_point(|span| span.range.start < range.end)]
}

/// 正文墨色只跟随主题，切换高亮及等待后台着色时保持一致。
pub(super) fn editor_text_color(visuals: &Visuals) -> Color32 {
    if visuals.dark_mode {
        Color32::from_rgb(0xe8, 0xeb, 0xf0)
    } else {
        Color32::from_gray(0x10)
    }
}

/// 普通底色与选区各用一组墨色，使浅色正文可以拉开色相和明度，同时保证蓝底上的可读性。
pub(super) fn syntax_inks(kind: SyntaxKind, dark: bool) -> (Color32, Color32) {
    use SyntaxKind::*;
    let rgb = Color32::from_rgb;
    if dark {
        let normal = match kind {
            Keyword => rgb(0xe2, 0xc4, 0xff),
            String => rgb(0xc9, 0xdd, 0x9f),
            Number => rgb(0xff, 0xd2, 0x96),
            Comment => rgb(0x94, 0xa1, 0xae),
            Literal => rgb(0xff, 0xbd, 0xc5),
            Type => rgb(0x94, 0xe3, 0xd5),
            Property => rgb(0xad, 0xda, 0xff),
            Function => rgb(0xea, 0xe8, 0x8b),
        };
        let marked = if kind == Comment {
            rgb(0xca, 0xce, 0xd4)
        } else {
            normal
        };
        return (normal, marked);
    }
    match kind {
        Keyword => (rgb(0x80, 0x00, 0xc4), rgb(0x58, 0x00, 0x87)),
        String => (rgb(0x00, 0x61, 0x00), rgb(0x00, 0x42, 0x00)),
        Number => (rgb(0x75, 0x4c, 0x00), rgb(0x4d, 0x32, 0x00)),
        Comment => (rgb(0x65, 0x4c, 0x65), rgb(0x44, 0x33, 0x44)),
        Literal => (rgb(0xad, 0x00, 0x11), rgb(0x77, 0x00, 0x0c)),
        Type => (rgb(0x00, 0x51, 0x71), rgb(0x00, 0x3c, 0x54)),
        Property => (rgb(0xa1, 0x00, 0x7b), rgb(0x6d, 0x00, 0x54)),
        Function => (rgb(0x00, 0x37, 0xd6), rgb(0x00, 0x28, 0x9c)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marked_columns_include_whole_glyphs_and_the_clipped_right_edge() {
        let text = "a界e\u{301}z";
        for (columns, glyphs, preview) in [
            (0..1, "a", false),
            (2..3, "界", false),
            (3..4, "e\u{301}", false),
            (4..5, "z", false),
            (4..6, "z", true),
            (5..6, "", true),
        ] {
            let (bytes, marked_preview) = marked_glyphs(text, columns);
            assert_eq!((&text[bytes], marked_preview), (glyphs, preview));
        }
        assert_eq!(marked_glyphs("abc", 2..3), (2..3, false));
        assert_eq!(marked_glyphs("abc", 2..4), (2..3, true));
    }
}
