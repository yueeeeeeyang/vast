//! 搜索终端保留的屏幕网格，查询文字与键盘焦点仅归所属窗格。
use super::TerminalPane;
use crate::ui::{
    dialog,
    find::toolbar::{Toolbar, mode_button},
};
use eframe::egui::{self, Key, Modifiers};
use egui_term::TerminalBackend;
use std::time::Duration;

const TYPE_DELAY: Duration = Duration::from_millis(150);

pub(super) fn take_shortcut(ui: &egui::Ui) -> bool {
    let shortcut = TerminalPane::find_shortcut();
    ui.input_mut(|input| {
        let mut pressed = false;
        input.events.retain(|event| {
            if let egui::Event::Key {
                key,
                modifiers,
                pressed: down,
                ..
            } = event
                && *key == shortcut.logical_key
                && modifiers.matches_exact(shortcut.modifiers)
            {
                pressed |= down;
                return false;
            }
            true
        });
        pressed
    })
}

pub(super) struct TerminalFind {
    field: egui::Id,
    query: String,
    case_sensitive: bool,
    regex: bool,
    search_at: Option<f64>,
    restore_focus: bool,
    error: Option<String>,
}

impl TerminalPane {
    pub(in crate::ui) fn find_shortcut() -> egui::KeyboardShortcut {
        let modifiers = if cfg!(target_os = "macos") {
            Modifiers::COMMAND
        } else {
            Modifiers::CTRL | Modifiers::SHIFT
        };
        egui::KeyboardShortcut::new(modifiers, Key::F)
    }

    pub(in crate::ui) fn open_find(&mut self, ctx: &egui::Context) {
        let find = self.find.get_or_insert_with(|| TerminalFind {
            field: egui::Id::new(("terminal-find", self.backend.id())),
            query: String::new(),
            case_sensitive: false,
            regex: false,
            search_at: None,
            restore_focus: false,
            error: None,
        });
        ctx.memory_mut(|m| m.request_focus(find.field));
        ctx.request_repaint();
    }

    pub(in crate::ui) fn close_find(&mut self, ctx: &egui::Context) {
        if let Some(find) = self.find.take() {
            ctx.memory_mut(|m| m.surrender_focus(find.field));
            self.backend.clear_search();
            ctx.request_repaint();
        }
    }
}

impl TerminalFind {
    fn search(&mut self, backend: &mut TerminalBackend) {
        self.search_at = None;
        // 限制由正则编译器处理的单次粘贴大小，避免长日志被误贴进查询框时阻塞终端。
        self.error = if self.query.len() > 16 * 1024 {
            Some("查询过长，请缩短查找内容".into())
        } else {
            let expression = if self.regex {
                self.query.clone()
            } else {
                regex_syntax::escape(&self.query)
            };
            let flag = if self.case_sensitive { "-i" } else { "i" };
            backend
                .set_search(&format!("(?{flag}:{expression})"))
                .err()
                .map(|reason| format!("无法查找：{reason}"))
        };
    }

    /// 在终端网格上方留出工具栏，使顶部的命中也可见，窄窗格仍可用回车与 Esc 导航。
    pub(super) fn show(&mut self, ui: &mut egui::Ui, backend: &mut TerminalBackend) -> bool {
        if !ui.is_enabled() && ui.memory(|m| m.has_focus(self.field)) {
            // TextEdit 即使处在禁用的父 UI 中，已持有焦点时也可能读取键盘事件。
            ui.memory_mut(|m| m.surrender_focus(self.field));
            self.restore_focus = true;
        } else if ui.is_enabled() && self.restore_focus {
            ui.memory_mut(|m| m.request_focus(self.field));
            self.restore_focus = false;
        }
        let pane = ui.available_rect_before_wrap();
        let frame = egui::Frame::popup(ui.style());
        let height = dialog::navigation_field_size(ui, 0.0).y;
        let wanted = dialog::NAVIGATION_FIELD_WIDTH
            + 3.0 * (height + ui.spacing().item_spacing.x)
            + frame.total_margin().sum().x;
        let inset = dialog::NAVIGATION_RIGHT_INSET.min(pane.width().max(0.0) * 0.05);
        let right = pane.right() - inset;
        let bounds = pane
            .with_min_x((right - wanted).max(pane.left()))
            .with_max_x(right);
        let mut strip = ui.new_child(egui::UiBuilder::new().id_salt(self.field).max_rect(bounds));
        strip.shrink_clip_rect(bounds);
        let response = frame.show(&mut strip, |ui| {
            egui::containers::menu::menu_style(ui.style_mut());
            self.controls(ui, backend)
        });
        ui.advance_cursor_after_rect(response.response.rect.intersect(pane));
        response.inner
    }

    fn controls(&mut self, ui: &mut egui::Ui, backend: &mut TerminalBackend) -> bool {
        let mut changed = false;
        let mut navigate = None;
        let mut close = false;
        let width = ui.available_width();
        ui.horizontal(|ui| {
            let height = dialog::navigation_field_size(ui, 0.0).y;
            let buttons = width >= 200.0;
            let reserved = if buttons {
                3.0 * (height + ui.spacing().item_spacing.x)
            } else {
                0.0
            };
            let size = egui::vec2(
                (width - reserved).clamp(1.0, dialog::NAVIGATION_FIELD_WIDTH),
                height,
            );
            let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
            let field = if rect.width() >= 110.0 {
                let bar = Toolbar::from_rect(ui, rect);
                let field = bar.text_edit(ui, &mut self.query, self.field);
                if mode_button(
                    ui,
                    bar.case_button,
                    "Aa",
                    "Match case",
                    self.case_sensitive,
                    self.field,
                )
                .clicked()
                {
                    self.case_sensitive = !self.case_sensitive;
                    changed = true;
                }
                if mode_button(
                    ui,
                    bar.regex_button,
                    ".*",
                    "Use regular expression",
                    self.regex,
                    self.field,
                )
                .clicked()
                {
                    self.regex = !self.regex;
                    changed = true;
                }
                field
            } else {
                dialog::paint_field(ui, rect);
                ui.place(
                    rect,
                    egui::TextEdit::singleline(&mut self.query)
                        .font(egui::TextStyle::Button)
                        .frame(false)
                        .id(self.field)
                        .hint_text("Find")
                        .desired_width(rect.width()),
                )
            };
            changed |= field.changed();
            // 确认输入法候选时输入框仍有焦点，不能用同一次回车跳到另一处。
            if ui.is_enabled() && field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                navigate = Some(ui.input(|i| i.modifiers.shift));
            }
            if buttons {
                for (label, hint, backwards) in [
                    ("↑", "上一处（Shift+Enter）", true),
                    ("↓", "下一处（Enter）", false),
                ] {
                    if ui
                        .add_sized([height, height], egui::Button::new(label))
                        .on_hover_text(hint)
                        .clicked()
                    {
                        navigate = Some(backwards);
                    }
                }
                close = ui
                    .add_sized([height, height], egui::Button::new("×"))
                    .on_hover_text("关闭查找（Esc）")
                    .clicked();
            }
        });
        if ui.is_enabled() && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            close = true;
        }
        let now = ui.input(|i| i.time);
        if changed {
            self.error = None;
            backend.clear_search();
            self.search_at = (!self.query.is_empty()).then_some(now + TYPE_DELAY.as_secs_f64());
        }
        if let Some(at) = self.search_at {
            if at <= now || navigate.is_some() {
                self.search(backend);
            } else {
                ui.ctx()
                    .request_repaint_after(Duration::from_secs_f64(at - now));
            }
        } else if let Some(backwards) = navigate {
            backend.search_next(backwards);
        }
        if ui.is_enabled() && (changed || navigate.is_some()) {
            ui.memory_mut(|m| m.request_focus(self.field));
        }
        if let Some(error) = self.error.as_ref() {
            ui.add(
                egui::Label::new(egui::RichText::new(error).color(ui.visuals().error_fg_color))
                    .truncate(),
            )
            .on_hover_text(error);
        } else if !self.query.is_empty() && self.search_at.is_none() && !backend.has_search_match()
        {
            ui.label("无匹配");
        }
        close
    }
}

#[cfg(all(test, unix))]
mod tests;
