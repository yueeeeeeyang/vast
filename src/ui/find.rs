//! 非模态查找。每次提交绑定查询文字和匹配模式，输入停顿后自动更新。

mod repeat;
pub(super) mod toolbar;

use std::{ops::Range, time::Duration};

use eframe::egui::{self, Align2, Key, Vec2};
use vast::{MAX_QUERY_BYTES, SearchCounts, SearchOptions, SearchStatus, SelectionTask, Session};

use super::dialog;
use toolbar::{Counter, Toolbar, mode_button};

const TYPE_DELAY: Duration = Duration::from_millis(180);
const FIELD_ID: &str = "查找文字";
const SELECTION_TOO_LONG: &str =
    "选区超过查找上限（UTF-8 编码最多 1 MiB），请缩短选区或直接输入查找内容。";
pub(super) const AREA_ID: &str = "查找浮层";

#[derive(Default)]
pub(super) struct FindBar {
    query: String,
    selection_read: Option<(u64, SelectionTask<String>)>,
    pub(super) hit: Option<Range<u64>>,
    options: SearchOptions,
    search_at: Option<f64>,
    offer_wrap: bool,
    start_error: Option<String>,
    needs_focus: bool,
    opening_input: Vec<egui::Event>,
    at_bottom: bool,
    bounds: Option<egui::Rect>,
    enter_repeat: repeat::EnterRepeat,
}

pub(super) enum Action {
    None,
    Reveal(u64),
    Close,
}

/// 只观察按下时的事件坐标，保留同一次点击供正文、滚动条或右键菜单处理。
fn pressed_outside(ctx: &egui::Context, rect: egui::Rect) -> bool {
    ctx.input(|input| {
        input.raw.events.iter().any(|event| match event {
            egui::Event::PointerButton {
                pos, pressed: true, ..
            }
            | egui::Event::Touch {
                pos,
                phase: egui::TouchPhase::Start,
                ..
            } => !rect.contains(*pos),
            _ => false,
        })
    })
}

impl FindBar {
    /// 在原文快照上读取选区，保留制表符和换行。查找框关闭时会随之取消读取。
    pub(super) fn read_selection(&mut self, session: &Session, range: Range<u64>) {
        if range.is_empty() {
            return;
        }
        // 支持的编码中，源字节最多为解码后 UTF-8 字节数的两倍。先排除确定超限的选区。
        if range.end - range.start > 2 * MAX_QUERY_BYTES as u64 {
            self.start_error = Some(SELECTION_TOO_LONG.to_owned());
            return;
        }
        let start = range.start;
        match session.copy_selection(range) {
            Ok(task) => self.selection_read = Some((start, task)),
            Err(error) => self.start_error = Some(format!("读取查找选区失败：{error}")),
        }
    }

    /// 首次匹配从选区起点开始。选中预填的查询，方便直接输入替换。
    fn poll_selection(&mut self, ctx: &egui::Context, session: &Session) -> Option<u64> {
        let (start, task) = self.selection_read.as_ref()?;
        let result = task.poll(session)?;
        let start = *start;
        self.selection_read = None;
        match result {
            Ok(text) if text.len() <= MAX_QUERY_BYTES => {
                self.query = text;
                let id = egui::Id::new(FIELD_ID);
                let mut state = egui::text_edit::TextEditState::default();
                state
                    .cursor
                    .set_char_range(Some(egui::text::CCursorRange::two(
                        egui::text::CCursor::default(),
                        egui::text::CCursor::new(self.query.chars().count()),
                    )));
                state.store(ctx, id);
                Some(start)
            }
            Ok(_) => {
                self.start_error = Some(SELECTION_TOO_LONG.to_owned());
                None
            }
            Err(error) => {
                self.start_error = Some(format!("读取查找选区失败：{error}"));
                None
            }
        }
    }

    /// 将焦点交给搜索框。首次显示时 egui 可能仍在测量浮层尺寸。
    pub(super) fn focus(&mut self, ctx: &egui::Context) {
        self.needs_focus = true;
        ctx.memory_mut(|memory| memory.request_focus(egui::Id::new(FIELD_ID)));
    }

    /// 浮层首次测量时输入框暂不可交互，把紧随快捷键的编辑事件按原顺序交给可见的输入框。
    fn focus_field(&mut self, ui: &egui::Ui) {
        if !self.needs_focus {
            return;
        }
        if !ui.is_visible() {
            ui.input_mut(|input| {
                self.opening_input
                    .extend(input.events.extract_if(.., |event| {
                        matches!(
                            event,
                            egui::Event::Text(_)
                                | egui::Event::Paste(_)
                                | egui::Event::Ime(_)
                                | egui::Event::Key { .. }
                                | egui::Event::Cut
                                | egui::Event::Copy
                        )
                    }));
            });
            return;
        }
        ui.memory_mut(|memory| memory.request_focus(egui::Id::new(FIELD_ID)));
        if !self.opening_input.is_empty() {
            ui.input_mut(|input| {
                input.events.splice(..0, self.opening_input.drain(..));
            });
        }
        self.needs_focus = false;
    }

    /// 浮层消失时释放键盘焦点，使方向键可直接再次滚动正文。
    pub(super) fn surrender_focus(ctx: &egui::Context) {
        ctx.memory_mut(|memory| memory.surrender_focus(egui::Id::new(FIELD_ID)));
    }

    /// 命中被浮层盖住时切换到另一端，仍为正文保留全部显示行。
    pub(super) fn avoid_covering(&mut self, ctx: &egui::Context) {
        self.at_bottom = !self.at_bottom;
        ctx.request_repaint();
    }

    /// 绘制靠右的查找框。current 是新查询的正文起点，返回本帧唯一的导航或关闭动作。
    pub(super) fn show(
        &mut self,
        ctx: &egui::Context,
        session: &mut Session,
        current: u64,
        pane_bounds: egui::Rect,
    ) -> Action {
        // 按下时用户看到的是上一帧的位置，浮层即将避让命中时也按该位置命中测试。
        if self.bounds.is_some_and(|rect| pressed_outside(ctx, rect)) {
            return Action::Close;
        }
        let (anchor, inset) = if self.at_bottom {
            (Align2::RIGHT_BOTTOM, -20.0)
        } else {
            (Align2::RIGHT_TOP, 10.0)
        };
        let output = egui::Area::new(egui::Id::new(AREA_ID))
            .pivot(anchor)
            .anchor(anchor, Vec2::new(-dialog::NAVIGATION_RIGHT_INSET, inset))
            .constrain_to(pane_bounds)
            .movable(false)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style())
                    .show(ui, |ui| {
                        egui::containers::menu::menu_style(ui.style_mut());
                        self.controls(ui, session, current)
                    })
                    .inner
            });
        let rect = output.response.rect;
        if self.bounds.replace(rect).is_none() && pressed_outside(ctx, rect) {
            return Action::Close;
        }
        output.inner
    }

    /// 先处理修改和提交，再领取结果，避免旧命中在用户修改输入的同一帧触发跳转。
    fn controls(&mut self, ui: &mut egui::Ui, session: &mut Session, current: u64) -> Action {
        ui.set_max_width(dialog::navigation_content_width(ui));
        let bar = Toolbar::layout(ui, session.length().unwrap_or(0));
        self.focus_field(ui);
        let selection_start = if ui.is_visible() {
            self.poll_selection(ui.ctx(), session)
        } else {
            None
        };
        let field = bar.text_edit(ui, &mut self.query, egui::Id::new(FIELD_ID));
        let selection_start = selection_start.filter(|_| !field.changed());
        if field.changed() {
            self.selection_read = None;
        }
        let case_clicked = mode_button(
            ui,
            bar.case_button,
            "Aa",
            "Match case",
            self.options.case_sensitive,
            AREA_ID,
        )
        .clicked();
        let regex_clicked = mode_button(
            ui,
            bar.regex_button,
            ".*",
            "Use regular expression",
            self.options.regex,
            AREA_ID,
        )
        .clicked();
        let mode_changed = case_clicked || regex_clicked;
        if case_clicked {
            self.options.case_sensitive = !self.options.case_sensitive;
        }
        if regex_clicked {
            self.options.regex = !self.options.regex;
        }
        let now = ui.input(|i| i.time);
        let origin = self
            .hit
            .as_ref()
            .filter(|_| mode_changed)
            .map_or(current, |hit| hit.start);
        if field.changed() || mode_changed {
            self.enter_repeat.reset();
            session.cancel_search();
            self.hit = None;
            self.start_error = None;
            self.offer_wrap = false;
            self.search_at = (!self.query.is_empty()).then_some(now + TYPE_DELAY.as_secs_f64());
        }
        let status = session.search_status();
        let wrap = status == SearchStatus::NotFound && self.offer_wrap;
        let awaiting_hit = matches!(status, SearchStatus::Found(_)) && self.hit.is_none();
        let enabled = !self.query.is_empty()
            && !matches!(status, SearchStatus::Running { .. })
            && !awaiting_hit;
        // 输入法确认候选字时文本框仍有焦点，这次回车只交给文本输入。
        let navigation_counts = session.search_counts();
        let only_hit = navigation_counts.current == Some(1) && navigation_counts.total == Some(1);
        let repeat_ready = !session.is_loading()
            && (self.hit.is_some() && matches!(status, SearchStatus::Found(_)) && !only_hit
                || wrap && navigation_counts.total != Some(0));
        let enter = self
            .enter_repeat
            .advance(ui.ctx(), !field.has_focus(), repeat_ready);
        let due = selection_start.is_some() || self.search_at.is_some_and(|at| at <= now);
        if enabled && (enter.is_some() || due || mode_changed) {
            let repeat_wrap = enter == Some(repeat::Advance::Repeat)
                && navigation_counts.current.is_some()
                && navigation_counts.current == navigation_counts.total;
            let start = if wrap || repeat_wrap {
                0
            } else {
                self.hit
                    .as_ref()
                    .map_or(selection_start.unwrap_or(origin), |hit| hit.end)
            };
            // 文件末尾的零宽匹配也能继续查找，即使文档长度为零。
            self.offer_wrap = start != 0 || self.hit.is_some();
            self.hit = None;
            self.search_at = None;
            self.start_error = session
                .start_search(&self.query, start, self.options)
                .err()
                .map(|e| e.to_string());
            if enter.is_some() || mode_changed {
                field.request_focus();
            }
        } else if mode_changed || field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
            field.request_focus();
        }
        if let Some(at) = self.search_at {
            ui.ctx()
                .request_repaint_after(Duration::from_secs_f64((at - now).max(0.0)));
        }
        let status = session.search_status();
        let counts = session.search_counts();
        let counter = count_display(
            &counts,
            &status,
            self.search_at.is_some(),
            self.query.is_empty() || self.start_error.is_some(),
        );
        let hint = match status {
            SearchStatus::Running { scanned, total } => {
                format!("Scanned {scanned} of {total} bytes")
            }
            _ => "Current match / total matches".to_owned(),
        };
        bar.show_count(ui, counter, &hint);
        // 较长的提示在控件下方换行，避免浮层向左扩张而移走指针下的模式开关。
        ui.set_max_width(ui.min_size().x);
        if let Some(error) = &self.start_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
            return Action::None;
        }
        match status {
            SearchStatus::Found(range) if self.hit.is_none() => {
                let offset = range.start;
                self.hit = Some(range);
                return Action::Reveal(offset);
            }
            SearchStatus::NotFound => {
                ui.weak(if self.offer_wrap {
                    "End of file. Press Enter to search from the start."
                } else {
                    "No matches"
                });
            }
            SearchStatus::Failed(error) => {
                self.hit = None;
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            _ => {}
        }
        Action::None
    }
}

/// 区分等待输入、正在统计和已完成，只有实际进行中的统计才显示加载动画。
fn count_display(
    counts: &SearchCounts,
    status: &SearchStatus,
    pending: bool,
    inactive: bool,
) -> Counter {
    if inactive || pending || matches!(status, SearchStatus::Idle | SearchStatus::Failed(_)) {
        return Counter {
            text: "— / —".to_owned(),
            loading: false,
        };
    }
    if counts.total == Some(0) {
        return Counter {
            text: "0 / 0".to_owned(),
            loading: false,
        };
    }
    let current = if matches!(status, SearchStatus::Found(_)) {
        counts
            .current
            .map_or_else(|| "—".to_owned(), |number| number.to_string())
    } else {
        "—".to_owned()
    };
    match counts.total {
        Some(total) => Counter {
            text: format!("{current} / {total}"),
            loading: false,
        },
        None => Counter {
            text: format!("{current} /"),
            loading: true,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_bar_stays_inside_its_pane_when_avoiding_a_match() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 600.0));
        let pane = egui::Rect::from_min_size(egui::pos2(100.0, 180.0), egui::vec2(270.0, 240.0));
        let mut bar = FindBar::default();
        let mut session = Session::untitled(|| {}).unwrap();
        for at_bottom in [false, true] {
            if at_bottom {
                bar.avoid_covering(&ctx);
            }
            for _ in 0..3 {
                let _ = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |ctx| {
                        bar.show(ctx, &mut session, 0, pane);
                    },
                );
            }
            let rect = bar.bounds.unwrap();
            assert!(pane.contains_rect(rect));
            assert_eq!(rect.center().y > pane.center().y, at_bottom);
        }
    }

    #[test]
    fn spinner_tracks_background_counting_independently_of_navigation() {
        let unknown = SearchCounts::default();
        let running = SearchStatus::Running {
            scanned: 42,
            total: 100,
        };
        for status in [
            &running,
            &SearchStatus::NotFound,
            &SearchStatus::Found(4..7),
        ] {
            let counter = count_display(&unknown, status, false, false);
            assert!(counter.loading);
            assert_eq!(counter.text, "— /");
        }
        for (status, pending, inactive) in [
            (SearchStatus::Idle, false, false),
            (
                SearchStatus::Failed("无法读取文件".to_owned()),
                false,
                false,
            ),
            (running.clone(), true, false),
            (running, false, true),
        ] {
            let counter = count_display(&unknown, &status, pending, inactive);
            assert!(!counter.loading);
            assert_eq!(counter.text, "— / —");
        }
        let counts = SearchCounts {
            current: None,
            total: Some(0),
        };
        let empty = count_display(&counts, &SearchStatus::NotFound, false, false);
        assert!(!empty.loading);
        assert_eq!(empty.text, "0 / 0");
    }
}
