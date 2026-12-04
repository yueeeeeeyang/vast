use eframe::egui::{Event, PointerButton, Pos2, Response};

/// egui 的双击次数由整个窗口共享；每条分隔线单独记录自己收到的点击。
#[derive(Default)]
pub(super) struct DividerClicks {
    previous: Option<(Pos2, f64)>,
}

impl DividerClicks {
    /// 只配对同一热区内的两次主键点击；拖动、失焦或点击别处会中断序列。
    pub(super) fn double_clicked(&mut self, handle: &Response) -> bool {
        let clicked = handle.clicked_by(PointerButton::Primary);
        let options = handle.ctx.options(|options| options.input_options);
        handle.ctx.input(|input| {
            if !input.focused || !handle.enabled() || (!clicked && input.pointer.primary_released())
            {
                self.previous = None;
                return false;
            }
            if !clicked {
                return false;
            }
            // 繁忙帧可能一次交付两次点击，逐个核对松开位置。
            let mut reset = false;
            for event in &input.events {
                let Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: false,
                    ..
                } = event
                else {
                    continue;
                };
                let previous = self.previous.take();
                if !handle.interact_rect.contains(*pos) {
                    continue;
                }
                if previous.is_some_and(|(point, time)| {
                    input.time - time <= options.max_double_click_delay
                        && point.distance(*pos) <= options.max_click_dist
                }) {
                    reset = true;
                } else {
                    self.previous = Some((*pos, input.time));
                }
            }
            reset
        })
    }
}
