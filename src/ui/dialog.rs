//! 查找和跳转使用菜单主题，保存提示使用独立的模态样式。

use eframe::egui::{
    self, Color32, Frame, Id, Rect, Response, RichText, Stroke, StrokeKind, Ui, Visuals,
};

pub(super) const NAVIGATION_FIELD_WIDTH: f32 = 168.0;
pub(super) const ACTION_HEIGHT: f32 = 28.0;

/// 导航输入区与菜单按钮同高，并为当前主题的字形留足空间。
pub(super) fn menu_row_height(ui: &Ui) -> f32 {
    ui.spacing()
        .interact_size
        .y
        .max(ui.text_style_height(&egui::TextStyle::Button))
}

/// 输入框内的图标沿用菜单图标宽度和两侧间距。
pub(super) fn field_icon_space(ui: &Ui) -> f32 {
    ui.spacing().icon_width + 2.0 * ui.spacing().icon_spacing
}

/// 保存确认框使用单独的面板底色和阴影。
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
    let focused = ui.memory(|memory| memory.has_focus(field_id));
    let (widget, stroke) = if focused {
        (&visuals.widgets.active, visuals.selection.stroke)
    } else {
        let idle = &visuals.widgets.inactive;
        (idle, idle.bg_stroke)
    };
    ui.painter().rect(
        rect,
        widget.corner_radius,
        visuals.text_edit_bg_color(),
        stroke,
        StrokeKind::Inside,
    );
}

/// 位置图标单独绘制，让窄窗口中的剩余宽度全部留给目标位置。
pub(super) fn jump_field(ui: &mut Ui, field_id: Id, target: &mut String) -> Response {
    let width = (ui.ctx().content_rect().width() - 100.0).clamp(1.0, NAVIGATION_FIELD_WIDTH);
    let (field, _) =
        ui.allocate_exact_size(egui::vec2(width, menu_row_height(ui)), egui::Sense::hover());
    paint_field(ui, field, field_id);
    let icon_space = field_icon_space(ui);
    let center = field.left_center() + egui::vec2(icon_space / 2.0, 0.0);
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
        field.min + egui::vec2(icon_space, 0.0),
        field.max - egui::vec2(ui.spacing().icon_spacing, 0.0),
    );
    ui.place(
        text,
        egui::TextEdit::singleline(target)
            .id(field_id)
            .hint_text("Byte offset, %, or :line")
            .char_limit(40)
            .font(egui::TextStyle::Button)
            .frame(false)
            .margin(0)
            .vertical_align(egui::Align::Center)
            .desired_width(text.width()),
    )
    .on_hover_text("Examples: 1024, 0x400, 80%, or :42")
}

/// 保存确认框以强调色区分主操作和次要操作。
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
