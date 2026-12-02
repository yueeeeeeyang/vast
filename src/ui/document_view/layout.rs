use eframe::egui::{self, Align2, FontId, Pos2, Rect, Sense};
use vast::{Row, Session, View};

use crate::ui::{
    EXTRA_GUTTER_DIGIT_WIDTH, FULL_WIDTH_GUTTER_DIGITS, GUTTER_BACKGROUND_TINT,
    GUTTER_LEFT_PADDING, ROW_PADDING, editor_font,
};

#[derive(Clone, Copy)]
pub(super) struct Gutter {
    pub(super) rect: Rect,
    number_right: f32,
    cells: f32,
}

pub(super) struct DocumentLayout {
    pub(super) bounds: Rect,
    pub(super) text_rect: Rect,
    pub(super) gutter: Option<Gutter>,
    pub(super) font: FontId,
    pub(super) cell: f32,
    pub(super) font_height: f32,
    pub(super) row_height: f32,
}

impl DocumentLayout {
    /// 按当前字体和文档行号位数分配正文，返回整块区域的指针响应。
    pub(super) fn allocate(
        ui: &mut egui::Ui,
        session: &Session,
        show_line_numbers: bool,
    ) -> (Self, egui::Response) {
        let font = editor_font();
        let (cell, font_height) =
            ui.fonts_mut(|fonts| (fonts.glyph_width(&font, '0'), fonts.row_height(&font)));
        let row_height = font_height.ceil() + ROW_PADDING;
        let (bounds, viewport) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
        let gutter = show_line_numbers.then(|| {
            let digits = session.line_number_digits().unwrap_or(1);
            // 大文件用字节数给行号位数定上界。高位预留得紧一些，首屏和末页共用同一栏宽。
            let full_digits = digits.min(FULL_WIDTH_GUTTER_DIGITS);
            let cells =
                full_digits as f32 + (digits - full_digits) as f32 * EXTRA_GUTTER_DIGIT_WIDTH;
            let number_right = bounds.left() + GUTTER_LEFT_PADDING + cells * cell;
            let edge = (number_right + cell / 2.0).min(bounds.right());
            let rect = Rect::from_min_max(bounds.min, Pos2::new(edge, bounds.bottom()));
            let visuals = ui.visuals();
            let fill = visuals
                .panel_fill
                .lerp_to_gamma(visuals.text_color(), GUTTER_BACKGROUND_TINT);
            ui.painter().rect_filled(rect, 0, fill);
            Gutter {
                rect,
                number_right,
                cells,
            }
        });
        let text_rect =
            bounds.with_min_x(gutter.map_or(bounds.left(), |gutter| gutter.rect.right()));
        (
            Self {
                bounds,
                text_rect,
                gutter,
                font,
                cell,
                font_height,
                row_height,
            },
            viewport,
        )
    }

    pub(super) fn row_capacity(&self) -> f32 {
        (self.text_rect.height() / self.row_height).max(1.0)
    }

    pub(super) fn columns(&self) -> usize {
        (self.text_rect.width() / self.cell).floor().max(1.0) as usize
    }

    pub(super) fn visible_rows(&self, inset: f32) -> usize {
        ((self.text_rect.height() + inset) / self.row_height).ceil() as usize
    }

    pub(super) fn row_top(&self, index: usize, inset: f32) -> f32 {
        self.text_rect.top() + index as f32 * self.row_height - inset
    }

    /// 行号始终与正文共用可见行和像素余量，折行的续行不重复显示行号。
    pub(super) fn paint_gutter(
        &self,
        ui: &mut egui::Ui,
        session: &Session,
        view: &View,
        rows: &[Row],
        inset: f32,
    ) {
        let Some(Gutter {
            rect: gutter_rect,
            number_right: gutter_right,
            cells: gutter_cells,
        }) = self.gutter
        else {
            return;
        };
        let gutter_left = gutter_rect.left() + GUTTER_LEFT_PADDING;
        let gutter_painter = ui.painter_at(gutter_rect);
        let visuals = ui.visuals();
        let mut number_color = visuals.weak_text_color();
        if visuals.dark_mode {
            number_color = number_color.lerp_to_gamma(visuals.text_color(), 0.5);
        }
        let (first_number, prefix, number_hint) =
            match (view.first_line_number, view.estimated_first_line_number) {
                (Some(exact), _) => (exact, "", None),
                (None, Some(estimate)) => (
                    estimate,
                    "≈",
                    Some("Estimated line number. Updates when indexing reaches this line."),
                ),
                (None, None) => (
                    1,
                    "+",
                    Some("Line number within this view while the file is being indexed."),
                ),
            };
        let last_number =
            first_number.saturating_add(view.logical_line_offset(rows.len().saturating_sub(1)));
        let label_digits = last_number.max(1).ilog10() + 1 + u32::from(!prefix.is_empty());
        // 仅在整页最长标签放不下时统一缩小行号，给估算标记和高位数字留足空间。
        let number_font =
            FontId::monospace(self.font.size * (gutter_cells / label_digits as f32).min(1.0));
        let mut number = first_number;
        for (index, row) in rows.iter().enumerate() {
            let y = self.row_top(index, inset);
            if !row.is_wrap_continuation() {
                if index != 0 {
                    number = number.saturating_add(1);
                }
                let number_rect = gutter_painter.text(
                    Pos2::new(gutter_right, y + self.font_height / 2.0),
                    Align2::RIGHT_CENTER,
                    number,
                    number_font.clone(),
                    number_color,
                );
                if !prefix.is_empty() {
                    gutter_painter.text(
                        number_rect.left_center(),
                        Align2::RIGHT_CENTER,
                        prefix,
                        number_font.clone(),
                        number_color,
                    );
                }
            }
            let line_rect = Rect::from_min_max(
                Pos2::new(gutter_rect.left(), y),
                Pos2::new(gutter_rect.right(), y + self.row_height),
            );
            let gutter = ui.interact(
                line_rect.intersect(gutter_rect),
                ui.id().with(("行号", index)),
                Sense::hover(),
            );
            if !row.invalid.is_empty() {
                gutter_painter.line_segment(
                    [
                        Pos2::new(gutter_left, y + self.font_height),
                        Pos2::new(gutter_right, y + self.font_height),
                    ],
                    (1.5, ui.visuals().warn_fg_color),
                );
                let mut ranges = row
                    .invalid
                    .iter()
                    .take(8)
                    .map(|range| format!("[{}, {})", range.start, range.end))
                    .collect::<Vec<_>>()
                    .join(", ");
                if row.invalid.len() > 8 {
                    ranges.push('…');
                }
                gutter.on_hover_text(format!(
                    "Invalid {} sequences: {}. Byte ranges: {ranges}",
                    session
                        .file_format()
                        .map_or("text", |format| format.encoding.name()),
                    row.invalid.len()
                ));
            } else {
                gutter.on_hover_ui(|ui| {
                    if let Some(hint) = number_hint {
                        ui.label(hint);
                    }
                    ui.label(format!("Starting at byte {}", row.start));
                });
            }
        }
    }
}
