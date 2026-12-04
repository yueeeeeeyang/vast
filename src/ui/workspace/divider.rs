//! 分隔线的透明拖动区域独占按下事件，跨窗格移动时仍按最初抓住的分隔线调整。
use eframe::egui::{
    self, CursorIcon, Event, InputOptions, LayerId, PointerButton, Pos2, Rect, Vec2,
};

use super::Workspace;
use crate::ui::split::{Axis, Divider, PaneId, PaneRects, SplitLayout};

const HOVER_STROKE_BLEND: f32 = 0.25;

/// 热区从线向右或向下展开，相邻窗格贴右、贴底的滚动条仍可拖动。
pub(super) fn grip_rect(ui: &egui::Ui, line: Rect, parent: Rect, axis: Axis) -> Rect {
    let axis = axis.index();
    let mut grip = line;
    let room = parent.max[axis] - grip.max[axis];
    grip.max[axis] += (2.0 * ui.style().interaction.resize_grab_radius_side).min(room * 0.5);
    grip
}

/// 在正文之后统一绘制分隔线并设置光标，避免编辑区覆盖悬停和拖动反馈。
pub(super) fn paint_divider(ui: &egui::Ui, line: Rect, cursor: CursorIcon, highlighted: bool) {
    let widgets = &ui.visuals().widgets;
    let border = widgets.noninteractive.bg_stroke.color;
    let color = if highlighted {
        border.lerp_to_gamma(widgets.hovered.bg_stroke.color, HOVER_STROKE_BLEND)
    } else {
        border
    };
    ui.painter().rect_filled(line, 0, color);
    if highlighted {
        ui.ctx().set_cursor_icon(cursor);
    }
}

#[derive(Clone, Copy)]
pub(super) struct DividerDrag {
    id: PaneId,
    offset: Vec2,
    click_origin: Option<Pos2>,
    pressed_at: f64,
}

pub(super) struct DividerClick {
    id: PaneId,
    position: Pos2,
    time: f64,
}

impl DividerDrag {
    fn resize(self, layout: &mut SplitLayout, rects: &PaneRects, position: Pos2) -> bool {
        rects
            .dividers
            .iter()
            .find(|divider| divider.id == self.id)
            .is_some_and(|divider| layout.resize(divider, position - self.offset))
    }

    /// 双击须由同一热区的两次有效点击组成，交点处点击相邻分隔线会开始新的计数。
    fn finishes_double_click(
        self,
        last: &mut Option<DividerClick>,
        position: Pos2,
        time: f64,
        options: InputOptions,
    ) -> bool {
        let previous = last.take();
        if time - self.pressed_at > options.max_click_duration
            || !self
                .click_origin
                .is_some_and(|origin| origin.distance(position) <= options.max_click_dist)
        {
            return false;
        }
        if previous.is_some_and(|click| {
            click.id == self.id
                && time - click.time <= options.max_double_click_delay
                && click.position.distance(position) <= options.max_click_dist
        }) {
            return true;
        }
        *last = Some(DividerClick {
            id: self.id,
            position,
            time,
        });
        false
    }
}

impl Divider {
    fn layer(self) -> LayerId {
        LayerId::new(egui::Order::Middle, egui::Id::new(("窗格分隔线", self.id)))
    }

    fn cursor(self) -> CursorIcon {
        match self.axis {
            Axis::Horizontal => CursorIcon::ResizeHorizontal,
            Axis::Vertical => CursorIcon::ResizeVertical,
        }
    }

    /// 单独的交互层让菜单可以盖住分隔线，也让相邻的正文与滚动条识别这次按压的归属。
    pub(super) fn show_handle(self, ui: &egui::Ui, dragging: Option<DividerDrag>) {
        let grip = grip_rect(ui, self.line, self.parent, self.axis);
        let layer = self.layer();
        let handle = egui::Area::new(layer.id)
            .order(layer.order)
            .fixed_pos(grip.min)
            .default_size(grip.size())
            .constrain_to(grip)
            .sense(egui::Sense::drag())
            .show(ui.ctx(), |ui| ui.set_min_size(grip.size()))
            .response;
        let held = dragging.is_some_and(|drag| drag.id == self.id);
        let hovered = handle.hover_pos().is_some() && dragging.is_none();
        paint_divider(ui, self.line, self.cursor(), held || hovered);
    }
}

impl Workspace {
    /// 在绘制前按顺序处理指针事件。返回本帧布局，以及是否由分隔线接收了按压或松开。
    pub(super) fn resize_panes(&mut self, ctx: &egui::Context, bounds: Rect) -> (PaneRects, bool) {
        let rects = self.layout.rects(bounds);
        if rects.dividers.is_empty()
            || self.has_modal()
            || ctx.input(|i| !i.focused || i.key_pressed(egui::Key::Escape))
        {
            self.divider_drag = None;
            self.last_divider_click = None;
            return (rects, false);
        }
        if self.divider_drag.is_none() && !ctx.input(|i| i.pointer.any_pressed()) {
            return (rects, false);
        }
        let options = ctx.options(|o| o.input_options);
        let (events, time, down, pointer) = ctx.input(|i| {
            let events: Vec<_> = i
                .events
                .iter()
                .filter(|event| {
                    matches!(event, Event::PointerMoved(_) | Event::PointerButton { .. })
                })
                .cloned()
                .collect();
            (
                events,
                i.time,
                i.pointer.primary_down(),
                i.pointer.interact_pos(),
            )
        });
        let mut captured = false;
        let mut changed = false;
        for event in events {
            match event {
                Event::PointerButton {
                    button: PointerButton::Primary,
                    pos,
                    pressed: true,
                    ..
                } => {
                    let layer = ctx.layer_id_at(pos);
                    self.divider_drag = rects
                        .dividers
                        .iter()
                        .find(|d| Some(d.layer()) == layer)
                        .map(|d| DividerDrag {
                            id: d.id,
                            offset: pos - d.line.center(),
                            click_origin: Some(pos),
                            pressed_at: time,
                        });
                    captured = self.divider_drag.is_some();
                    if !captured {
                        self.last_divider_click = None;
                    }
                }
                Event::PointerMoved(pos) => {
                    // 移出点击容差后再拖回起点，松手仍按拖动处理。
                    if let Some(drag) = &mut self.divider_drag
                        && drag
                            .click_origin
                            .is_some_and(|origin| origin.distance(pos) > options.max_click_dist)
                    {
                        drag.click_origin = None;
                    }
                }
                Event::PointerButton {
                    button: PointerButton::Primary,
                    pos,
                    pressed: false,
                    ..
                } => {
                    let Some(drag) = self.divider_drag.take() else {
                        continue;
                    };
                    captured = true;
                    changed |= if drag.finishes_double_click(
                        &mut self.last_divider_click,
                        pos,
                        time,
                        options,
                    ) {
                        self.layout.equalize(drag.id)
                    } else {
                        drag.resize(&mut self.layout, &rects, pos)
                    };
                }
                Event::PointerButton { pressed: true, .. } => {
                    captured = false;
                    self.last_divider_click = None;
                }
                _ => {}
            }
        }
        if !down {
            self.divider_drag = None;
        } else if let (Some(drag), Some(position)) = (self.divider_drag, pointer) {
            changed |= drag.resize(&mut self.layout, &rects, position);
        }
        let rects = if changed {
            self.layout.rects(bounds)
        } else {
            rects
        };
        (rects, captured)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn divider_uses_a_quiet_theme_border_at_rest_and_during_interaction() {
        for visuals in [egui::Visuals::dark(), egui::Visuals::light()] {
            let ctx = egui::Context::default();
            ctx.set_visuals(visuals.clone());
            let line = Rect::from_min_size(egui::pos2(100.0, 20.0), egui::vec2(1.0, 100.0));
            let divider = Divider {
                id: PaneId::ROOT,
                axis: Axis::Horizontal,
                line,
                parent: Rect::from_min_size(Pos2::ZERO, egui::vec2(200.0, 150.0)),
            };
            let paint = |pointer, drag| {
                let output = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(divider.parent),
                        events: vec![Event::PointerMoved(pointer)],
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| divider.show_handle(ui, drag));
                    },
                );
                output
                    .shapes
                    .iter()
                    .find_map(|item| match &item.shape {
                        egui::Shape::Rect(rect) if rect.rect == line => Some(rect.fill),
                        _ => None,
                    })
                    .expect("应绘制窗格分隔线")
            };
            let idle = paint(Pos2::ZERO, None);
            let hover = paint(line.center(), None);
            let held = paint(
                Pos2::ZERO,
                Some(DividerDrag {
                    id: divider.id,
                    offset: Vec2::ZERO,
                    click_origin: None,
                    pressed_at: 0.0,
                }),
            );
            assert_eq!(idle, visuals.widgets.noninteractive.bg_stroke.color);
            assert_eq!(held, hover);
            let contrast =
                |color: egui::Color32| (color.intensity() - visuals.panel_fill.intensity()).abs();
            assert!(contrast(idle) < contrast(hover));
            assert!(contrast(hover) < contrast(visuals.widgets.hovered.bg_stroke.color));
        }
    }
}
