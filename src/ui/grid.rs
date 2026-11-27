use eframe::egui::{Color32, FontId, Painter, Pos2};
use vast::display_columns;

/// 将已裁切的文本绘制在视口列网格上，返回绘制片段占用的逻辑列数。
pub(super) fn paint(
    painter: &Painter,
    origin: Pos2,
    text: &str,
    font: &FontId,
    cell: f32,
    color: Color32,
) -> usize {
    if text.is_ascii() {
        let galley = painter.layout_no_wrap(text.to_owned(), font.clone(), color);
        painter.galley(origin, galley, color);
        return text.len();
    }
    let mut chars = text.char_indices().peekable();
    let mut column = 0;
    while let Some((start, glyph)) = chars.next() {
        let mut width = display_columns(glyph);
        if glyph.is_ascii() {
            // 常见日志的 ASCII 部分共用等宽字体，整段排版可减少图元和字体缓存访问。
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
        let galley = painter.layout_no_wrap(text[start..end].to_owned(), font.clone(), color);
        let pos = Pos2::new(origin.x + column as f32 * cell, origin.y);
        painter.galley(pos, galley, color);
        column += width;
    }
    column
}
