use std::time::Duration;

use eframe::egui::{self, Event, Key};

const HOLD_DELAY: Duration = Duration::from_millis(350);
const REPEAT_INTERVAL: Duration = Duration::from_millis(120);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Advance {
    Press,
    Repeat,
}

/// 按下时立即前进；持续按住后，使用界面时钟控制节奏。低帧率时不补发错过的跳转。
#[derive(Default)]
pub(super) struct EnterRepeat {
    next_at: Option<f64>,
}

impl EnterRepeat {
    /// 换词或切换匹配模式时，上一轮按住的回车不再触发导航。
    pub(super) fn reset(&mut self) {
        self.next_at = None;
    }

    /// 文本框接受回车后才开始长按。上次命中尚未就绪时等待后台唤醒，松手或失焦立即结束。
    pub(super) fn advance(
        &mut self,
        ctx: &egui::Context,
        accepts_press: bool,
        repeat_ready: bool,
    ) -> Option<Advance> {
        let (now, pressed, held) = ctx.input(|input| {
            let active = input.focused && input.modifiers.is_none();
            let pressed = active
                && accepts_press
                && input.events.iter().any(|event| {
                    matches!(
                        event,
                        Event::Key {
                            key: Key::Enter,
                            pressed: true,
                            repeat: false,
                            modifiers,
                            ..
                        } if modifiers.is_none()
                    )
                });
            (input.time, pressed, active && input.key_down(Key::Enter))
        });
        if !held {
            self.reset();
            return pressed.then_some(Advance::Press);
        }
        if pressed {
            self.next_at = Some(now + HOLD_DELAY.as_secs_f64());
        }
        let next = self.next_at?;
        if now < next {
            ctx.request_repaint_after(Duration::from_secs_f64(next - now));
            return pressed.then_some(Advance::Press);
        }
        if repeat_ready {
            self.next_at = Some(now + REPEAT_INTERVAL.as_secs_f64());
            ctx.request_repaint_after(REPEAT_INTERVAL);
        }
        repeat_ready.then_some(Advance::Repeat)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::find::FindBar;
    use egui::{Modifiers, RawInput};
    use std::{thread, time::Instant};
    use vast::{SearchStatus, Session};

    fn enter(pressed: bool, repeat: bool) -> Event {
        Event::Key {
            key: Key::Enter,
            physical_key: Some(Key::Enter),
            pressed,
            repeat,
            modifiers: Modifiers::NONE,
        }
    }

    #[test]
    fn held_enter_advances_at_a_fixed_rate_wraps_and_stops_on_release() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), b"x x x x").unwrap();
        let ctx = egui::Context::default();
        let mut session = Session::open(file.path().to_owned(), || {}).unwrap();
        let mut bar = FindBar::default();
        bar.focus(&ctx);
        let mut frame = |time: f64, events: Vec<Event>, expected: Option<u64>| {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut events = events;
            loop {
                session.poll();
                assert!(session.error().is_none(), "{:?}", session.error());
                let input = RawInput {
                    time: Some(time),
                    events: std::mem::take(&mut events),
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(720.0, 320.0),
                    )),
                    ..Default::default()
                };
                let _ = ctx.run(input, |ctx| {
                    bar.show(ctx, &mut session, 0, ctx.content_rect());
                });
                if !session.is_loading()
                    && !matches!(session.search_status(), SearchStatus::Running { .. })
                    && bar.hit.as_ref().map(|hit| hit.start) == expected
                    && (expected != Some(6) || session.search_counts().total == Some(4))
                {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "时间 {time} 时命中应为 {expected:?}，实际为 {:?}",
                    bar.hit
                );
                thread::sleep(Duration::from_millis(1));
            }
        };
        frame(0.0, vec![], None);
        frame(
            0.02,
            vec![Event::Text("x".into()), enter(true, false)],
            Some(0),
        );
        frame(0.10, vec![enter(true, true)], Some(0));
        frame(0.36, vec![], Some(0));
        frame(0.38, vec![], Some(2));
        // 平台重复事件与绘制帧都可能更密。每个节拍只走一处，慢帧也不追赶。
        frame(0.40, vec![enter(true, true)], Some(2));
        frame(0.51, vec![], Some(4));
        frame(1.50, vec![], Some(6));
        frame(1.63, vec![], Some(0));
        frame(1.66, vec![enter(false, false)], Some(0));
        frame(2.80, vec![], Some(0));
        frame(2.90, vec![enter(true, false), enter(false, false)], Some(2));
        frame(3.90, vec![], Some(2));
    }

    #[test]
    fn waiting_for_a_slow_hit_does_not_queue_or_replay_missed_steps() {
        let ctx = egui::Context::default();
        let mut repeat = EnterRepeat::default();
        let mut tick = |time, events, ready| {
            let input = RawInput {
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut action = None;
            let _ = ctx.run(input, |ctx| action = repeat.advance(ctx, true, ready));
            action
        };
        assert_eq!(
            tick(0.0, vec![enter(true, false)], false),
            Some(Advance::Press)
        );
        assert_eq!(tick(0.4, vec![], false), None);
        assert_eq!(tick(5.0, vec![enter(true, true)], false), None);
        assert_eq!(tick(5.1, vec![], true), Some(Advance::Repeat));
        assert_eq!(tick(5.11, vec![], true), None);
        assert_eq!(tick(5.25, vec![enter(false, false)], false), None);
        assert_eq!(tick(6.0, vec![], true), None);
    }

    #[test]
    fn focus_loss_or_an_enter_reserved_for_ime_does_not_start_repeats() {
        let ctx = egui::Context::default();
        let mut repeat = EnterRepeat::default();
        let mut frame = |time, focused, accepts, events| {
            let input = RawInput {
                time: Some(time),
                focused,
                events,
                ..Default::default()
            };
            let mut advanced = false;
            let _ = ctx.run(input, |ctx| {
                advanced = repeat.advance(ctx, accepts, true).is_some()
            });
            advanced
        };
        assert!(!frame(0.0, true, false, vec![enter(true, false)]));
        assert!(!frame(1.0, true, true, vec![]));
        assert!(!frame(1.1, true, true, vec![enter(false, false)]));
        assert!(frame(2.0, true, true, vec![enter(true, false)]));
        assert!(!frame(2.5, false, true, vec![]));
        assert!(!frame(3.0, true, true, vec![]));
    }
}
