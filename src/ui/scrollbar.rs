use super::RAIL_WIDTH;
use eframe::egui::scroll_area::ScrollAreaOutput;
use eframe::egui::{self, PointerButton, Rect, Response, Sense, Ui};
use vast::{Navigation, Session};

const THUMB_WIDTH: f32 = 7.0;
const MIN_THUMB_LENGTH: f32 = 16.0;

#[derive(Clone, Copy)]
enum Axis {
    Horizontal,
    Vertical,
}

/// 两轴各自延伸到窗格边界，右下角由纵向滑块优先接收按压。
pub(super) fn tracks(bounds: Rect) -> [Rect; 2] {
    [
        bounds.with_min_y((bounds.bottom() - RAIL_WIDTH).max(bounds.top())),
        bounds.with_min_x((bounds.right() - RAIL_WIDTH).max(bounds.left())),
    ]
}

/// 离窗后交互位置可能仍指向旧坐标，只有当前指针所在的窗格显示悬浮滑块。
pub(super) fn pane_hovered(ui: &Ui, bounds: Rect) -> bool {
    ui.is_enabled()
        && ui.input(|input| input.pointer.has_pointer())
        && ui.rect_contains_pointer(bounds)
}

#[derive(Clone, Copy)]
enum ThumbState {
    Idle,
    Hovered,
    Held,
}

impl ThumbState {
    /// 两轴共用中性灰，悬停和拖动时逐级提高与当前主题背景的对比。
    fn color(self, visuals: &egui::Visuals) -> egui::Color32 {
        let (light, dark) = match self {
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
}

impl Track {
    fn horizontal(rect: Rect, visible_fraction: f32) -> Self {
        Self::new(rect, Axis::Horizontal, rect.width() * visible_fraction)
    }

    fn vertical(rect: Rect) -> Self {
        Self::new(rect, Axis::Vertical, MIN_THUMB_LENGTH)
    }

    /// 滑块行程扣除自身长度，使两个端点恰好贴住可用边界。
    fn new(rect: Rect, axis: Axis, thumb_length: f32) -> Self {
        let dimension = axis as usize;
        let length = rect.size()[dimension];
        let thumb_length = thumb_length.clamp(MIN_THUMB_LENGTH.min(length), length);
        Self {
            axis,
            start: rect.min[dimension],
            thumb_length,
            travel: length - thumb_length,
        }
    }

    fn thumb_start(self, offset: u64, maximum: u64) -> f32 {
        let fraction = offset.min(maximum) as f64 / maximum.max(1) as f64;
        self.start_at_fraction(fraction)
    }

    fn start_at_fraction(self, fraction: f64) -> f32 {
        self.start + self.travel * fraction as f32
    }

    /// 两种视口分别使用文档字节和布局坐标。共同按滑块可移动的距离换算比例。
    fn fraction_at(self, thumb_start: f32) -> f64 {
        if self.travel <= 0.0 || thumb_start <= self.start {
            return 0.0;
        }
        if thumb_start >= self.start + self.travel {
            return 1.0;
        }
        f64::from(thumb_start - self.start) / f64::from(self.travel)
    }

    /// 以右缘或底缘为基准，绘制和拖动命中共用同一贴边矩形。
    fn thumb_rect(self, bounds: Rect, thumb_start: f32) -> Rect {
        let dimension = self.axis as usize;
        let mut min = bounds.max - egui::Vec2::splat(THUMB_WIDTH);
        let mut max = bounds.max;
        min[dimension] = thumb_start;
        max[dimension] = thumb_start + self.thumb_length;
        Rect::from_min_max(min, max).intersect(bounds)
    }
}

pub(super) struct Thumb {
    // 同一帧内可能先按下再移出并松开，按下时的命中区域独立于帧末是否绘制。
    pub(super) hit_rect: Rect,
    rect: Rect,
    bounds: Rect,
    visible_state: Option<ThumbState>,
}

impl Thumb {
    /// 正文和选区绘制完毕后叠加滑块，避免字形遮住拖动反馈。
    pub(super) fn paint(self, ui: &Ui) {
        if let Some(state) = self.visible_state {
            ui.painter_at(self.bounds)
                .rect_filled(self.rect, 0, state.color(ui.visuals()));
        }
    }
}

#[derive(Clone, Copy)]
struct Drag {
    track: Track,
    maximum: u64,
    grab: f32,
    pointer: f32,
    offset: u64,
}

struct ThumbPointer {
    origin: Option<egui::Pos2>,
    position: Option<egui::Pos2>,
    held: bool,
    released: bool,
    hovered: bool,
}

impl ThumbPointer {
    /// 悬停编辑区时显示可滚动的滑块，拖动中的滑块在区外也保持按住态。
    fn visible_state(&self, editor_hovered: bool) -> Option<ThumbState> {
        if self.held {
            Some(ThumbState::Held)
        } else if !editor_hovered {
            None
        } else if self.hovered {
            Some(ThumbState::Hovered)
        } else {
            Some(ThumbState::Idle)
        }
    }

    /// 同帧的按下、移动和松开可能落在不同控件上。用按下位置判定归属，
    /// 用松开位置交付最终目标；已经开始的拖动离窗后仍可继续。
    fn read(ui: &Ui, response: &Response, captured: bool, covering_thumb: Option<&Thumb>) -> Self {
        let (origin, release, down, position, hover_pos, active) = ui.input(|input| {
            let mut origin = None;
            let mut release = None;
            for event in &input.events {
                if let egui::Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    ..
                } = event
                {
                    if *pressed {
                        origin = Some(*pos);
                        release = None;
                    } else {
                        release = Some(*pos);
                    }
                }
            }
            (
                origin,
                release,
                input.pointer.primary_down(),
                input.pointer.interact_pos(),
                input.pointer.hover_pos(),
                input.focused && !input.key_pressed(egui::Key::Escape),
            )
        });
        let hits_thumb = |pos| {
            response.interact_rect.contains(pos)
                && !covering_thumb.is_some_and(|thumb| thumb.hit_rect.contains(pos))
                && ui.ctx().layer_id_at(pos) == Some(ui.layer_id())
        };
        let owns_press = origin.map_or(captured, hits_thumb);
        let active = ui.is_enabled() && active && owns_press;
        Self {
            origin,
            position: release.or(position).or(origin),
            held: active && down,
            released: active && release.is_some(),
            hovered: !down && hover_pos.is_some_and(hits_thumb),
        }
    }
}

impl Drag {
    /// 以按下点相对滑块起点的距离定位，避免开始拖动时跳位。
    fn begin(track: Track, position: f32, thumb_start: f32, offset: u64, maximum: u64) -> Self {
        Self {
            track,
            maximum,
            grab: position - thumb_start,
            pointer: position,
            offset,
        }
    }

    /// 只为实际跨过整列或整行的指针移动发送导航请求。
    fn move_to(&mut self, position: f32, maximum: u64) -> Option<u64> {
        if position == self.pointer {
            return None;
        }
        self.pointer = position;
        let fraction = self.track.fraction_at(position - self.grab);
        // 整数文档位置可能超出浮点数的精确范围，最右端或最底端直接取整数上界。
        let target = if fraction == 1.0 {
            self.maximum
        } else {
            (self.maximum as f64 * fraction).round() as u64
        }
        .min(maximum);
        let changed = self.offset != target;
        self.offset = target;
        changed.then_some(target)
    }
}

/// 小文档按实测像素定位，多页文档的纵条显示全篇比例，返回用户拖到的全篇位置。
pub(super) fn preview_bars(
    ui: &mut Ui,
    area: &mut ScrollAreaOutput<()>,
    document_fraction: Option<f64>,
) -> Option<f64> {
    let [horizontal, vertical] = tracks(area.inner_rect);
    let hovered = pane_hovered(ui, area.inner_rect);
    let offset = area.state.offset;
    let (vertical, requested) = preview_thumb(
        ui,
        area,
        Axis::Vertical,
        vertical,
        hovered,
        None,
        document_fraction,
    );
    let (horizontal, _) = preview_thumb(
        ui,
        area,
        Axis::Horizontal,
        horizontal,
        hovered,
        vertical.as_ref(),
        None,
    );
    for thumb in [horizontal, vertical].into_iter().flatten() {
        thumb.paint(ui);
    }
    if area.state.offset != offset {
        area.state.store(ui.ctx(), area.id);
        ui.ctx().request_repaint();
    }
    requested
}

#[derive(Clone, Copy, Default)]
struct PreviewDrag {
    grab: Option<f32>,
    released_end: Option<f32>,
}

/// 文档分段排版会修正内容尺寸，拖动与松手均按实测行程定位。
fn preview_thumb(
    ui: &mut Ui,
    area: &mut ScrollAreaOutput<()>,
    axis: Axis,
    bounds: Rect,
    hovered: bool,
    covering: Option<&Thumb>,
    document_fraction: Option<f64>,
) -> (Option<Thumb>, Option<f64>) {
    let dim = axis as usize;
    let id = area.id.with(("阅读滑块", dim));
    let visible = area.inner_rect.size()[dim];
    let total = area.content_size[dim];
    let maximum = total - visible;
    if (maximum <= 0.0 && document_fraction.is_none()) || !bounds.is_positive() {
        ui.data_mut(|d| d.remove::<PreviewDrag>(id));
        return (None, None);
    }
    let track = match axis {
        Axis::Vertical => Track::vertical(bounds),
        Axis::Horizontal => Track::horizontal(bounds, visible / total),
    };
    let fraction = document_fraction.unwrap_or_else(|| f64::from(area.state.offset[dim] / maximum));
    let mut start = track.start_at_fraction(fraction);
    let hit_rect = track.thumb_rect(bounds, start);
    let response = ui.interact(hit_rect, id, Sense::click_and_drag());
    let previous = ui
        .data(|d| d.get_temp::<PreviewDrag>(id))
        .unwrap_or_default();
    let pointer = ThumbPointer::read(ui, &response, previous.grab.is_some(), covering);
    let grab = pointer.origin.map(|pos| pos[dim] - start).or(previous.grab);
    let mut next = PreviewDrag::default();
    let mut requested = None;
    if track.travel > 0.0
        && (pointer.held || pointer.released)
        && let (Some(grab), Some(pos)) = (grab, pointer.position)
    {
        let fraction = track.fraction_at(pos[dim] - grab);
        if document_fraction.is_some() {
            requested = Some(fraction);
        } else {
            area.state.offset[dim] = maximum * fraction as f32;
        }
        start = track.start_at_fraction(fraction);
        next.grab = pointer.held.then_some(grab);
        next.released_end =
            (document_fraction.is_none() && pointer.released && fraction == 1.0).then_some(maximum);
    } else if let Some(old_end) = previous.released_end
        && old_end != maximum
        && area.state.offset[dim] == old_end.min(maximum)
    {
        // 快速松手时末页可能尚未排版。只在滚动位置仍在旧端点时跟进，滚轮或锚点跳转可立即接管。
        area.state.offset[dim] = maximum;
        start = track.start_at_fraction(1.0);
        next.released_end = Some(maximum);
        ui.ctx().request_repaint();
    }
    if next.grab.is_some() || next.released_end.is_some() {
        ui.data_mut(|d| d.insert_temp(id, next));
    } else {
        ui.data_mut(|d| d.remove::<PreviewDrag>(id));
    }
    (
        Some(Thumb {
            hit_rect,
            rect: track.thumb_rect(bounds, start),
            bounds,
            visible_state: pointer.visible_state(hovered),
        }),
        requested,
    )
}

/// 处理正文底部的滑块拖动，返回请求的新列及应叠加在正文上的滑块。
pub(super) fn horizontal_bar(
    ui: &mut Ui,
    rect: Rect,
    offset: u64,
    max_offset: u64,
    visible_columns: usize,
    editor_hovered: bool,
    vertical_thumb: Option<&Thumb>,
) -> (Option<u64>, Option<Thumb>) {
    let id = ui.id().with("横向滚动条");
    if max_offset == 0 || !rect.is_positive() {
        ui.data_mut(|d| d.remove::<Drag>(id));
        return (None, None);
    }
    let visible = visible_columns.max(1) as f64;
    let fraction = visible / (visible + max_offset as f64);
    let track = Track::horizontal(rect, fraction as f32);
    let mut change = None;
    let thumb_rect = track.thumb_rect(rect, track.thumb_start(offset, max_offset));
    let response = ui.interact(thumb_rect, id, Sense::click_and_drag());
    let mut drag = ui.data(|d| d.get_temp::<Drag>(id));
    let pointer = ThumbPointer::read(ui, &response, drag.is_some(), vertical_thumb);
    if track.travel > 0.0 && (pointer.held || pointer.released) {
        // 行宽可能随后台读取而增长。一次拖动使用按下时的范围，避免滑块在指针下跳动。
        if let Some(origin) = pointer.origin {
            drag = Some(Drag::begin(
                track,
                origin.x,
                track.thumb_start(offset, max_offset),
                offset,
                max_offset,
            ));
        }
        if let Some(drag) = &mut drag
            && let Some(pos) = pointer.position
        {
            change = drag.move_to(pos.x, max_offset);
        }
    } else {
        drag = None;
    }
    if pointer.held
        && let Some(drag) = drag
    {
        ui.data_mut(|d| d.insert_temp(id, drag));
    } else {
        ui.data_mut(|d| d.remove::<Drag>(id));
    }

    let (track, offset, max_offset) = drag.map_or((track, offset, max_offset), |drag| {
        (drag.track, drag.offset, drag.maximum)
    });
    let thumb = Thumb {
        hit_rect: thumb_rect,
        rect: track.thumb_rect(rect, track.thumb_start(offset, max_offset)),
        bounds: rect,
        visible_state: pointer.visible_state(editor_hovered),
    };
    (change, Some(thumb))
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
    /// 根据正文能完整容纳的行数判断纵向行程。索引未完成时用已读到的行判断溢出，
    /// 并按字节定位；已滚离顶部的视口保留返回上方的滑块。
    pub(super) fn for_viewport(session: &Session, full_rows: u64, fraction: f32) -> Option<Self> {
        let view = session.view()?;
        if view.word_wrap {
            // 一个逻辑行也可能占满多屏，使用当前视觉行的字节锚点拖动。
            return (view.anchor > 0 || view.rows.len() as u64 > full_rows).then_some(Self::Byte {
                offset: view.anchor,
                length: session.length()?,
            });
        }
        let total = session.line_count();
        let first = view.first_line_number;
        let at_top = first.map_or(view.anchor == 0, |line| line == 1) && fraction == 0.0;
        if at_top && total.unwrap_or(view.rows.len() as u64) <= full_rows {
            return None;
        }
        match total.zip(first) {
            Some((total, number)) => Some(Self::Line {
                number,
                total,
                fraction,
            }),
            None => Some(Self::Byte {
                offset: view.anchor,
                length: session.length()?,
            }),
        }
    }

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

/// 返回纵向导航请求、按住状态及待绘制的滑块。拖动期间固定坐标单位与行程，
/// 避免索引恰好完成时将旧的字节比例误解为行号，或被晚到的视口结果拉回。
pub(super) fn vertical_bar(
    ui: &mut Ui,
    rect: Rect,
    position: Option<VerticalPosition>,
    editor_hovered: bool,
) -> (Option<Navigation>, bool, Option<Thumb>) {
    let id = ui.id().with("文档位置");
    let Some(position) = position.filter(|pos| rect.is_positive() && pos.coordinates().1 > 0)
    else {
        ui.data_mut(|d| d.remove::<VerticalDrag>(id));
        return (None, false, None);
    };
    let (offset, maximum, fraction) = position.coordinates();
    let track = Track::vertical(rect);
    let mut thumb_start = track.thumb_start(offset, maximum);
    if offset < maximum {
        thumb_start += track.travel * (f64::from(fraction) / maximum as f64) as f32;
    }
    let thumb_rect = track.thumb_rect(rect, thumb_start);
    let response = ui.interact(thumb_rect, id, Sense::click_and_drag());
    let drag = ui.data(|d| d.get_temp::<VerticalDrag>(id));
    let pointer = ThumbPointer::read(ui, &response, drag.is_some(), None);
    let mut drag = drag.filter(|_| pointer.origin.is_none());
    let mut target = None;
    let mut paint_track = track;
    if pointer.held || pointer.released {
        if let Some(point) = pointer.position {
            let held = drag.get_or_insert_with(|| VerticalDrag {
                position,
                drag: Drag::begin(
                    track,
                    pointer.origin.unwrap_or(point).y,
                    thumb_start,
                    offset,
                    maximum,
                ),
            });
            if let Some(value) = held.drag.move_to(point.y, held.drag.maximum) {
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
    let thumb = Thumb {
        hit_rect: thumb_rect,
        rect: paint_track.thumb_rect(rect, thumb_start),
        bounds: rect,
        visible_state: pointer.visible_state(editor_hovered),
    };
    (target, pointer.held, Some(thumb))
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Context, Event, Modifiers, Pos2, RawInput};

    fn show_horizontal(
        ui: &mut Ui,
        bounds: Rect,
        offset: u64,
        maximum: u64,
        columns: usize,
        visible: bool,
    ) -> Option<u64> {
        let (target, thumb) = horizontal_bar(ui, bounds, offset, maximum, columns, visible, None);
        if let Some(thumb) = thumb {
            thumb.paint(ui);
        }
        target
    }

    fn show_vertical(
        ui: &mut Ui,
        bounds: Rect,
        position: Option<VerticalPosition>,
        visible: bool,
    ) -> (Option<Navigation>, bool) {
        let (target, held, thumb) = vertical_bar(ui, bounds, position, visible);
        if let Some(thumb) = thumb {
            thumb.paint(ui);
        }
        (target, held)
    }

    const LEFT: f32 = 20.0;
    const RIGHT: f32 = 220.0;

    fn point(x: f32) -> Pos2 {
        egui::pos2(x, 81.0)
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
                target = show_horizontal(ui, rect, offset, max_offset, 100, true);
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
    fn coalesced_pointer_events_drag_from_the_press_to_the_release() {
        let ctx = Context::default();
        let start = LEFT + 8.0;
        let end = start + 80.0;
        frame(&ctx, vec![], 0, 100);
        // 同帧压下和移动时，末位置已经离开滑块，上下拖动距离不应影响横向定位。
        let moved = egui::pos2(end, 35.0);
        assert_eq!(
            frame(
                &ctx,
                vec![button(start, true), Event::PointerMoved(moved)],
                0,
                100
            ),
            Some(80)
        );
        frame(&ctx, vec![button(end, false)], 80, 100);
        frame(&ctx, vec![], 0, 100);
        // 抬起后的移动只改变悬停位置，抓取点和终点应来自按键事件。
        assert_eq!(
            frame(
                &ctx,
                vec![
                    button(start, true),
                    Event::PointerMoved(moved),
                    button(end, false),
                    Event::PointerMoved(point(LEFT))
                ],
                0,
                100,
            ),
            Some(80)
        );
        assert_eq!(
            frame(
                &ctx,
                vec![
                    button(RIGHT, true),
                    Event::PointerMoved(point(start)),
                    button(start, false)
                ],
                0,
                100
            ),
            None
        );
    }

    #[test]
    fn dragging_outside_keeps_the_thumb_at_the_requested_offset_until_release() {
        let ctx = Context::default();
        let bounds = Rect::from_min_max(egui::pos2(LEFT, 68.0), egui::pos2(RIGHT, 82.0));
        let frame = |events, over_editor| {
            let mut target = None;
            let output = ctx.run(
                RawInput {
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        // 后台仍在交付新视口，每帧传入相同的旧偏移。
                        target = show_horizontal(ui, bounds, 0, 100, 100, over_editor);
                    });
                },
            );
            let left = output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Rect(thumb) if shape.clip_rect == bounds => Some(thumb.rect.left()),
                _ => None,
            });
            (target, left)
        };
        let start = LEFT + 8.0;
        let outside = RIGHT + 10.0;
        assert_eq!(
            frame(vec![Event::PointerMoved(point(start))], true),
            (None, Some(LEFT))
        );
        assert_eq!(
            frame(
                vec![button(start, true), Event::PointerMoved(point(outside))],
                false
            ),
            (Some(100), Some(LEFT + 100.0))
        );
        for events in [vec![Event::PointerGone], vec![]] {
            assert_eq!(frame(events, false), (None, Some(LEFT + 100.0)));
        }
        assert_eq!(frame(vec![button(outside, false)], false), (None, None));
    }

    #[test]
    fn dragging_reaches_both_ends_of_huge_ranges_and_clicking_beside_the_thumb_does_nothing() {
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
        assert_eq!(frame(&ctx, click(RIGHT - 1.0), 0, max), None);
        let start = LEFT + 8.0;
        let end = RIGHT - 8.0;
        frame(
            &ctx,
            vec![Event::PointerMoved(point(start)), button(start, true)],
            0,
            max,
        );
        assert_eq!(
            frame(&ctx, vec![Event::PointerMoved(point(end))], 0, max),
            Some(max)
        );
        assert_eq!(
            frame(&ctx, vec![Event::PointerMoved(point(start))], max, max),
            Some(0)
        );
        assert_eq!(frame(&ctx, vec![button(start, false)], 0, max), None);
        assert_eq!(frame(&ctx, click(RIGHT - 1.0), 0, 0), None);
    }

    #[test]
    fn fitting_width_releases_drag_and_hides_the_thumb() {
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
                assert_eq!(show_horizontal(ui, rect, 0, 0, 100, true), None);
                assert!(ui.data(|d| d.get_temp::<Drag>(id)).is_none());
            });
        });
        assert!(output.shapes.iter().all(|shape| shape.clip_rect != rect));
        let hidden = ctx.run(RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                assert_eq!(show_horizontal(ui, rect, 0, 0, 100, false), None);
            });
        });
        assert!(hidden.shapes.iter().all(|shape| shape.clip_rect != rect));
        // 还未松开时即使新的长行恢复滚动范围，也不能继续使用已经取消的拖动。
        let moved = start + 40.0;
        assert_eq!(
            frame(&ctx, vec![Event::PointerMoved(point(moved))], 0, 100),
            None
        );
        assert_eq!(frame(&ctx, vec![button(moved, false)], 0, 100), None);
    }

    #[test]
    fn both_axes_paint_only_the_thumb_when_visible() {
        let ctx = Context::default();
        let horizontal = Rect::from_min_max(egui::pos2(20.0, 40.0), egui::pos2(220.0, 54.0));
        let vertical = Rect::from_min_max(egui::pos2(250.0, 20.0), egui::pos2(264.0, 220.0));
        let narrow_overflow = horizontal.translate(egui::vec2(0.0, 30.0));
        for show_thumb in [true, false] {
            let output = ctx.run(RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    show_horizontal(ui, horizontal, 5000, 10000, 10, show_thumb);
                    ui.push_id("长滑块", |ui| {
                        show_horizontal(ui, narrow_overflow, 5, 10, 90, show_thumb)
                    });
                    show_vertical(
                        ui,
                        vertical,
                        Some(VerticalPosition::Byte {
                            offset: 5000,
                            length: 10000,
                        }),
                        show_thumb,
                    );
                });
            });
            for (bounds, start, end) in [
                (horizontal, egui::pos2(112.0, 47.0), egui::pos2(128.0, 54.0)),
                (
                    narrow_overflow,
                    egui::pos2(30.0, 77.0),
                    egui::pos2(210.0, 84.0),
                ),
                (vertical, egui::pos2(257.0, 112.0), egui::pos2(264.0, 128.0)),
            ] {
                let mut shapes = output
                    .shapes
                    .iter()
                    .filter(|shape| shape.clip_rect == bounds);
                if show_thumb {
                    let egui::Shape::Rect(thumb) = &shapes.next().expect("应绘制滑块").shape
                    else {
                        panic!("滑块应为矩形");
                    };
                    assert_eq!(thumb.rect, Rect::from_min_max(start, end));
                    assert_eq!(thumb.corner_radius, egui::CornerRadius::ZERO);
                    assert_eq!(thumb.fill, ThumbState::Idle.color(&ctx.style().visuals));
                }
                assert!(shapes.next().is_none(), "滚动区域中应省略轨道");
            }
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
                            show_horizontal(ui, rect, 0, maximum, 100, true);
                        });
                    },
                );
                output.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Rect(thumb) if shape.clip_rect == rect => Some(thumb.fill),
                    _ => None,
                })
            };
            let idle = paint(100, vec![]).expect("存在滚动范围时应绘制滑块");
            let x = LEFT + 8.0;
            let hovered = paint(100, vec![Event::PointerMoved(point(x))]).unwrap();
            let held = paint(100, vec![button(x, true)]).unwrap();
            assert_eq!(
                paint(100, vec![Event::PointerMoved(egui::pos2(x, 3.0))]),
                Some(held)
            );
            assert_eq!(paint(0, vec![]), None);
            let style = ctx.style();
            let contrast = |color: egui::Color32| {
                (color.intensity() - style.visuals.panel_fill.intensity()).abs()
            };
            for color in [idle, hovered, held] {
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
                        change = show_vertical(ui, rail, Some(position), true);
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
                vec![Event::PointerMoved(point(32.0)), button(32.0, true)]
            ),
            (None, true)
        );
        assert_eq!(
            frame(lines, vec![Event::PointerMoved(point(124.0))]),
            (Some(Navigation::ScrollToLine(6)), true)
        );
    }

    #[test]
    fn losing_the_vertical_range_hides_the_thumb_and_cancels_capture() {
        let scrollable = Some(VerticalPosition::Byte {
            offset: 0,
            length: 1000,
        });
        let single_line = Some(VerticalPosition::Line {
            number: 1,
            total: 1,
            fraction: 0.0,
        });
        let rail = Rect::from_min_max(egui::pos2(70.0, 20.0), egui::pos2(84.0, 220.0));
        let start = egui::pos2(83.0, 28.0);
        for fitting in [None, single_line] {
            let ctx = Context::default();
            let press = Event::PointerButton {
                pos: start,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            };
            for (position, events, is_held, is_visible) in [
                (scrollable, vec![], false, true),
                (
                    scrollable,
                    vec![Event::PointerMoved(start), press],
                    true,
                    true,
                ),
                (fitting, vec![], false, false),
                // 恢复范围后鼠标仍未松开，移动不能重新捕获之前的拖动。
                (
                    scrollable,
                    vec![Event::PointerMoved(rail.center())],
                    false,
                    true,
                ),
            ] {
                let output = ctx.run(
                    RawInput {
                        events,
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            assert_eq!(show_vertical(ui, rail, position, true), (None, is_held));
                        });
                    },
                );
                assert_eq!(
                    output.shapes.iter().any(|shape| shape.clip_rect == rail),
                    is_visible
                );
            }
        }
    }

    #[test]
    fn vertical_drag_only_starts_on_the_thumb_and_preserves_large_byte_offsets() {
        let ctx = Context::default();
        let length = u64::MAX - 37;
        let pos = |y| egui::pos2(83.0, y);
        let pointer = |pos, pressed| Event::PointerButton {
            pos,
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
                        target = show_vertical(
                            ui,
                            rect,
                            Some(VerticalPosition::Byte { offset, length }),
                            true,
                        )
                        .0;
                    });
                },
            );
            target
        };
        frame(0, vec![]);
        // 横向紧邻滑块和纵向延长线上的按压都应穿透，即使靠近 egui 的命中半径。
        for outside in [egui::pos2(76.5, 28.0), pos(37.0)] {
            frame(
                0,
                vec![Event::PointerMoved(outside), pointer(outside, true)],
            );
            assert_eq!(frame(0, vec![Event::PointerMoved(pos(120.0))]), None);
            assert_eq!(frame(0, vec![pointer(pos(120.0), false)]), None);
        }
        frame(
            0,
            vec![Event::PointerMoved(pos(28.0)), pointer(pos(28.0), true)],
        );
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
        assert_eq!(
            frame(length, vec![Event::PointerMoved(pos(20.0))]),
            Some(Navigation::ScrollToByte(0))
        );
    }
}
