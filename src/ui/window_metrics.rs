//! 按当前原生窗口的装饰尺寸安排正文周边布局。

use eframe::egui::{Context, Id, Rect};

/// Wayland 等后端不公开窗口位置时，首次布局沿用紧凑状态栏高度。
pub(super) const FALLBACK_STATUS_HEIGHT: f32 = 24.0;

/// 返回当前窗口标题栏在 egui 坐标下的高度。全屏或暂时缺少边界时沿用最近的实测值。
pub(super) fn status_bar_height(ctx: &Context) -> f32 {
    let height = ctx.input(|input| {
        let viewport = input.viewport();
        if viewport.fullscreen == Some(true) || viewport.minimized == Some(true) {
            return None;
        }
        title_height(
            viewport.inner_rect?,
            viewport.outer_rect?,
            cfg!(windows) && viewport.maximized == Some(true),
        )
    });
    let key = Id::new(("原生标题栏高度", ctx.viewport_id()));
    let zoom = ctx.zoom_factor();
    ctx.data_mut(|memory| {
        // 原生逻辑点独立于显示器像素密度，也不会随应用内缩放改变。
        if let Some(height) = height {
            memory.insert_temp(key, height * zoom);
            height
        } else {
            memory
                .get_temp::<f32>(key)
                .map_or(FALLBACK_STATUS_HEIGHT, |native| native / zoom)
        }
    })
}

/// 两个矩形由 eframe 在同一坐标系交付，已包含系统 DPI 和应用缩放。
fn title_height(inner: Rect, outer: Rect, hidden_resize_border: bool) -> Option<f32> {
    if !inner.is_positive()
        || !inner.is_finite()
        || !outer.is_finite()
        || !outer.contains_rect(inner)
    {
        return None;
    }
    let mut height = inner.top() - outer.top();
    if hidden_resize_border {
        // Windows 最大化时四周的调整边框在可用区域外，底边厚度也给出了隐藏的顶边厚度。
        height -= outer.bottom() - inner.bottom();
    }
    (height > 0.0).then_some(height)
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{RawInput, ViewportId, pos2};

    #[test]
    fn title_height_follows_the_top_edge_at_native_scale() {
        let outer = Rect::from_min_max(pos2(-1200.0, -50.0), pos2(-100.0, 700.0));
        let inner = Rect::from_min_max(pos2(-1192.0, -11.0), pos2(-108.0, 692.0));
        assert_eq!(title_height(inner, outer, false), Some(39.0));
        assert_eq!(title_height(inner, outer, true), Some(31.0));
        assert_eq!(title_height(inner / 2.0, outer / 2.0, true), Some(15.5));
        assert_eq!(title_height(inner, inner, false), None);
        assert_eq!(title_height(outer, inner, false), None);
    }

    #[test]
    fn missing_decorations_keep_the_last_native_height_across_zoom() {
        let ctx = Context::default();
        let mut height = 0.0;
        let mut sample = |input: RawInput| {
            let _output = ctx.run(input, |ctx| height = status_bar_height(ctx));
            height
        };
        assert_eq!(sample(RawInput::default()), FALLBACK_STATUS_HEIGHT);
        let mut input = RawInput::default();
        let viewport = input.viewports.get_mut(&ViewportId::ROOT).unwrap();
        viewport.outer_rect = Some(Rect::from_min_max(pos2(0.0, 0.0), pos2(1200.0, 800.0)));
        viewport.inner_rect = Some(Rect::from_min_max(pos2(0.0, 32.0), pos2(1200.0, 800.0)));
        assert_eq!(sample(input), 32.0);
        ctx.set_zoom_factor(2.0);
        assert_eq!(sample(RawInput::default()), 16.0);
    }
}
