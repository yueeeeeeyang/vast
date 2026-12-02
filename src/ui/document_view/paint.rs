use eframe::egui::{self, Align2, Pos2, Rect, Vec2};
use vast::{Row, Session, WindowOffset};

use super::layout::DocumentLayout;
use crate::ui::{Reader, find, grid};

#[derive(Default)]
pub(super) struct PaintFeedback {
    pub(super) move_find_bar: bool,
    pub(super) caret_visible: bool,
}

impl Reader {
    /// 绘制可见行；遮住查找命中或光标不在屏内时，由调用者在画完滚动条后处理。
    pub(super) fn paint_document_rows(
        &self,
        ui: &mut egui::Ui,
        layout: &DocumentLayout,
        session: &Session,
        visible_rows: usize,
        selecting_text: bool,
        paint_caret: bool,
    ) -> PaintFeedback {
        let Some((view, highlights)) = session.view_for_paint() else {
            return PaintFeedback::default();
        };
        let selection = self.editor.painted_cursor.selection();
        let mut feedback = PaintFeedback::default();
        let current_view = session.view().is_some();
        let marked_byte = self.marked_byte().filter(|_| current_view);
        let text_painter = ui.painter_at(layout.text_rect);
        let find_rect = self
            .find_match()
            .and_then(|_| ui.memory(|memory| memory.area_rect(egui::Id::new(find::AREA_ID))));
        let rows = &view.rows[..visible_rows.min(view.rows.len())];
        layout.paint_gutter(ui, session, view, rows, self.scroll.displayed_inset);
        for (index, row) in rows.iter().enumerate() {
            let y = layout.row_top(index, self.scroll.displayed_inset);
            let origin = Pos2::new(
                layout.text_rect.left() - row.leading_clip as f32 * layout.cell,
                y,
            );
            let mut marked_columns = None;
            if selecting_text
                && !selection.is_empty()
                && let Some((_, columns, highlight)) = match_bounds(
                    row,
                    &selection,
                    origin,
                    layout.cell,
                    layout.font_height,
                    view.horizontal_offset,
                )
            {
                marked_columns = Some(columns);
                text_painter.rect_filled(highlight, 0.0, ui.visuals().selection.bg_fill);
            }
            if current_view
                && let Some(hit) = self.find_match()
                && let Some((covered, columns, highlight)) = match_bounds(
                    row,
                    hit,
                    origin,
                    layout.cell,
                    layout.font_height,
                    view.horizontal_offset,
                )
            {
                let clip = text_painter.clip_rect();
                let obscured =
                    find_rect.is_some_and(|popup| popup.intersects(highlight.intersect(clip)));
                // 长命中的起点优先，避免两端各遮住一行时浮层来回移动。
                if covered.start == hit.start && obscured && !session.is_loading() {
                    feedback.move_find_bar = true;
                }
                marked_columns = Some(columns);
                text_painter.rect_filled(highlight, 0.0, ui.visuals().selection.bg_fill);
            }
            if let Some(offset) = marked_byte
                && let Some(index) =
                    target_character(row, view.rows.get(index + 1).map(|next| next.start), offset)
            {
                let column: usize = row
                    .text
                    .chars()
                    .take(index)
                    .map(vast::display_columns)
                    .sum();
                let x = origin.x + column as f32 * layout.cell;
                text_painter.line_segment(
                    [Pos2::new(x, y), Pos2::new(x, y + layout.font_height)],
                    (2.0, ui.visuals().selection.stroke.color),
                );
            }
            let ink = grid::RowInk::new(row, &highlights, ui.visuals(), marked_columns);
            let painted_columns = ink.paint(&text_painter, origin, &layout.font, layout.cell);
            let preview_x = origin.x + painted_columns as f32 * layout.cell;
            if let Some(glyph) = row.right_preview
                && preview_x < layout.text_rect.right()
            {
                text_painter.text(
                    Pos2::new(preview_x, y),
                    Align2::LEFT_TOP,
                    glyph,
                    layout.font.clone(),
                    ink.preview_color(),
                );
            }
            if paint_caret {
                let first_cell =
                    Rect::from_min_size(origin, egui::vec2(layout.cell, layout.font_height));
                feedback.caret_visible |= self.editor.paint_caret(
                    ui,
                    &text_painter,
                    row,
                    first_cell,
                    &layout.font,
                    ink.plain,
                );
            }
        }
        feedback
    }
}

/// 非空匹配染色；零宽匹配在插入点绘制窄条，使空行与文件末尾也有可见反馈。
fn match_bounds(
    row: &Row,
    hit: &std::ops::Range<u64>,
    origin: Pos2,
    cell: f32,
    height: f32,
    horizontal: u64,
) -> Option<(std::ops::Range<u64>, std::ops::Range<usize>, Rect)> {
    let (covered, columns) = if hit.is_empty() {
        // 短行已被横向滚动完全移出时，空文本片段没有可见的插入点。
        if horizontal > row.width_columns {
            return None;
        }
        let at = hit.start;
        let end = row.document_offset(WindowOffset(row.text.len()))?.0;
        let column = if (row.start..=end).contains(&at) {
            let index = target_character(row, None, at)?;
            row.text
                .chars()
                .take(index)
                .map(vast::display_columns)
                .sum()
        } else {
            row.project_range(&(at..at.checked_add(1)?))?.1.start
        };
        (hit.clone(), column..column)
    } else {
        row.project_range(hit)?
    };
    let x = origin.x + columns.start as f32 * cell;
    let width = if hit.is_empty() {
        2.0
    } else {
        columns.len() as f32 * cell
    };
    Some((
        covered,
        columns,
        Rect::from_min_size(Pos2::new(x, origin.y), Vec2::new(width, height)),
    ))
}

/// 求精确跳转落在的显示字符。若给定字节位于多字节字符内部，则定位到该字符。
pub(in crate::ui) fn target_character(
    row: &Row,
    next_start: Option<u64>,
    target: u64,
) -> Option<usize> {
    let end = row.document_offset(WindowOffset(row.text.len()))?.0;
    if row.wraps_to_next() && target == end {
        return None;
    }
    let right_edge = if row.continues_right {
        end
    } else {
        next_start
            .and_then(|start| start.checked_sub(1))
            .unwrap_or(end)
    };
    if !(row.start..=right_edge).contains(&target) {
        return None;
    }
    Some(
        row.text
            .char_indices()
            .map(|(byte, _)| byte)
            .chain([row.text.len()])
            .enumerate()
            .filter_map(|(index, byte)| {
                row.document_offset(WindowOffset(byte))
                    .map(|position| (index, position.0))
            })
            .take_while(|&(_, offset)| offset <= target)
            .last()?
            .0,
    )
}
