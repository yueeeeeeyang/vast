//! 正文只捕获起点在文字区的主键手势，拖出视口后仍按原文坐标扩展选区。

use std::{io, ops::Range};

use eframe::egui::{self, Event, PointerButton, Pos2, Rect, Response, Ui, Vec2};
use vast::{Row, SelectionTask, SelectionUnit, Session, View, WindowOffset};

use super::Editor;
use crate::ui::edit_cursor::{RowHit, row_hit};

const EDGE_CELLS_PER_SECOND: f32 = 25.0;
const MAX_SCROLL_STEP: i32 = 8;
const EDGE_POINTS: f32 = 14.0;

#[derive(Default)]
pub(super) struct PointerSelection {
    drag: Option<Drag>,
    last_click: Option<Click>,
    task: Option<SelectionTask>,
}

struct Drag {
    origin: Pos2,
    position: Pos2,
    pressed_at: f64,
    moved: bool,
}

impl Drag {
    fn move_to(&mut self, position: Pos2, click_distance: f32) {
        self.position = position;
        self.moved |= self.origin.distance(position) > click_distance;
    }
}

struct Click {
    position: Pos2,
    released_at: f64,
    count: u8,
}

#[derive(Clone, Copy)]
pub(crate) struct TextArea {
    pub(crate) rect: Rect,
    pub(crate) thumb_rects: [Option<Rect>; 2],
    pub(crate) cell: f32,
    pub(crate) row_height: f32,
    pub(crate) inset: f32,
    pub(crate) horizontal_max: u64,
}

impl TextArea {
    /// 文字光标与按下位置避开滑块，已经开始的文字拖选可以穿过滑块。
    fn contains_text(&self, point: Pos2) -> bool {
        let over_thumb = self
            .thumb_rects
            .iter()
            .flatten()
            .any(|thumb| thumb.contains(point));
        self.rect.contains(point) && !over_thumb
    }

    /// 仅在实际可见行上命中。预读的下一行不能提前进入选区。
    fn hit(self, rows: &[Row], point: Pos2) -> Option<RowHit> {
        if rows.is_empty() || !self.rect.is_positive() {
            return None;
        }
        let visible = ((self.rect.height() + self.inset) / self.row_height).ceil() as usize;
        let pos = self.rect.clamp(point);
        let index = ((pos.y - self.rect.top() + self.inset) / self.row_height).floor() as usize;
        let row = rows.get(index.min(visible.min(rows.len()).saturating_sub(1)))?;
        let column = (pos.x - self.rect.left()) / self.cell + row.leading_clip as f32;
        Some(row_hit(row, column))
    }

    /// 到达首末页时停止发请求，让停在边缘的鼠标不会持续刷新同一个视口。
    fn scroll(self, pos: Pos2, view: &View, session: &Session, frame_seconds: f32) -> Vec2 {
        // 视口更新较慢时最多消费原来的一个步长，避免下一帧补走等待期间的距离。
        let units = (frame_seconds * EDGE_CELLS_PER_SECOND).clamp(0.0, 1.0);
        let mut vertical = scroll_step(pos.y, self.rect.top(), self.rect.bottom(), self.row_height)
            as f32
            * self.row_height
            * units;
        let mut horizontal = scroll_step(pos.x, self.rect.left(), self.rect.right(), self.cell)
            as f32
            * self.cell
            * units;
        if vertical < 0.0 && view.anchor == 0 {
            vertical = vertical.max(-self.inset);
        }
        if vertical > 0.0 {
            let rows_left = view
                .first_line_number
                .filter(|_| !view.word_wrap)
                .zip(session.line_count())
                .map(|(top, total)| total.saturating_sub(top - 1))
                .or_else(|| {
                    let last = view.rows.last()?;
                    let end = last.document_offset(WindowOffset(last.text.len()))?.0;
                    (Some(end) == session.length()).then_some(view.rows.len() as u64)
                });
            let reached = ((self.rect.height() + self.inset + vertical) / self.row_height).ceil();
            if let Some(left) = rows_left.filter(|&left| left <= reached as u64) {
                let remaining = left as f32 * self.row_height - self.rect.height() - self.inset;
                vertical = vertical.min(remaining.max(0.0));
            }
        }
        if (horizontal < 0.0 && view.horizontal_offset == 0)
            || (horizontal > 0.0 && view.horizontal_offset >= self.horizontal_max)
        {
            horizontal = 0.0;
        }
        Vec2::new(horizontal, vertical)
    }
}

/// 靠边时缓慢移动，越过边缘后每多移一格加快一步。窄视口也保留中间的静止区域。
fn scroll_step(position: f32, min: f32, max: f32, cell: f32) -> i32 {
    let band = EDGE_POINTS.min((max - min) / 4.0);
    if position < min + band {
        -(1 + ((min - position).max(0.0) / cell).min((MAX_SCROLL_STEP - 1) as f32) as i32)
    } else if position > max - band {
        1 + ((position - max).max(0.0) / cell).min((MAX_SCROLL_STEP - 1) as f32) as i32
    } else {
        0
    }
}

enum Action {
    Press(Pos2, bool),
    Move(Pos2),
    Release(Pos2),
}

impl Editor {
    /// 返回本帧跟随指针的滚动距离（逻辑点）。视口尚未交付时由后台完成通知唤醒。
    pub(in crate::ui) fn pointer(
        &mut self,
        ui: &Ui,
        pane: &Response,
        session: &Session,
        area: TextArea,
    ) -> io::Result<Vec2> {
        if !ui.input(|i| i.focused) {
            self.suspend_input();
            return Ok(Vec2::ZERO);
        }
        let hovered = ui
            .input(|i| i.pointer.hover_pos())
            .is_some_and(|p| area.contains_text(p));
        if pane.contains_pointer() && hovered {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
            if session.is_editable() {
                ui.output_mut(|out| out.mutable_text_under_cursor = true);
            }
        }
        let (time, held, actions) = ui.input(|i| {
            let actions = i
                .events
                .iter()
                .filter_map(|event| match *event {
                    Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed: true,
                        modifiers,
                    } => Some(Action::Press(pos, modifiers.shift)),
                    Event::PointerMoved(pos) => Some(Action::Move(pos)),
                    Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed: false,
                        ..
                    } => Some(Action::Release(pos)),
                    _ => None,
                })
                .collect::<Vec<_>>();
            (i.time, i.pointer.primary_down(), actions)
        });
        let options = ui.ctx().options(|o| o.input_options);
        let hit = |pos| session.view().and_then(|view| area.hit(&view.rows, pos));
        for action in actions {
            match action {
                Action::Press(pos, shift) => {
                    self.pointer.drag = None;
                    if !area.contains_text(pos) || ui.ctx().layer_id_at(pos) != Some(ui.layer_id())
                    {
                        self.pointer.last_click = None;
                        continue;
                    }
                    let Some(target) = hit(pos) else { continue };
                    self.pointer.task = None;
                    self.copy_when_selected = false;
                    self.place_pointer(session, target.caret, shift)?;
                    if shift {
                        self.pointer.last_click = None;
                    }
                    self.pointer.drag = Some(Drag {
                        origin: pos,
                        position: pos,
                        pressed_at: time,
                        moved: false,
                    });
                    self.active = true;
                    self.preedit = None;
                    self.reveal = false;
                    pane.request_focus();
                }
                Action::Move(pos) => {
                    if let Some(drag) = &mut self.pointer.drag {
                        drag.move_to(pos, options.max_click_dist);
                    }
                }
                Action::Release(pos) => {
                    let Some(mut drag) = self.pointer.drag.take() else {
                        continue;
                    };
                    drag.move_to(pos, options.max_click_dist);
                    let Some(target) = hit(pos) else { continue };
                    if drag.moved {
                        self.place_pointer(session, target.caret, true)?;
                        self.pointer.last_click = None;
                    } else if time - drag.pressed_at <= options.max_click_duration {
                        let count = self
                            .pointer
                            .last_click
                            .take()
                            .filter(|last| {
                                pos.distance(last.position) <= options.max_click_dist
                                    && time - last.released_at <= options.max_double_click_delay
                            })
                            .map_or(1, |last| last.count % 3 + 1);
                        self.pointer.last_click = Some(Click {
                            position: pos,
                            released_at: time,
                            count,
                        });
                        let unit = match count {
                            2 => target.glyph.map(|byte| (byte, SelectionUnit::Word)),
                            3 => Some((target.glyph.unwrap_or(target.caret), SelectionUnit::Line)),
                            _ => None,
                        };
                        if let Some((byte, unit)) = unit {
                            self.pointer.task = Some(session.select_unit(byte, unit)?);
                        }
                    }
                }
            }
        }
        if let Some(result) = self
            .pointer
            .task
            .as_ref()
            .and_then(|task| task.poll(session))
        {
            self.accept_selection(result)?;
        }
        if !held {
            self.pointer.drag = None;
        }
        let Some(drag) = self.pointer.drag.as_ref().filter(|drag| drag.moved) else {
            return Ok(Vec2::ZERO);
        };
        let pos = drag.position;
        if let Some(target) = hit(pos)
            && target.caret != self.cursor.head
        {
            self.place_pointer(session, target.caret, true)?;
        }
        let Some(view) = session.view().filter(|_| !session.is_loading()) else {
            return Ok(Vec2::ZERO);
        };
        let scroll = area.scroll(pos, view, session, ui.input(|i| i.stable_dt));
        if scroll != Vec2::ZERO {
            ui.ctx().request_repaint();
        }
        Ok(scroll)
    }

    /// 只读文档已由视口将替换字形映回原字节，直接取命中即可跨越含非法编码的片段。
    fn place_pointer(&mut self, session: &Session, byte: u64, extend: bool) -> io::Result<()> {
        if session.is_editable() {
            self.cursor.place_at(session, byte, extend)
        } else {
            self.cursor.place(byte, extend);
            Ok(())
        }
    }

    /// 依赖选区的输入从小文件已有的内存快照取得范围，再在同一帧更新正文。
    pub(super) fn finish_selection_for_edit(&mut self, session: &Session) -> io::Result<()> {
        if let Some(task) = &self.pointer.task {
            let result = task.finish_for_edit(session);
            self.accept_selection(result)?;
        }
        Ok(())
    }

    fn accept_selection(&mut self, result: io::Result<Range<u64>>) -> io::Result<()> {
        self.pointer.task = None;
        let range = result.inspect_err(|_| self.copy_when_selected = false)?;
        self.cursor.place(range.start, false);
        self.cursor.place(range.end, true);
        Ok(())
    }

    pub(in crate::ui) fn selection_pending(&self) -> bool {
        self.pointer.task.is_some()
    }
}
