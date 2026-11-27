//! 正文编辑只处理光标、选区和当前视口的命中测试，文档事务由会话提交。

use std::io;

use eframe::egui::{self, Event, ImeEvent, Key, Rect, Response, Ui};
use vast::{Row, Session};

use super::edit_cursor::{Cursor, Motion, row_column};

mod pointer;
pub(super) use pointer::TextArea;

#[derive(Default)]
pub(super) struct Editor {
    pub(super) cursor: Cursor,
    pub(super) active: bool,
    pub(super) reveal: bool,
    /// 候选串只在视口绘制，输入法确认后才产生一次撤销记录。
    preedit: Option<String>,
    pointer: pointer::PointerSelection,
    copy_when_selected: bool,
}

impl Editor {
    /// 离开正文时撤回候选串和指针捕获，已选中的文档范围可以随后恢复。
    pub(super) fn blur(&mut self) {
        self.suspend_input();
        self.active = false;
    }

    /// 等待保存确认时保留插入点，用户取消后能继续在原处输入。
    pub(super) fn suspend_input(&mut self) {
        self.preedit = None;
        self.pointer = Default::default();
        self.copy_when_selected = false;
        self.reveal = false;
    }

    /// 输入事件按平台送达顺序取走，避免大段粘贴的字符串被逐帧复制。
    pub(super) fn keyboard(
        &mut self,
        ui: &Ui,
        pane: &Response,
        session: &mut Session,
        initial: u64,
    ) -> io::Result<()> {
        if !ui.input(|i| i.focused) || (ui.ctx().wants_keyboard_input() && !pane.has_focus()) {
            self.preedit = None;
            return Ok(());
        }
        let mut active = self.active;
        let editable = session.is_editable();
        let events = ui.input_mut(|i| {
            i.events
                .extract_if(.., |e| {
                    if !editable {
                        return active && matches!(e, Event::Copy);
                    }
                    let handled = match e {
                        Event::Ime(ImeEvent::Disabled) => active,
                        Event::Text(_) | Event::Paste(_) | Event::Ime(_) => true,
                        Event::Copy | Event::Cut => active,
                        Event::Key {
                            key,
                            pressed: true,
                            modifiers,
                            ..
                        } => {
                            (modifiers.command && matches!(key, Key::A | Key::Z | Key::Y))
                                || (!modifiers.command
                                    && matches!(
                                        key,
                                        Key::Enter | Key::Tab | Key::Backspace | Key::Delete
                                    ))
                                || (active
                                    && matches!(
                                        key,
                                        Key::ArrowLeft
                                            | Key::ArrowRight
                                            | Key::ArrowUp
                                            | Key::ArrowDown
                                            | Key::Home
                                            | Key::End
                                            | Key::Escape
                                    ))
                        }
                        _ => false,
                    };
                    active |= handled;
                    handled
                })
                .collect::<Vec<_>>()
        });
        // 复制等到下一帧也能交付；对依赖选区的修改必须先取得确切范围，再允许同帧保存、关窗。
        if self.selection_pending() {
            let needs_selection = events.iter().any(|event| {
                matches!(
                    event,
                    Event::Cut
                        | Event::Paste(_)
                        | Event::Text(_)
                        | Event::Ime(ImeEvent::Commit(_))
                        | Event::Key {
                            key: Key::Backspace | Key::Delete | Key::Enter | Key::Tab,
                            ..
                        }
                )
            });
            if needs_selection {
                self.finish_selection_for_edit(session)?;
            } else if events
                .iter()
                .any(|event| matches!(event, Event::Key { .. }))
            {
                // 单独移动光标或全选会取代尚在查找的选区。
                self.suspend_input();
            } else {
                for event in events {
                    if matches!(event, Event::Copy) {
                        self.copy_when_selected = true;
                    } else {
                        self.apply_event(ui.ctx(), session, event)?;
                    }
                }
                return Ok(());
            }
        }
        if std::mem::take(&mut self.copy_when_selected) {
            self.apply_event(ui.ctx(), session, Event::Copy)?;
        }
        if !events.is_empty() {
            if !self.active {
                self.cursor.place_at(session, initial, false)?;
                self.active = true;
            }
            pane.request_focus();
        }
        if editable && self.active && pane.has_focus() {
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    pane.id,
                    egui::EventFilter {
                        tab: true,
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        escape: true,
                    },
                )
            });
        }
        let mut outcome = Ok(());
        for event in events {
            // 超限粘贴只拒绝本次替换，同一帧稍后到达的独立按键仍须按顺序执行。
            if let Err(error) = self.apply_event(ui.ctx(), session, event) {
                outcome = Err(error);
            }
        }
        outcome
    }

    /// 单个输入提交一次编辑或移动，失败原因返回给正文提示。
    fn apply_event(
        &mut self,
        ctx: &egui::Context,
        session: &mut Session,
        event: Event,
    ) -> io::Result<()> {
        match event {
            Event::Ime(ImeEvent::Enabled) => self.preedit = Some(String::new()),
            Event::Ime(ImeEvent::Preedit(value)) => self.preedit = Some(value),
            Event::Ime(ImeEvent::Disabled) => self.preedit = None,
            Event::Ime(ImeEvent::Commit(value)) => {
                self.preedit = None;
                if !value.is_empty() {
                    self.replace(session, &value)?;
                }
            }
            Event::Text(value)
                if self.preedit.is_none() && !matches!(value.as_str(), "" | "\r" | "\n") =>
            {
                self.replace(session, &value)?;
            }
            Event::Paste(value) if !value.is_empty() => {
                self.preedit = None;
                self.replace(session, &value)?;
            }
            Event::Copy | Event::Cut if self.preedit.is_none() => {
                let range = self.cursor.selection();
                if !range.is_empty() {
                    if range.end - range.start > vast::EDIT_LIMIT_BYTES {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "Selection exceeds 64 MiB. Select less text to copy.",
                        ));
                    }
                    let value = if session.is_editable() {
                        session.read_text(range)?
                    } else {
                        String::from_utf8(session.read_bytes(range)?).unwrap_or_else(|error| {
                            String::from_utf8_lossy(error.as_bytes()).into_owned()
                        })
                    };
                    if matches!(event, Event::Cut) {
                        self.replace(session, "")?;
                    }
                    ctx.copy_text(value);
                }
            }
            Event::Key { key, modifiers, .. } => {
                if self.preedit.is_some() {
                    if key == Key::Escape {
                        self.preedit = None;
                    }
                    return Ok(());
                }
                match key {
                    Key::A if modifiers.command => {
                        self.cursor.select_all(session.edit_snapshot()?.len());
                    }
                    Key::Z | Key::Y if modifiers.command => {
                        let offset = if key == Key::Y || modifiers.shift {
                            session.redo()?
                        } else {
                            session.undo()?
                        };
                        if let Some(offset) = offset {
                            self.cursor.after_edit(session, offset)?;
                        }
                    }
                    Key::Backspace | Key::Delete if !modifiers.command && !modifiers.alt => {
                        let range = self.cursor.deletion(session, key == Key::Backspace)?;
                        if !range.is_empty() {
                            let caret = session.replace(range, "")?;
                            self.cursor.after_edit(session, caret)?;
                        }
                    }
                    Key::Enter if !modifiers.command => {
                        let newline = self.cursor.newline(session)?;
                        self.replace(session, newline)?;
                    }
                    Key::Tab if !modifiers.command && !modifiers.shift => {
                        self.replace(session, "\t")?
                    }
                    Key::Escape => self.cursor.place(self.cursor.head, false),
                    _ => {
                        let motion = match (key, modifiers.command) {
                            (Key::Home | Key::ArrowUp, true) => Motion::DocumentStart,
                            (Key::End | Key::ArrowDown, true) => Motion::DocumentEnd,
                            (Key::Home, false) | (Key::ArrowLeft, true) => Motion::LineStart,
                            (Key::End, false) | (Key::ArrowRight, true) => Motion::LineEnd,
                            (Key::ArrowLeft, false) => Motion::Left,
                            (Key::ArrowRight, false) => Motion::Right,
                            (Key::ArrowUp, false) => Motion::Up,
                            (Key::ArrowDown, false) => Motion::Down,
                            _ => return Ok(()),
                        };
                        self.cursor.move_by(session, motion, modifiers.shift)?;
                    }
                }
                self.reveal = true;
            }
            _ => {}
        }
        Ok(())
    }

    fn replace(&mut self, session: &mut Session, value: &str) -> io::Result<()> {
        let caret = session.replace(self.cursor.selection(), value)?;
        self.cursor.after_edit(session, caret)?;
        self.reveal = true;
        Ok(())
    }

    /// 把输入法候选窗锚定到实际绘制的插入位置，预编辑不改变搜索和行索引。
    pub(super) fn paint_caret(
        &self,
        ui: &Ui,
        painter: &egui::Painter,
        row: &Row,
        first_cell: Rect,
        font: &egui::FontId,
    ) -> bool {
        let Some(column) = row_column(row, self.cursor.head) else {
            return false;
        };
        let position = first_cell.min + egui::vec2(column as f32 * first_cell.width(), 0.0);
        let height = first_cell.height();
        let clip = painter.clip_rect();
        if !clip.contains(position + egui::vec2(0.0, height * 0.5)) {
            return false;
        }
        let cursor_rect = Rect::from_min_size(position, egui::vec2(1.5, height));
        ui.output_mut(|output| {
            output.ime = Some(egui::output::IMEOutput {
                rect: clip,
                cursor_rect,
            });
        });
        let ink = ui.visuals().text_color();
        if let Some(value) = self.preedit.as_ref().filter(|s| !s.is_empty()) {
            let galley = painter.layout_no_wrap(value.clone(), font.clone(), ink);
            let bounds = Rect::from_min_size(position, galley.size());
            painter.rect_filled(bounds, 0.0, ui.visuals().panel_fill);
            painter.galley(position, galley, ink);
            painter.line_segment([bounds.left_bottom(), bounds.right_bottom()], (1.0, ink));
        } else {
            painter.rect_filled(cursor_rect, 0.0, ink);
        }
        true
    }
}
