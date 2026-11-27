use eframe::egui::{self, PointerButton, Rect, Response, Sense, Ui};
use vast::Navigation;

const TRACK_WIDTH: f32 = 2.0;
const THUMB_WIDTH: f32 = 7.0;
const THUMB_RADIUS: u8 = 3;
const MIN_THUMB_LENGTH: f32 = 16.0;

#[derive(Clone, Copy)]
enum Axis {
    Horizontal,
    Vertical,
}

#[derive(Clone, Copy)]
enum ThumbState {
    Disabled,
    Idle,
    Hovered,
    Held,
}

impl ThumbState {
    /// 两轴共用中性灰，悬停和拖动时逐级提高与当前主题背景的对比。
    fn color(self, visuals: &egui::Visuals) -> egui::Color32 {
        let (light, dark) = match self {
            Self::Disabled => (220, 72),
            Self::Idle => (176, 148),
            Self::Hovered => (156, 164),
            Self::Held => (136, 180),
        };
        egui::Color32::from_gray(if visuals.dark_mode { dark } else { light })
    }
}

#[derive(Clone, Copy)]
struct Track {
    axis: Axis,
    start: f32,
    thumb_length: f32,
    travel: f32,
    max_offset: u64,
}

impl Track {
    /// 滑块行程扣除自身长度，指针命中区域仍覆盖整个矩形。
    fn new(rect: Rect, axis: Axis, thumb_length: f32, max_offset: u64) -> Self {
        let dimension = axis as usize;
        let length = rect.size()[dimension];
        let thumb_length = thumb_length.clamp(MIN_THUMB_LENGTH.min(length), length);
        Self {
            axis,
            start: rect.min[dimension],
            thumb_length,
            travel: length - thumb_length,
            max_offset,
        }
    }

    fn thumb_start(self, offset: u64) -> f32 {
        let fraction = offset.min(self.max_offset) as f64 / self.max_offset.max(1) as f64;
        self.start + self.travel * fraction as f32
    }

    /// 两端直接返回整型边界，使超大字节或列偏移也能准确抵达末端。
    fn offset_at(self, thumb_start: f32) -> u64 {
        if thumb_start <= self.start {
            return 0;
        }
        if thumb_start >= self.start + self.travel {
            return self.max_offset;
        }
        let fraction = f64::from(thumb_start - self.start) / f64::from(self.travel);
        ((self.max_offset as f64 * fraction).round() as u64).min(self.max_offset)
    }

    /// 两轴共用主题颜色和横截面，只有运动方向和滑块长度随调用方改变。
    fn paint_at(self, ui: &Ui, bounds: Rect, thumb_start: f32, state: ThumbState) {
        let dimension = self.axis as usize;
        let half_thumb = self.thumb_length * 0.5;
        // 轨道两端留距与实际滑块长度无关，窄溢出时也能看见剩余行程。
        let rail_inset = MIN_THUMB_LENGTH.min(bounds.size()[dimension]) * 0.5;
        let mut first = bounds.center();
        first[dimension] = bounds.min[dimension] + rail_inset;
        let mut last = first;
        last[dimension] = bounds.max[dimension] - rail_inset;
        let mut center = bounds.center();
        center[dimension] = thumb_start + half_thumb;
        let mut size = egui::Vec2::splat(THUMB_WIDTH);
        size[dimension] = self.thumb_length;
        let colors = &ui.visuals().widgets.inactive;
        let painter = ui.painter_at(bounds);
        painter.line_segment([first, last], (TRACK_WIDTH, colors.bg_fill));
        painter.rect_filled(
            Rect::from_center_size(center, size),
            THUMB_RADIUS,
            state.color(ui.visuals()),
        );
    }
}

#[derive(Clone, Copy)]
struct Drag {
    track: Track,
    grab: f32,
    pointer: f32,
    offset: u64,
}

struct RailPointer {
    position: Option<egui::Pos2>,
    held: bool,
    released: bool,
}

impl RailPointer {
    /// 已捕获的拖动在指针移出轨道后仍保持按住态，直到松开。
    fn thumb_state(&self, response: &Response, maximum: u64) -> ThumbState {
        if maximum == 0 || !response.enabled() {
            ThumbState::Disabled
        } else if self.held {
            ThumbState::Held
        } else if response.hovered() {
            ThumbState::Hovered
        } else {
            ThumbState::Idle
        }
    }

    /// 系统发出鼠标离窗事件时 egui 会清除候选控件。保留本次按压的归属，直到松手或取消。
    fn read(ui: &Ui, response: &Response) -> Self {
        let id = response.id;
        let captured = ui.data(|data| data.get_temp::<bool>(id)).unwrap_or(false);
        let (pressed, down, released, position, active) = ui.input(|input| {
            (
                input.pointer.primary_pressed(),
                input.pointer.primary_down(),
                input.pointer.primary_released(),
                input.pointer.interact_pos(),
                input.focused && !input.key_pressed(egui::Key::Escape),
            )
        });
        let start = pressed && response.is_pointer_button_down_on();
        let held = ui.is_enabled() && active && down && (start || captured);
        if held != captured {
            ui.data_mut(|data| {
                if held {
                    data.insert_temp(id, true);
                } else {
                    data.remove::<bool>(id);
                }
            });
        }
        // egui 仍可能保留滚动范围清零前的控件 ID。没有新按压的轨道不能接管旧拖动。
        let released = released
            && (captured || (pressed && response.clicked_by(PointerButton::Primary)))
            && ui.is_enabled()
            && active;
        Self {
            position: response
                .interact_pointer_pos()
                .or(position.filter(|_| captured)),
            held,
            released,
        }
    }
}

impl Drag {
    /// 拖滑块时保留抓取点，点轨道时将滑块中心移到鼠标下方。
    fn begin(track: Track, position: f32, thumb_start: f32, offset: u64) -> Self {
        let grab = if (thumb_start..=thumb_start + track.thumb_length).contains(&position) {
            position - thumb_start
        } else {
            track.thumb_length * 0.5
        };
        Self {
            track,
            grab,
            pointer: thumb_start + grab,
            offset,
        }
    }

    /// 只为实际跨过整列或整行的指针移动发送导航请求。
    fn move_to(&mut self, position: f32, maximum: u64) -> Option<u64> {
        if position == self.pointer {
            return None;
        }
        self.pointer = position;
        let target = self.track.offset_at(position - self.grab).min(maximum);
        let changed = self.offset != target;
        self.offset = target;
        changed.then_some(target)
    }
}

/// 绘制正文的横向轨道。返回本次指针输入请求的绝对列；无须移动时返回空。
pub(super) fn horizontal_bar(
    ui: &mut Ui,
    rect: Rect,
    offset: u64,
    max_offset: u64,
    visible_columns: usize,
) -> Option<u64> {
    let id = ui.id().with("横向滚动条");
    if max_offset == 0 || !rect.is_positive() {
        if rect.is_positive() {
            Track::new(rect, Axis::Horizontal, rect.width(), 0).paint_at(
                ui,
                rect,
                rect.left(),
                ThumbState::Disabled,
            );
        }
        ui.data_mut(|d| {
            d.remove::<Drag>(id);
            d.remove::<bool>(id);
        });
        return None;
    }
    let response = ui.interact(rect, id, Sense::click_and_drag());
    let visible = visible_columns.max(1) as f64;
    let fraction = visible / (visible + max_offset as f64);
    let track = Track::new(
        rect,
        Axis::Horizontal,
        rect.width() * fraction as f32,
        max_offset,
    );
    let mut paint_track = track;
    let mut paint_offset = offset;
    let mut change = None;
    let pointer = RailPointer::read(ui, &response);
    if track.travel > 0.0
        && (pointer.held || pointer.released)
        && let Some(pos) = pointer.position
    {
        // 行宽可能随后台读取而增长。一次拖动使用按下时的范围，避免滑块在指针下跳动。
        let mut drag = ui.data(|d| d.get_temp::<Drag>(id)).unwrap_or_else(|| {
            let origin = ui.input(|i| i.pointer.press_origin()).unwrap_or(pos);
            Drag::begin(track, origin.x, track.thumb_start(offset), offset)
        });
        change = drag.move_to(pos.x, max_offset);
        paint_track = drag.track;
        paint_offset = drag.offset;
        if pointer.held {
            ui.data_mut(|d| d.insert_temp(id, drag));
        }
    }
    if !pointer.held || track.travel <= 0.0 {
        ui.data_mut(|d| d.remove::<Drag>(id));
    }

    paint_track.paint_at(
        ui,
        rect,
        paint_track.thumb_start(paint_offset),
        pointer.thumb_state(&response, max_offset),
    );
    change
}

/// 已索引的快照按逻辑行显示进度；索引未就绪时仍可按字节立即定位。
#[derive(Clone, Copy)]
pub(super) enum VerticalPosition {
    Line {
        number: u64,
        total: u64,
        fraction: f32,
    },
    Byte {
        offset: u64,
        length: u64,
    },
}

impl VerticalPosition {
    fn coordinates(self) -> (u64, u64, f32) {
        match self {
            Self::Line {
                number,
                total,
                fraction,
            } => (number - 1, total - 1, fraction),
            Self::Byte { offset, length } => (offset, length, 0.0),
        }
    }

    fn navigation(self, offset: u64) -> Navigation {
        match self {
            Self::Line { .. } => Navigation::ScrollToLine(offset + 1),
            Self::Byte { .. } => Navigation::ScrollToByte(offset),
        }
    }
}

#[derive(Clone, Copy)]
struct VerticalDrag {
    position: VerticalPosition,
    drag: Drag,
}

/// 将指针转换为纵向导航，并返回是否按住了纵轨。拖动期间固定坐标单位与行程，
/// 避免索引恰好完成时将旧的字节比例误解为行号，或被晚到的视口结果拉回。
pub(super) fn vertical_bar(
    ui: &mut Ui,
    rect: Rect,
    position: VerticalPosition,
) -> (Option<Navigation>, bool) {
    if !rect.is_positive() {
        return (None, false);
    }
    let id = ui.id().with("文档位置");
    let response = ui.interact(rect, id, Sense::click_and_drag());
    let pointer = RailPointer::read(ui, &response);
    let (offset, maximum, fraction) = position.coordinates();
    let thumb = if maximum == 0 {
        rect.height()
    } else {
        MIN_THUMB_LENGTH
    };
    let track = Track::new(rect, Axis::Vertical, thumb, maximum);
    let mut thumb_start = track.thumb_start(offset);
    if offset < maximum {
        thumb_start += track.travel * (f64::from(fraction) / maximum as f64) as f32;
    }

    let mut drag = ui.data(|d| d.get_temp::<VerticalDrag>(id));
    let mut target = None;
    let mut paint_track = track;
    if pointer.held || pointer.released {
        if let Some(point) = pointer.position {
            let held = drag.get_or_insert_with(|| {
                let origin = ui.input(|i| i.pointer.press_origin()).unwrap_or(point);
                VerticalDrag {
                    position,
                    drag: Drag::begin(track, origin.y, thumb_start, offset),
                }
            });
            if let Some(value) = held.drag.move_to(point.y, held.drag.track.max_offset) {
                target = Some(held.position.navigation(value));
            }
        }
        if let Some(held) = drag {
            paint_track = held.drag.track;
            // 正文定位到整行，滑块本身保持连续像素移动，少行文件也不会在指针下跳格。
            thumb_start = (held.drag.pointer - held.drag.grab)
                .clamp(paint_track.start, paint_track.start + paint_track.travel);
        }
    }
    if pointer.held
        && let Some(held) = drag
    {
        ui.data_mut(|d| d.insert_temp(id, held));
    } else {
        ui.data_mut(|d| d.remove::<VerticalDrag>(id));
    }
    paint_track.paint_at(
        ui,
        rect,
        thumb_start,
        pointer.thumb_state(&response, paint_track.max_offset),
    );
    (target, pointer.held)
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Context, Event, Modifiers, Pos2, RawInput};

    const LEFT: f32 = 20.0;
    const RIGHT: f32 = 220.0;

    fn point(x: f32) -> Pos2 {
        egui::pos2(x, 75.0)
    }

    fn button(x: f32, pressed: bool) -> Event {
        Event::PointerButton {
            pos: point(x),
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        }
    }

    fn frame(ctx: &Context, events: Vec<Event>, offset: u64, max_offset: u64) -> Option<u64> {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(260.0, 120.0))),
            events,
            ..Default::default()
        };
        let mut target = None;
        let _output = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let rect = Rect::from_min_max(egui::pos2(LEFT, 68.0), egui::pos2(RIGHT, 82.0));
                target = horizontal_bar(ui, rect, offset, max_offset, 100);
            });
        });
        target
    }

    #[test]
    fn dragging_keeps_grab_point_and_original_range_until_release() {
        let ctx = Context::default();
        frame(&ctx, vec![], 0, 100);
        // 200 点轨道，100 点滑块，抓住距左边缘 10 点的位置。
        let start = LEFT + 10.0;
        assert_eq!(
            frame(
                &ctx,
                vec![Event::PointerMoved(point(start)), button(start, true)],
                0,
                100
            ),
            None
        );
        assert_eq!(
            frame(&ctx, vec![Event::PointerMoved(point(start + 30.0))], 0, 100),
            Some(30)
        );
        assert_eq!(
            frame(
                &ctx,
                vec![Event::PointerMoved(point(start + 50.0))],
                30,
                200
            ),
            Some(50)
        );
        assert_eq!(
            frame(&ctx, vec![button(start + 50.0, false)], 50, 200),
            None
        );
    }

    #[test]
    fn clicks_reach_both_ends_of_huge_ranges_and_ignore_short_documents() {
        let ctx = Context::default();
        let max = u64::MAX - 37;
        frame(&ctx, vec![], 0, max);
        let click = |x| {
            vec![
                Event::PointerMoved(point(x)),
                button(x, true),
                button(x, false),
            ]
        };
        assert_eq!(frame(&ctx, click(RIGHT - 1.0), 0, max), Some(max));
        assert_eq!(frame(&ctx, click(LEFT + 1.0), max, max), Some(0));
        assert_eq!(frame(&ctx, click(RIGHT - 1.0), 0, 0), None);
    }

    #[test]
    fn fitting_width_releases_drag_and_paints_a_full_length_thumb() {
        let ctx = Context::default();
        frame(&ctx, vec![], 0, 100);
        let start = LEFT + 8.0;
        frame(
            &ctx,
            vec![Event::PointerMoved(point(start)), button(start, true)],
            0,
            100,
        );
        let rect = Rect::from_min_max(egui::pos2(LEFT, 68.0), egui::pos2(RIGHT, 82.0));
        let output = ctx.run(RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let id = ui.id().with("横向滚动条");
                assert!(ui.data(|d| d.get_temp::<Drag>(id)).is_some());
                assert_eq!(horizontal_bar(ui, rect, 0, 0, 100), None);
                assert!(ui.data(|d| d.get_temp::<Drag>(id)).is_none());
            });
        });
        assert!(output.shapes.iter().any(|shape| shape.clip_rect == rect
            && matches!(&shape.shape, egui::Shape::Rect(thumb)
                if thumb.rect.width() == rect.width() && thumb.fill == ThumbState::Disabled.color(&ctx.style().visuals))));
        // 还未松开时即使新的长行恢复滚动范围，也不能继续使用已经取消的拖动。
        let moved = start + 40.0;
        assert_eq!(
            frame(&ctx, vec![Event::PointerMoved(point(moved))], 0, 100),
            None
        );
        assert_eq!(frame(&ctx, vec![button(moved, false)], 0, 100), None);
    }

    #[test]
    fn both_axes_paint_the_same_cross_section_colors_and_endpoints() {
        let ctx = Context::default();
        let horizontal = Rect::from_min_max(egui::pos2(20.0, 40.0), egui::pos2(220.0, 54.0));
        let vertical = Rect::from_min_max(egui::pos2(250.0, 20.0), egui::pos2(264.0, 220.0));
        let narrow_overflow = horizontal.translate(egui::vec2(0.0, 30.0));
        let output = ctx.run(RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                horizontal_bar(ui, horizontal, 5000, 10000, 10);
                ui.push_id("长滑块", |ui| {
                    horizontal_bar(ui, narrow_overflow, 5, 10, 90)
                });
                vertical_bar(
                    ui,
                    vertical,
                    VerticalPosition::Byte {
                        offset: 5000,
                        length: 10000,
                    },
                );
            });
        });
        let style = ctx.style();
        let colors = &style.visuals.widgets.inactive;
        for (bounds, ends, thumb_size) in [
            (
                horizontal,
                [egui::pos2(28.0, 47.0), egui::pos2(212.0, 47.0)],
                egui::vec2(16.0, 7.0),
            ),
            (
                narrow_overflow,
                [egui::pos2(28.0, 77.0), egui::pos2(212.0, 77.0)],
                egui::vec2(180.0, 7.0),
            ),
            (
                vertical,
                [egui::pos2(257.0, 28.0), egui::pos2(257.0, 212.0)],
                egui::vec2(7.0, 16.0),
            ),
        ] {
            let shapes = output
                .shapes
                .iter()
                .filter(|shape| shape.clip_rect == bounds);
            assert!(shapes.clone().any(
                |shape| matches!(&shape.shape, egui::Shape::LineSegment {points, stroke}
                if *points == ends && *stroke == egui::Stroke::new(2.0_f32, colors.bg_fill))
            ));
            assert!(
                shapes
                    .clone()
                    .any(|shape| matches!(&shape.shape, egui::Shape::Rect(shape)
                if shape.rect == Rect::from_center_size(bounds.center(), thumb_size)
                    && shape.corner_radius == egui::CornerRadius::same(3)
                    && shape.fill == ThumbState::Idle.color(&style.visuals)))
            );
        }
    }

    #[test]
    fn thumb_colors_follow_the_theme_and_emphasize_hover_and_drag() {
        let rect = Rect::from_min_max(egui::pos2(LEFT, 68.0), egui::pos2(RIGHT, 82.0));
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            let ctx = Context::default();
            ctx.set_theme(theme);
            let paint = |maximum, events| {
                let output = ctx.run(
                    RawInput {
                        events,
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            horizontal_bar(ui, rect, 0, maximum, 100);
                        });
                    },
                );
                output
                    .shapes
                    .iter()
                    .find_map(|shape| match &shape.shape {
                        egui::Shape::Rect(thumb) if shape.clip_rect == rect => Some(thumb.fill),
                        _ => None,
                    })
                    .expect("轨道应绘制滑块")
            };
            let idle = paint(100, vec![]);
            let x = LEFT + 8.0;
            let hovered = paint(100, vec![Event::PointerMoved(point(x))]);
            let held = paint(100, vec![button(x, true)]);
            assert_eq!(
                paint(100, vec![Event::PointerMoved(egui::pos2(x, 3.0))]),
                held
            );
            let disabled = paint(0, vec![]);
            let style = ctx.style();
            let contrast = |color: egui::Color32| {
                (color.intensity() - style.visuals.panel_fill.intensity()).abs()
            };
            for color in [disabled, idle, hovered, held] {
                assert_eq!(
                    color,
                    egui::Color32::from_gray(color.r()),
                    "滑块应使用中性灰"
                );
            }
            let expected_idle = if theme == egui::Theme::Light {
                176
            } else {
                148
            };
            assert_eq!(idle.r(), expected_idle);
            assert!(contrast(disabled) < contrast(idle));
            assert!(contrast(idle) < contrast(hovered));
            assert!(contrast(hovered) < contrast(held));
            assert!(contrast(idle) < contrast(style.visuals.widgets.inactive.fg_stroke.color));
        }
    }

    #[test]
    fn vertical_drag_keeps_byte_scale_until_release_when_index_finishes() {
        let ctx = Context::default();
        let point = |y| egui::pos2(80.0, y);
        let button = |y, pressed| Event::PointerButton {
            pos: point(y),
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let bytes = VerticalPosition::Byte {
            offset: 0,
            length: 1000,
        };
        let lines = VerticalPosition::Line {
            number: 1,
            total: 11,
            fraction: 0.0,
        };
        let frame = |position, events| {
            let mut change = (None, false);
            let _ = ctx.run(
                RawInput {
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let rail =
                            Rect::from_min_max(egui::pos2(70.0, 20.0), egui::pos2(85.0, 220.0));
                        change = vertical_bar(ui, rail, position);
                    });
                },
            );
            change
        };
        frame(bytes, vec![]);
        // 在滑块中心右下方按住。移动 92 点正好走过一半行程，抓取点须留在原位。
        assert_eq!(
            frame(
                bytes,
                vec![Event::PointerMoved(point(32.0)), button(32.0, true)]
            ),
            (None, true)
        );
        assert_eq!(
            frame(lines, vec![Event::PointerMoved(point(124.0))]),
            (Some(Navigation::ScrollToByte(500)), true)
        );
        assert_eq!(frame(lines, vec![button(124.0, false)]), (None, false));
        assert_eq!(
            frame(
                lines,
                vec![
                    Event::PointerMoved(point(120.0)),
                    button(120.0, true),
                    button(120.0, false)
                ]
            ),
            (Some(Navigation::ScrollToLine(6)), false)
        );
    }

    #[test]
    fn vertical_clicks_and_drags_across_the_full_hitbox_preserve_large_byte_offsets() {
        let ctx = Context::default();
        let length = u64::MAX - 37;
        // 滑块中心在 x=77；x=71 位于可交互轨道内、绘制滑块的外侧。
        let pos = |y| egui::pos2(71.0, y);
        let pointer = |y, pressed| Event::PointerButton {
            pos: pos(y),
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let frame = |offset, events| {
            let mut target = None;
            let _output = ctx.run(
                RawInput {
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let rect =
                            Rect::from_min_max(egui::pos2(70.0, 20.0), egui::pos2(84.0, 220.0));
                        target =
                            vertical_bar(ui, rect, VerticalPosition::Byte { offset, length }).0;
                    });
                },
            );
            target
        };
        frame(0, vec![]);
        assert_eq!(
            frame(
                length / 2,
                vec![
                    Event::PointerMoved(pos(21.0)),
                    pointer(21.0, true),
                    pointer(21.0, false)
                ]
            ),
            Some(Navigation::ScrollToByte(0))
        );
        frame(0, vec![Event::PointerMoved(pos(28.0)), pointer(28.0, true)]);
        let Some(Navigation::ScrollToByte(middle)) =
            frame(0, vec![Event::PointerMoved(pos(120.0))])
        else {
            panic!("拖动未提交字节位置");
        };
        assert!(middle.abs_diff(length / 2) <= 64);
        assert_eq!(
            frame(0, vec![Event::PointerMoved(pos(219.0))]),
            Some(Navigation::ScrollToByte(length))
        );
    }
}
