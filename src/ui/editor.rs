//! 正文编辑只处理光标、选区和当前视口的命中测试，文档事务由会话提交。

use std::io;

use eframe::egui::{self, Event, ImeEvent, Key, Rect, Response, Ui};
use unicode_segmentation::UnicodeSegmentation;
use vast::{Row, SelectionTask, Session, display_columns};

use super::edit_cursor::{Cursor, Motion, row_cursor};

mod pointer;
pub(super) use pointer::TextArea;

#[derive(Default)]
pub(super) struct Editor {
    pub(super) cursor: Cursor,
    /// 等待编辑后的视口时，绘制仍需使用与屏幕正文对应的字节位置。
    pub(super) painted_cursor: Cursor,
    pub(super) active: bool,
    pub(super) reveal: bool,
    /// 候选串只在视口绘制，输入法确认后才产生一次撤销记录。
    preedit: Option<String>,
    pointer: pointer::PointerSelection,
    copy_when_selected: bool,
    clipboard_read: Option<SelectionTask<String>>,
}

impl Editor {
    pub(super) fn clipboard_read_pending(&self) -> bool {
        self.clipboard_read.is_some()
    }

    /// 新复制手势优先，即使目标是查找输入框或新选区尚在解析也要放弃旧结果。
    pub(super) fn cancel_clipboard_read(&mut self) {
        self.clipboard_read = None;
    }

    /// 在本帧的文件切换和输入处理后才向系统剪贴板交付，避免旧请求覆盖新复制的内容。
    pub(super) fn poll_clipboard(
        &mut self,
        ctx: &egui::Context,
        session: &Session,
    ) -> io::Result<()> {
        if let Some(result) = self
            .clipboard_read
            .as_ref()
            .and_then(|task| task.poll(session))
        {
            self.clipboard_read = None;
            ctx.copy_text(result?);
            ctx.request_repaint();
        }
        Ok(())
    }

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
                                || is_comment_shortcut(*key, *modifiers)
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
                            key: Key::Backspace | Key::Delete | Key::Enter | Key::Tab | Key::Slash,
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
        if editable && pane.has_focus() {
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
                self.cancel_clipboard_read();
                let range = self.cursor.selection();
                if !range.is_empty() {
                    if !session.is_editable()
                        && session
                            .file_format()
                            .is_none_or(|file| file.encoding.is_gb())
                    {
                        self.clipboard_read = Some(session.copy_selection(range)?);
                        return Ok(());
                    }
                    let value = if session.is_editable() {
                        session.read_text(range)?
                    } else {
                        session.read_display_text(range)?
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
                        self.replace(session, &newline)?;
                    }
                    Key::Tab if !modifiers.command && !modifiers.alt && !modifiers.ctrl => {
                        let (anchor, head) = session.indent_lines(
                            self.cursor.anchor,
                            self.cursor.head,
                            modifiers.shift,
                        )?;
                        self.set_edited_selection(session, anchor, head)?;
                    }
                    key if is_comment_shortcut(key, modifiers) => {
                        let (anchor, head) =
                            session.toggle_line_comment(self.cursor.anchor, self.cursor.head)?;
                        self.set_edited_selection(session, anchor, head)?;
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

    /// 批量编辑保留选取方向，字符拼接产生新字素时仍将端点吸附到合法边界。
    fn set_edited_selection(
        &mut self,
        session: &Session,
        anchor: u64,
        head: u64,
    ) -> io::Result<()> {
        if anchor == head {
            self.cursor.after_edit(session, head)
        } else {
            self.cursor.place_at(session, anchor, false)?;
            self.cursor.place_at(session, head, true)
        }
    }

    fn replace(&mut self, session: &mut Session, value: &str) -> io::Result<()> {
        let caret = session.replace(self.cursor.selection(), value)?;
        self.cursor.after_edit(session, caret)?;
        self.reveal = true;
        Ok(())
    }

    /// 方块覆盖插入点右侧的字素，行尾保留一格。候选窗只锚定到视口内可见部分。
    pub(super) fn paint_caret(
        &self,
        ui: &Ui,
        painter: &egui::Painter,
        row: &Row,
        first_cell: Rect,
        font: &egui::FontId,
        ink: egui::Color32,
    ) -> bool {
        let Some((column, remaining)) = row_cursor(row, self.painted_cursor.head) else {
            return false;
        };
        let mut preview = [0; 4];
        let glyph = remaining
            .graphemes(true)
            .next()
            .unwrap_or_else(|| row.right_preview.unwrap_or(' ').encode_utf8(&mut preview));
        let columns = glyph.chars().map(display_columns).sum::<usize>().max(1);
        let position = first_cell.min + egui::vec2(column as f32 * first_cell.width(), 0.0);
        let clip = painter.clip_rect();
        let cursor_rect = Rect::from_min_size(
            position,
            egui::vec2(columns as f32 * first_cell.width(), first_cell.height()),
        )
        .intersect(clip);
        if !cursor_rect.is_positive() {
            return false;
        }
        ui.output_mut(|output| {
            output.ime = Some(egui::output::IMEOutput {
                rect: clip,
                cursor_rect,
            });
        });
        if let Some(value) = self.preedit.as_ref().filter(|s| !s.is_empty()) {
            let galley = painter.layout_no_wrap(value.clone(), font.clone(), ink);
            let bounds = Rect::from_min_size(position, galley.size());
            painter.rect_filled(bounds, 0.0, ui.visuals().panel_fill);
            painter.galley(position, galley, ink);
            painter.line_segment([bounds.left_bottom(), bounds.right_bottom()], (1.0, ink));
        } else {
            painter.rect_filled(cursor_rect, 0.0, ink);
            if glyph != " " {
                let paper = ui.visuals().panel_fill;
                let galley = painter.layout_no_wrap(glyph.to_owned(), font.clone(), paper);
                painter
                    .with_clip_rect(cursor_rect)
                    .galley(position, galley, paper);
            }
        }
        true
    }
}

fn is_comment_shortcut(key: Key, modifiers: egui::Modifiers) -> bool {
    // egui 已按键盘布局解析斜杠；部分布局输入该字符本身就需要 Shift。
    key == Key::Slash && modifiers.command && !modifiers.alt
}
