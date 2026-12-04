//! 状态栏沿用正文的显示格。可见光标取自当前布局，只有离屏或长行片段才需要后台查询。

use super::{Reader, edit_cursor::row_cursor, editor_font};
use eframe::egui::{self, Align, Color32, Label, Layout, Rect, RichText, Ui, UiBuilder};
use std::path::is_separator;
use unicode_segmentation::UnicodeSegmentation;
use vast::{CaretPositionTask, FileFormat, LanguageMode, LineEnding, Session, SyntaxLanguage};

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
    pub(super) fn update(&mut self, session: &Session, byte: u64) {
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
                row_cursor(row, byte).map(|(column, _)| (i, row, column as u64))
            })
        {
            let offset = view.logical_line_offset(index);
            self.line = view.first_line_number.map(|line| line + offset);
            self.estimated_line = view.estimated_first_line_number.map(|line| line + offset);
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
        format!("Ln{line} Col{column}")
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

/// 状态字段与正文共用字体；窗口变窄时在一行内省略，保留悬停查看全文的能力。
fn status_label(text: &str) -> Label {
    Label::new(RichText::new(text).font(editor_font()))
        .truncate()
        .selectable(false)
}

const PLAIN_TEXT: &str = "Plain Text";
const COMPACT_STATUS_WIDTH: f32 = 640.0;

/// 菜单向上展开，在小窗口中可滚动到列表末尾。
fn select_language(button: &egui::Response, session: &mut Session) {
    egui::Popup::menu(button)
        .width(144.0)
        .align(egui::RectAlign::TOP_END)
        .show(|ui| {
            let top = ui.next_widget_position().y;
            let mut choice = |ui: &mut Ui, mode, name| {
                if ui
                    .selectable_label(session.language_mode() == mode, name)
                    .clicked()
                {
                    session.set_language_mode(mode);
                    ui.close();
                }
            };
            choice(ui, LanguageMode::Auto, "Auto Detect");
            choice(ui, LanguageMode::PlainText, PLAIN_TEXT);
            ui.separator();
            // 将恢复自动和纯文本固定在顶部，滚动较长的语言清单后仍能一键恢复。
            let header = ui.next_widget_position().y - top;
            let height = button.rect.top()
                - ui.ctx().content_rect().top()
                - egui::Frame::popup(ui.style()).total_margin().sum().y
                - header;
            egui::ScrollArea::vertical()
                .max_height(height.max(0.0))
                .show(ui, |ui| {
                    for language in SyntaxLanguage::all() {
                        choice(ui, LanguageMode::Manual(language), language.name());
                    }
                });
        });
}

/// 按实际字体宽度保留末尾的完整目录；文件名本身过宽时从字素边界保留尾部和扩展名。
fn show_path(ui: &mut Ui, path: &str) {
    const PREFIX: &str = ".../";
    let width = ui.available_width();
    let layout = |text| {
        ui.fonts_mut(|fonts| {
            fonts.layout_job(egui::text::LayoutJob::simple_singleline(
                text,
                editor_font(),
                Color32::PLACEHOLDER,
            ))
        })
    };
    let full = layout(path.to_owned());
    if full.size().x <= width {
        ui.add(Label::new(full).selectable(false));
        return;
    }

    let starts: Vec<_> = path
        .grapheme_indices(true)
        .map(|(start, _)| start)
        .collect();
    let shortened = |tail: &str| layout(format!("{PREFIX}{tail}"));
    let first = starts.partition_point(|&start| shortened(&path[start..]).size().x > width);
    let start = starts.get(first).copied().unwrap_or(path.len());
    let tail = &path[start..];
    let tail = if path[..start].ends_with(is_separator) {
        tail
    } else {
        tail.split_once(is_separator).map_or(tail, |(_, rest)| rest)
    };
    ui.add(Label::new(shortened(tail)).selectable(false))
        .on_hover_text(path);
}

/// 不同类型的活动窗格共用底部状态栏的背景、字体和可用宽度。
fn status_strip(ui: &mut Ui, bar: Rect) -> Ui {
    let background = if ui.visuals().dark_mode {
        Color32::from_rgb(0x24, 0x56, 0x37)
    } else {
        Color32::from_rgb(0x17, 0x5a, 0x68)
    };
    let ink = Color32::from_rgb(0xf0, 0xfa, 0xfb);
    ui.painter().rect_filled(bar, 0, background);
    ui.painter().hline(
        bar.x_range(),
        bar.top(),
        (1.0, background.lerp_to_gamma(ink, 0.22)),
    );
    let horizontal_margin = if bar.width() < COMPACT_STATUS_WIDTH {
        4.0
    } else {
        10.0
    };
    let mut strip = ui.new_child(
        UiBuilder::new()
            .max_rect(bar.shrink2(egui::vec2(horizontal_margin, 0.0)))
            .layout(Layout::right_to_left(Align::Center)),
    );
    strip.shrink_clip_rect(bar);
    strip.spacing_mut().item_spacing.x = 14.0;
    // 通过栏内控件的前景色绘制，省略路径的悬浮提示可继续使用弹层自己的文字颜色。
    let visuals = strip.visuals_mut();
    visuals.disabled_alpha = 0.75;
    visuals.widgets.noninteractive.fg_stroke.color = ink;
    visuals.widgets.inactive.fg_stroke.color = ink;
    visuals.widgets.hovered.fg_stroke.color = Color32::WHITE;
    visuals.widgets.active.fg_stroke.color = Color32::WHITE;
    strip
}

fn status_path(strip: &mut Ui, path: Option<&std::path::Path>) {
    let bounds = strip.available_rect_before_wrap();
    if bounds.is_positive() {
        let mut left = strip.new_child(
            UiBuilder::new()
                .max_rect(bounds)
                .layout(Layout::left_to_right(Align::Center)),
        );
        left.shrink_clip_rect(bounds);
        if let Some(path) = path {
            show_path(&mut left, &path.to_string_lossy());
        } else {
            left.add(status_label(super::file_actions::UNTITLED_NAME));
        }
    }
}

pub(super) fn terminal_bar(ui: &mut Ui, bar: Rect, terminal: &super::terminal::TerminalPane) {
    let mut strip = status_strip(ui, bar);
    if let Some(status) = terminal.status() {
        strip.add(status_label(status));
    }
    status_path(&mut strip, Some(terminal.directory()));
}

impl Reader {
    /// 在窗口底部的公共区域显示活动窗格本帧的光标位置和文件状态。
    pub(super) fn show_status_bar(&mut self, ui: &mut Ui, bar: Rect) {
        if let Some(media) = self.documents.media() {
            let mut strip = status_strip(ui, bar);
            strip.add(status_label(media.kind().label()));
            status_path(&mut strip, Some(media.path()));
            return;
        }
        let Some(session) = self.documents.display() else {
            return;
        };
        let format = self.documents.source().and_then(Session::file_format);
        // 阅读模式单独绘制 Markdown，仍可报告原文插入点。
        if format.is_some() && self.markdown.mode == super::markdown::Mode::Reading {
            self.status.update(session, self.caret_byte());
        }
        let mut strip = status_strip(ui, bar);
        // 在窄窗口为长编码名和语言名收紧留白，给文件名末尾保留空间。
        strip.spacing_mut().item_spacing.x = if bar.width() < COMPACT_STATUS_WIDTH {
            2.0
        } else {
            8.0
        };
        let position = if format.is_some() {
            self.status.label()
        } else {
            "Ln— Col—".into()
        };
        strip.add(status_label(&position)).on_hover_text(
            self.status
                .error
                .as_deref()
                .or_else(|| session.error())
                .unwrap_or("Lines and columns start at 1. Columns count display cells."),
        );
        let language = session
            .highlight_language()
            .map_or(PLAIN_TEXT, SyntaxLanguage::name);
        let language_button = strip
            .add(status_label(language).sense(egui::Sense::click()))
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(match session.language_mode() {
                LanguageMode::Auto => "Language detected automatically. Click to change.",
                _ => "Language set manually. Click to change or restore Auto Detect.",
            });
        strip
            .add(status_label(format.map_or("EOL —", line_ending_label)))
            .on_hover_text("Line endings");
        let encoding = format.map_or_else(|| "Encoding —".to_owned(), encoding_label);
        let blocker = self.encoding_reopen_blocker(format);
        let encoding_button = strip.add_enabled(
            blocker.is_none(),
            status_label(&encoding).sense(egui::Sense::click()),
        );
        let encoding_button = if let Some(reason) = blocker {
            encoding_button.on_disabled_hover_text(reason)
        } else {
            encoding_button
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text("选择编码并重新打开原文件")
        };
        if session.is_decompiled() {
            strip
                .add(status_label("Decompiled · Read-only"))
                .on_hover_text("当前显示由字节码还原的 Java 源码，可通过 Save As… 另存。");
        } else if self.documents.is_formatted_json() {
            strip
                .add(status_label("JSON 预览"))
                .on_hover_text("取消勾选 Format JSON 可编辑原文。");
        } else if self.json.task.is_some() {
            strip
                .add(status_label("正在格式化 JSON…"))
                .on_hover_text("可在右键菜单取消格式化。");
        } else if self.markdown.mode == super::markdown::Mode::Reading {
            strip
                .add(status_label("Read-only"))
                .on_hover_text("Markdown 阅读模式");
        } else if session.is_editable() {
            strip.add(status_label("Editable"));
        } else {
            let mode = strip.add(status_label("Read-only"));
            if let Some(reason) = session.read_only_reason().or_else(|| session.error()) {
                mode.on_hover_text(reason);
            }
        }
        let path = self.documents.source().and_then(Session::path);
        status_path(&mut strip, path);
        if let Some(session) = self.documents.display_mut() {
            select_language(&language_button, session);
        }
        if encoding_button.enabled() {
            egui::Popup::menu(&encoding_button)
                .align(egui::RectAlign::TOP_START)
                .show(|ui| self.reopen_encoding_choices(ui, format));
        } else {
            egui::Popup::close_id(ui.ctx(), egui::Popup::default_response_id(&encoding_button));
        }
    }
}
