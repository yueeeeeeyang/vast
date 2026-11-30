use std::{ops::Range, sync::Arc};

use eframe::egui::{Color32, FontId, Galley, Painter, Pos2, TextFormat, Visuals, text::LayoutJob};
use vast::{DocumentOffset, Row, SyntaxKind, SyntaxSpan, WindowOffset, display_columns};

/// 词元只决定字体颜色。选区、搜索和输入法仍使用视口原有的格坐标与图层。
pub(super) struct RowInk<'a> {
    row: &'a Row,
    spans: &'a [SyntaxSpan],
    plain: Color32,
    dark: bool,
}

impl<'a> RowInk<'a> {
    pub(super) fn new(row: &'a Row, spans: &'a [SyntaxSpan], visuals: &Visuals) -> Self {
        let spans = if spans.is_empty() {
            spans
        } else {
            overlapping(spans, row.visible_document_range())
        };
        Self {
            row,
            spans,
            plain: visuals.text_color(),
            dark: visuals.dark_mode,
        }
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
        if first.range.start <= source.start && first.range.end >= source.end {
            return uniform(syntax_color(first.kind, self.dark));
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
                append(start.0..end.0, syntax_color(span.kind, self.dark));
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
            syntax_color(last.kind, self.dark)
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

/// 高亮结果按文档字节有序，横向远跳时可直接定位屏内词元。
fn overlapping(spans: &[SyntaxSpan], range: Range<u64>) -> &[SyntaxSpan] {
    let first = spans.partition_point(|span| span.range.end <= range.start);
    let remaining = &spans[first..];
    &remaining[..remaining.partition_point(|span| span.range.start < range.end)]
}

/// 参考 egui 代码示例的 Mocha 深色和 Solarized 浅色，分别调整词元明度以兼顾正文和选区底色。
fn syntax_color(kind: SyntaxKind, dark: bool) -> Color32 {
    use SyntaxKind::*;
    let (light_ink, dark_ink) = match kind {
        Keyword => ([0x58, 0x36, 0x84], [0xe2, 0xc4, 0xff]),
        String => ([0x37, 0x58, 0x17], [0xc9, 0xdd, 0x9f]),
        Number => ([0x87, 0x3b, 0x02], [0xff, 0xd2, 0x96]),
        Comment => ([0x47, 0x53, 0x5e], [0xc9, 0xcb, 0xd0]),
        Literal => ([0x8b, 0x21, 0x48], [0xff, 0xbd, 0xc5]),
        Type => ([0x00, 0x54, 0x51], [0x94, 0xe3, 0xd5]),
        Property => ([0x16, 0x4d, 0x75], [0xad, 0xda, 0xff]),
        Function => ([0x67, 0x4a, 0x00], [0xea, 0xe8, 0x8b]),
    };
    let [r, g, b] = if dark { dark_ink } else { light_ink };
    Color32::from_rgb(r, g, b)
}
