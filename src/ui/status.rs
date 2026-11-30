//! 状态栏沿用正文的显示格。可见光标取自当前布局，只有离屏或长行片段才需要后台查询。

use super::{FONT_SIZE, Reader, edit_cursor::row_column};
use eframe::egui::{self, Align, FontId, Label, Layout, Rect, Response, Ui, UiBuilder};
use vast::{CaretPositionTask, FileFormat, LineEnding, Session};

#[derive(Default)]
pub(super) struct CaretStatus {
    key: Option<(u64, u64)>,
    line: Option<u64>,
    column: Option<u64>,
    estimated_line: Option<u64>,
    task: Option<CaretPositionTask>,
    error: Option<String>,
}

impl CaretStatus {
    /// 位置按文档版本和字节缓存，滚动或打开浮层时仍显示原来的光标。
    fn update(&mut self, session: &Session, byte: u64) {
        let key = (session.revision(), byte);
        if self.key != Some(key) {
            *self = Self {
                key: Some(key),
                ..Self::default()
            };
        }
        if self.line.is_some() && self.column.is_some() || self.error.is_some() {
            return;
        }
        if byte == 0 {
            self.line = Some(1);
            self.column = Some(1);
            return;
        }
        if let Some(view) = session.view()
            && let Some((index, row, local)) = view.rows.iter().enumerate().find_map(|(i, row)| {
                row_column(row, byte).map(|column| (i as u64, row, column as u64))
            })
        {
            self.line = view.first_line_number.map(|line| line + index);
            self.estimated_line = view.estimated_first_line_number.map(|line| line + index);
            self.column = row.first_display_column().map(|column| column + local + 1);
            if self.line.is_some() && self.column.is_some() {
                self.task = None;
                return;
            }
        }
        if let Some(result) = self.task.as_ref().and_then(CaretPositionTask::poll) {
            self.task = None;
            match result {
                Ok((line, column)) => {
                    self.line = Some(line);
                    self.column = Some(column);
                }
                Err(error) => self.error = Some(error.to_string()),
            }
        } else if self.task.is_none() && !session.is_loading() {
            match session.resolve_caret(byte) {
                Ok(task) => self.task = task,
                Err(error) => self.error = Some(error.to_string()),
            }
        }
    }

    fn label(&self) -> String {
        let line = self
            .line
            .map(|v| v.to_string())
            .or_else(|| self.estimated_line.map(|v| format!("≈{v}")))
            .unwrap_or_else(|| "—".into());
        let column = self.column.map_or_else(|| "—".into(), |v| v.to_string());
        format!("Ln {line}  Col {column}")
    }
}

fn encoding_label(format: FileFormat) -> String {
    let bom = if format.has_bom { " BOM" } else { "" };
    let invalid = if format.has_invalid_encoding {
        " (invalid bytes)"
    } else {
        ""
    };
    format!("{}{bom}{invalid}", format.encoding.name())
}

fn line_ending_label(format: FileFormat) -> &'static str {
    match (format.line_ending, format.complete) {
        (LineEnding::None, true) => "None",
        (LineEnding::None, false) => "Scanning",
        (LineEnding::Lf, true) => "LF",
        (LineEnding::CrLf, true) => "CRLF",
        (LineEnding::Cr, true) => "CR",
        (LineEnding::Lf, false) => "LF (scanning)",
        (LineEnding::CrLf, false) => "CRLF (scanning)",
        (LineEnding::Cr, false) => "CR (scanning)",
        (LineEnding::Mixed, _) => "Mixed",
    }
}

/// egui 的强调文字只改变前景色。复用同一组字形横向扩一笔，中文回退字体也能得到粗体。
fn bold_label(ui: &mut Ui, text: &str) -> Response {
    const STROKE_EM: f32 = 0.04;
    let scale = ui.pixels_per_point();
    let stroke = (FONT_SIZE * STROKE_EM * scale).round().max(1.0) / scale;
    let ink = ui.visuals().text_color();
    let mut job = egui::text::LayoutJob::simple_singleline(
        text.to_owned(),
        FontId::proportional(FONT_SIZE),
        ink,
    );
    job.wrap =
        egui::text::TextWrapping::truncate_at_width((ui.available_width() - stroke).max(0.0));
    let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
    let response = ui.add(Label::new(galley.clone()).selectable(false));
    ui.painter().galley(
        response.rect.left_top() + egui::vec2(stroke, 0.0),
        galley,
        ink,
    );
    response
}

impl Reader {
    /// 先分配正文和轨道，再绘制本帧输入产生的状态；欢迎页继续占用整窗。
    pub(super) fn document_with_status(&mut self, ui: &mut Ui) {
        if self.session.as_ref().and_then(Session::length).is_none() {
            self.document(ui);
            return;
        }
        let bounds = ui.available_rect_before_wrap();
        let top = (bounds.bottom() - super::window_metrics::status_bar_height(ui.ctx()))
            .max(bounds.top());
        let content = Rect::from_min_max(bounds.min, egui::pos2(bounds.right(), top));
        let mut document = ui.new_child(UiBuilder::new().max_rect(content));
        document.shrink_clip_rect(content);
        self.document(&mut document);

        let Some(session) = self.session.as_ref() else {
            return;
        };
        let format = session.file_format();
        if format.is_some() {
            self.status.update(session, self.caret_byte());
        }
        let bar = Rect::from_min_max(egui::pos2(bounds.left(), top), bounds.max);
        let visuals = ui.visuals();
        let ink = visuals.text_color();
        ui.painter()
            .rect_filled(bar, 0, visuals.panel_fill.lerp_to_gamma(ink, 0.025));
        ui.painter().hline(
            bar.x_range(),
            top,
            (1.0, visuals.panel_fill.lerp_to_gamma(ink, 0.15)),
        );
        let mut strip = ui.new_child(
            UiBuilder::new()
                .max_rect(bar.shrink2(egui::vec2(10.0, 0.0)))
                .layout(Layout::right_to_left(Align::Center)),
        );
        strip.shrink_clip_rect(bar);
        strip.spacing_mut().item_spacing.x = 14.0;
        let position = if format.is_some() {
            self.status.label()
        } else {
            "Ln —  Col —".into()
        };
        bold_label(&mut strip, &position).on_hover_text(
            self.status
                .error
                .as_deref()
                .or_else(|| session.error())
                .unwrap_or("Lines and columns start at 1. Columns count display cells."),
        );
        bold_label(&mut strip, format.map_or("EOL —", line_ending_label))
            .on_hover_text("Line endings");
        bold_label(
            &mut strip,
            &format.map_or_else(|| "Encoding —".to_owned(), encoding_label),
        )
        .on_hover_text("File encoding");
        if session.is_editable() {
            bold_label(&mut strip, "Editable");
        } else {
            let mode = bold_label(&mut strip, "Read-only");
            if let Some(reason) = session.read_only_reason().or_else(|| session.error()) {
                mode.on_hover_text(reason);
            }
        }
        let path_box = strip.available_rect_before_wrap();
        if path_box.is_positive() {
            let mut left = strip.new_child(
                UiBuilder::new()
                    .max_rect(path_box)
                    .layout(Layout::left_to_right(Align::Center)),
            );
            left.shrink_clip_rect(path_box);
            bold_label(&mut left, &session.path().to_string_lossy());
        }
    }
}
