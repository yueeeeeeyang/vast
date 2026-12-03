use std::time::{Duration, Instant};

use eframe::egui::{Rect, Ui};
use egui_term::{TERMINAL_PROGRESS_TIMEOUT, TerminalProgress};

const BAR_HEIGHT: f32 = 3.0;
const MOVING_FRACTION: f32 = 0.25;
const SWEEP_PERIOD: Duration = Duration::from_millis(1600);
const ANIMATION_INTERVAL: Duration = Duration::from_millis(33);

/// 进度覆盖在窗格上沿，保留终端行列数和指针命中区域。静态进度只需在最后一次上报到期时刷新。
pub(super) fn paint(ui: &Ui, bounds: Rect, progress: TerminalProgress, reported_at: Instant) {
    let track = bounds.with_max_y((bounds.top() + BAR_HEIGHT).min(bounds.bottom()));
    let remaining = TERMINAL_PROGRESS_TIMEOUT.saturating_sub(reported_at.elapsed());
    if remaining.is_zero() || !ui.is_visible() || !track.intersect(ui.clip_rect()).is_positive() {
        return;
    }

    let visuals = ui.visuals();
    let color = match progress {
        TerminalProgress::Error(_) => visuals.error_fg_color,
        TerminalProgress::Paused(_) => visuals.warn_fg_color,
        _ => visuals.hyperlink_color,
    };
    let (fill, repaint_after) = match progress {
        TerminalProgress::Normal(percent)
        | TerminalProgress::Error(percent)
        | TerminalProgress::Paused(percent) => {
            let right = track.left() + track.width() * (f32::from(percent) / 100.0);
            (track.with_max_x(right), remaining)
        }
        TerminalProgress::Indeterminate => {
            // 程序可能持续重复上报。动画沿用帧时钟，续期不会将色块拉回起点。
            let phase =
                ui.input(|input| input.time) * std::f64::consts::TAU / SWEEP_PERIOD.as_secs_f64();
            let travel = ((1.0 - phase.cos()) * 0.5) as f32;
            let width = track.width() * MOVING_FRACTION;
            let left = track.left() + (track.width() - width) * travel;
            (
                track.with_min_x(left).with_max_x(left + width),
                remaining.min(ANIMATION_INTERVAL),
            )
        }
    };
    let painter = ui.painter_at(track);
    painter.rect_filled(track, 0, color.gamma_multiply(0.35));
    if fill.is_positive() {
        painter.rect_filled(fill, 0, color);
    }
    ui.ctx().request_repaint_after(repaint_after);
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{self, Color32, Context, Shape};

    fn pane() -> Rect {
        Rect::from_min_size(egui::pos2(24.0, 36.0), egui::vec2(200.0, 90.0))
    }

    /// 跳过新视口的初始重绘，使测试可从下一帧的唤醒时间区分静态进度和动画。
    fn context() -> Context {
        let ctx = Context::default();
        for _ in 0..2 {
            let _ = ctx.run(Default::default(), |_| {});
        }
        ctx
    }

    fn frame(
        ctx: &Context,
        progress: TerminalProgress,
        time: f64,
        reported_at: Instant,
        clip: Rect,
    ) -> (Vec<(Rect, Color32)>, Duration) {
        let bounds = pane();
        let track = bounds.with_max_y(bounds.top() + BAR_HEIGHT);
        let output = ctx.run(
            egui::RawInput {
                time: Some(time),
                ..Default::default()
            },
            |ctx| {
                let mut ui = Ui::new(
                    ctx.clone(),
                    "终端".into(),
                    egui::UiBuilder::new().max_rect(bounds),
                );
                ui.shrink_clip_rect(clip);
                let grid = ui.available_rect_before_wrap();
                paint(&ui, bounds, progress, reported_at);
                assert_eq!(ui.available_rect_before_wrap(), grid);
            },
        );
        let rects = output
            .shapes
            .into_iter()
            .filter_map(|clipped| match clipped.shape {
                Shape::Rect(rect) => {
                    assert_eq!(clipped.clip_rect, clip.intersect(track));
                    Some((rect.rect, rect.fill))
                }
                _ => None,
            })
            .collect();
        (
            rects,
            output.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
        )
    }

    #[test]
    fn determinate_reports_paint_the_percentage_and_wait_for_expiry() {
        let ctx = context();
        let bounds = pane();
        let track = bounds.with_max_y(bounds.top() + BAR_HEIGHT);
        let visuals = &ctx.style().visuals;
        for (progress, percent, color) in [
            (TerminalProgress::Normal(0), 0u8, visuals.hyperlink_color),
            (TerminalProgress::Normal(42), 42, visuals.hyperlink_color),
            (TerminalProgress::Normal(100), 100, visuals.hyperlink_color),
            (TerminalProgress::Paused(27), 27, visuals.warn_fg_color),
            (TerminalProgress::Error(71), 71, visuals.error_fg_color),
        ] {
            let (shapes, wait) = frame(&ctx, progress, 5.0, Instant::now(), bounds);
            assert!(wait > TERMINAL_PROGRESS_TIMEOUT / 2 && wait <= TERMINAL_PROGRESS_TIMEOUT);
            assert_eq!(shapes[0], (track, color.gamma_multiply(0.35)));
            if percent == 0 {
                assert_eq!(shapes.len(), 1);
            } else {
                let expected = track.with_max_x(track.left() + f32::from(percent) * 2.0);
                assert_eq!(shapes[1..], [(expected, color)]);
            }
        }
    }

    #[test]
    fn animation_moves_with_frame_time_and_stops_when_hidden_or_expired() {
        let ctx = context();
        let bounds = pane();
        let progress = TerminalProgress::Indeterminate;
        let visible = bounds.with_min_x(bounds.left() + 5.0);
        let (first, wait) = frame(&ctx, progress, 0.0, Instant::now(), visible);
        let (second, _) = frame(&ctx, progress, 0.8, Instant::now(), visible);
        assert!(wait <= ANIMATION_INTERVAL);
        assert_eq!(first[1].0.left(), bounds.left());
        assert_eq!(second[1].0.right(), bounds.right());
        assert_eq!(first[1].0.width(), second[1].0.width());
        let below = bounds.with_min_y(bounds.top() + BAR_HEIGHT);
        for (clip, report) in [
            (below, Instant::now()),
            (visible, Instant::now() - TERMINAL_PROGRESS_TIMEOUT),
        ] {
            let (shapes, wait) = frame(&ctx, progress, 1.0, report, clip);
            assert!(shapes.is_empty());
            assert_eq!(wait, Duration::MAX);
        }
    }
}
