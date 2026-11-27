//! 查找、跳转和保存提示共用浮层、输入框与主题墨色。

use eframe::egui::{
    self, Color32, Frame, Id, Rect, Response, RichText, Stroke, StrokeKind, Ui, Visuals,
};

pub(super) const FIELD_HEIGHT: f32 = 32.0;
pub(super) const ACTION_HEIGHT: f32 = 28.0;

/// 同一主题下的浮层使用一致的细边线与阴影，内边距可按内容密度调整。
pub(super) fn surface(visuals: &Visuals) -> Frame {
    Frame::NONE
        .fill(visuals.panel_fill)
        .inner_margin(6)
        .corner_radius(9)
        .stroke(visuals.widgets.noninteractive.bg_stroke)
        .shadow(egui::epaint::Shadow {
            offset: [0, 3],
            blur: 12,
            spread: 0,
            color: Color32::from_black_alpha(if visuals.dark_mode { 48 } else { 22 }),
        })
}

/// 多个控件共用输入区轮廓时，仅文本输入焦点点亮边线。
pub(super) fn paint_field(ui: &Ui, rect: Rect, field_id: Id) {
    let visuals = ui.visuals();
    let border = if ui.memory(|memory| memory.has_focus(field_id)) {
        visuals
            .extreme_bg_color
            .lerp_to_gamma(super::ink_color(visuals.dark_mode), 0.50)
    } else {
        visuals.widgets.noninteractive.bg_stroke.color
    };
    ui.painter().rect(
        rect,
        6.0,
        visuals.extreme_bg_color,
        Stroke::new(1.0_f32, border),
        StrokeKind::Inside,
    );
}

/// 位置图标单独绘制，让窄窗口中的剩余宽度全部留给目标位置。
pub(super) fn jump_field(ui: &mut Ui, field_id: Id, target: &mut String) -> Response {
    let width = (ui.ctx().content_rect().width() - 100.0).clamp(1.0, 220.0);
    let (field, _) = ui.allocate_exact_size(egui::vec2(width, FIELD_HEIGHT), egui::Sense::hover());
    paint_field(ui, field, field_id);
    let center = field.left_center() + egui::vec2(13.0, 0.0);
    let stroke = Stroke::new(1.4_f32, ui.visuals().weak_text_color());
    let tip = center + egui::vec2(3.0, 0.0);
    ui.painter()
        .line_segment([center - egui::vec2(5.0, 0.0), tip], stroke);
    ui.painter()
        .line_segment([tip - egui::vec2(3.5, 3.5), tip], stroke);
    ui.painter()
        .line_segment([tip + egui::vec2(-3.5, 3.5), tip], stroke);
    ui.painter().line_segment(
        [
            center + egui::vec2(6.0, -5.0),
            center + egui::vec2(6.0, 5.0),
        ],
        stroke,
    );
    let text = Rect::from_min_max(
        field.min + egui::vec2(26.0, 1.0),
        field.max - egui::vec2(6.0, 1.0),
    );
    ui.place(
        text,
        egui::TextEdit::singleline(target)
            .id(field_id)
            .hint_text("Byte offset, %, or :line")
            .char_limit(40)
            .font(egui::FontId::proportional(14.0))
            .frame(false)
            .margin(0)
            .vertical_align(egui::Align::Center)
            .desired_width(text.width()),
    )
    .on_hover_text("Examples: 1024, 0x400, 80%, or :42")
}

/// 保留原生按钮的键盘焦点和按压反馈，主操作使用与查找模式开关相同的墨色。
pub(super) fn action(ui: &mut Ui, label: &str, primary: bool) -> Response {
    let accent = super::ink_color(ui.visuals().dark_mode);
    let text = RichText::new(label).size(13.0);
    let button = if primary {
        egui::Button::new(text.color(accent))
            .fill(ui.visuals().extreme_bg_color.lerp_to_gamma(accent, 0.17))
    } else {
        egui::Button::new(text).frame_when_inactive(false)
    };
    ui.add(
        button
            .min_size(egui::vec2(54.0, ACTION_HEIGHT))
            .corner_radius(5),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}
