//! 查找工具条的布局与绘制。图标使用矢量笔触，以适应窗口缩放和系统主题。

use eframe::egui::{
    self, Align, Align2, FontId, Rect, Response, Sense, Stroke, StrokeKind, Ui, WidgetInfo,
    WidgetType, pos2, vec2,
};

use crate::ui::dialog::{field_icon_space, navigation_field_size, paint_field};

const COUNT_FONT_SIZE: f32 = 12.0;
const SPINNER_SIZE: f32 = 14.0;
const SPINNER_GAP: f32 = 4.0;

/// 总数尚在计算时，text 只包含当前序号和斜杠，右侧绘制独立的动画。
pub(super) struct Counter {
    pub(super) text: String,
    pub(super) loading: bool,
}

pub(in crate::ui) struct Toolbar {
    field: Rect,
    case_button: Rect,
    regex_button: Rect,
}

impl Toolbar {
    /// 输入区保持常用宽度，仅在窄窗口可能放不下完整数字时缩小。计数另按实际字形占位。
    pub(super) fn layout(ui: &mut Ui, length: u64) -> Self {
        let limit = length.saturating_add(1);
        let largest = ui.painter().layout_no_wrap(
            format!("{limit} / {limit}"),
            FontId::monospace(COUNT_FONT_SIZE),
            ui.visuals().text_color(),
        );
        let size = navigation_field_size(ui, largest.size().x);
        let (field, _) = ui.allocate_exact_size(size, Sense::hover());
        Self::from_rect(ui, field)
    }

    pub(in crate::ui) fn from_rect(ui: &Ui, field: Rect) -> Self {
        let slot_width = field_icon_space(ui);
        let slot = |right: f32| {
            Rect::from_min_max(
                pos2(right - slot_width, field.top()),
                pos2(right, field.bottom()),
            )
        };
        let regex_button = slot(field.right() - 2.0);
        let case_button = slot(regex_button.left() - 1.0);
        Self {
            field,
            case_button,
            regex_button,
        }
    }

    /// 输入框和模式开关共享一个轮廓。输入区单独接受键盘输入，按钮保持可独立聚焦。
    pub(in crate::ui) fn text_edit(
        &self,
        ui: &mut Ui,
        query: &mut String,
        field_id: egui::Id,
    ) -> Response {
        paint_field(ui, self.field);
        let icon_space = field_icon_space(ui);
        let lens = pos2(
            self.field.left() + icon_space / 2.0,
            self.field.center().y - 1.0,
        );
        let stroke = Stroke::new(1.4_f32, ui.visuals().weak_text_color());
        ui.painter().circle_stroke(lens, 4.2, stroke);
        ui.painter()
            .line_segment([lens + vec2(3.2, 3.2), lens + vec2(6.2, 6.2)], stroke);
        let field = Rect::from_min_max(
            self.field.min + vec2(icon_space, 0.0),
            self.case_button.left_bottom() - vec2(2.0, 0.0),
        );
        ui.place(
            field,
            egui::TextEdit::singleline(query)
                .id(field_id)
                .hint_text("Find")
                .font(egui::TextStyle::Button)
                .frame(false)
                .margin(0)
                .vertical_align(Align::Center)
                .desired_width(field.width()),
        )
    }

    /// 更新本查找栏的匹配模式；返回是否发生点击，供各自的搜索流程决定何时重查。
    pub(in crate::ui) fn mode_buttons(
        &self,
        ui: &mut Ui,
        scope: impl std::hash::Hash,
        case_sensitive: &mut bool,
        regex: &mut bool,
    ) -> bool {
        let mut changed = false;
        for (rect, symbol, label, active) in [
            (self.case_button, "Aa", "Match case", case_sensitive),
            (self.regex_button, ".*", "Use regular expression", regex),
        ] {
            if mode_button(ui, rect, symbol, label, *active, &scope).clicked() {
                *active = !*active;
                changed = true;
            }
        }
        changed
    }

    /// 用同一份字形布局计量与绘制。动画仅在后台统计尚未完成、并且计数可见时请求重绘。
    pub(super) fn show_count(&self, ui: &mut Ui, counter: Counter, hint: &str) -> Response {
        let color = ui.visuals().text_color();
        let hint = if counter.loading {
            format!("{hint} · Counting matches…")
        } else {
            hint.to_owned()
        };
        let label = format!("{hint}  {}", counter.text);
        let galley =
            ui.painter()
                .layout_no_wrap(counter.text, FontId::monospace(COUNT_FONT_SIZE), color);
        let spinner_width = if counter.loading {
            SPINNER_SIZE + SPINNER_GAP
        } else {
            0.0
        };
        let rect = Rect::from_min_size(
            self.field.right_top() + vec2(ui.spacing().icon_spacing, 0.0),
            vec2(galley.size().x + spinner_width, self.field.height()),
        );
        let response = ui.allocate_rect(rect, Sense::hover());
        response.widget_info(|| WidgetInfo::labeled(WidgetType::Label, true, label.as_str()));
        ui.painter().galley(
            pos2(rect.left(), rect.center().y - galley.size().y / 2.0),
            galley,
            color,
        );
        if counter.loading {
            let center = pos2(rect.right() - SPINNER_SIZE / 2.0, rect.center().y);
            egui::Spinner::new().paint_at(
                ui,
                Rect::from_center_size(center, egui::Vec2::splat(SPINNER_SIZE)),
            );
        }
        response.on_hover_text(hint)
    }
}

/// 两个模式开关始终可用。切换时可保留键盘焦点和屏幕阅读器的选中语义。
fn mode_button(
    ui: &mut Ui,
    rect: Rect,
    symbol: &str,
    label: &str,
    active: bool,
    scope: impl std::hash::Hash,
) -> Response {
    let response = ui.interact(rect, egui::Id::new((scope, label)), Sense::click());
    response.widget_info(|| WidgetInfo::selected(WidgetType::Checkbox, true, active, label));
    let visuals = ui.style().interact_selectable(&response, active);
    let surface = rect.shrink(1.0);
    let stroke = if response.has_focus() {
        ui.visuals().selection.stroke
    } else {
        visuals.bg_stroke
    };
    ui.painter().rect(
        surface,
        visuals.corner_radius,
        visuals.weak_bg_fill,
        stroke,
        StrokeKind::Inside,
    );
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        symbol,
        egui::TextStyle::Button.resolve(ui.style()),
        visuals.text_color(),
    );
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(label)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::dialog::NAVIGATION_FIELD_WIDTH;

    #[test]
    fn keyboard_activation_toggles_only_the_focused_mode_in_its_own_bar() {
        let ctx = egui::Context::default();
        let mut modes = [(false, false); 2];
        let scopes = ["文档查找", "终端查找"];
        let frame = |focus: Option<(&str, &str)>, modes: &mut [(bool, bool); 2]| {
            let mut input = egui::RawInput::default();
            if let Some((scope, label)) = focus {
                ctx.memory_mut(|memory| memory.request_focus(egui::Id::new((scope, label))));
                input.events.push(egui::Event::Key {
                    key: egui::Key::Space,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            let mut changed = [false; 2];
            let _output = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    for (index, (case, regex)) in modes.iter_mut().enumerate() {
                        let bar = Toolbar::layout(ui, 0);
                        changed[index] |= bar.mode_buttons(ui, scopes[index], case, regex);
                    }
                });
            });
            changed
        };
        assert_eq!(frame(None, &mut modes), [false, false]);
        assert_eq!(
            frame(Some((scopes[0], "Match case")), &mut modes),
            [true, false]
        );
        assert_eq!(modes, [(true, false), (false, false)]);
        assert_eq!(
            frame(Some((scopes[1], "Use regular expression")), &mut modes),
            [false, true]
        );
        assert_eq!(modes, [(true, false), (false, true)]);
    }

    #[test]
    fn two_full_width_counts_fit_with_all_controls_in_the_minimum_window() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(540.0, 280.0));
        let text = format!("{} / {}", u64::MAX, u64::MAX);
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let bar = Toolbar::layout(ui, u64::MAX);
                    let galley = ui.painter().layout_no_wrap(
                        text.clone(),
                        FontId::monospace(12.0),
                        ui.visuals().text_color(),
                    );
                    let counter = Counter {
                        text: text.clone(),
                        loading: false,
                    };
                    let rect = bar.show_count(ui, counter, "全文命中").rect;
                    assert!((galley.size().x - rect.width()).abs() < 0.01);
                    assert_eq!(rect.left() - bar.field.right(), ui.spacing().icon_spacing);
                    assert!(
                        bar.case_button.left() - bar.field.left() > 42.0,
                        "输入文本还要留出至少一个汉字的空间"
                    );
                    assert!(screen.contains_rect(rect));
                });
            },
        );
        assert!(
            output
                .shapes
                .iter()
                .any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.job.text == text))
        );
    }

    #[test]
    fn loading_total_uses_only_the_visible_text_and_animates_until_the_count_arrives() {
        let ctx = egui::Context::default();
        let frame = |time, total| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1300.0, 900.0))),
                time: Some(time),
                ..Default::default()
            };
            let output = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let row = ui.scope(|ui| {
                        let bar = Toolbar::layout(ui, 100 << 30);
                        let counter = crate::ui::find::count_display(
                            &vast::SearchCounts {
                                current: Some(53),
                                total,
                            },
                            &vast::SearchStatus::Found(100..104),
                            false,
                            false,
                        );
                        let galley = ui.painter().layout_no_wrap(
                            counter.text.clone(),
                            FontId::monospace(COUNT_FONT_SIZE),
                            ui.visuals().text_color(),
                        );
                        let width = galley.size().x
                            + if total.is_none() {
                                SPINNER_SIZE + SPINNER_GAP
                            } else {
                                0.0
                            };
                        let rect = bar.show_count(ui, counter, "当前 / 全部").rect;
                        assert_eq!(rect.left() - bar.field.right(), ui.spacing().icon_spacing);
                        assert_eq!(bar.field.width(), NAVIGATION_FIELD_WIDTH);
                        assert!((width - rect.width()).abs() < 0.01);
                        rect
                    });
                    assert_eq!(
                        row.response.rect.right(),
                        row.inner.right(),
                        "计数右侧不应另行占位"
                    );
                });
            });
            let mut arc = None;
            let mut text = None;
            for item in output.shapes {
                match item.shape {
                    egui::Shape::Path(path) if !path.closed => arc = Some(path.points),
                    egui::Shape::Text(shape) => text = Some(shape.galley.job.text.clone()),
                    _ => {}
                }
            }
            (arc, text.unwrap())
        };
        let (first, prefix) = frame(0.25, None);
        let (second, _) = frame(0.50, None);
        assert_eq!(prefix, "53 /");
        assert_ne!(first.unwrap(), second.unwrap());
        let (finished, count) = frame(0.75, Some(51200));
        assert!(finished.is_none());
        assert_eq!(count, "53 / 51200");
    }
}
