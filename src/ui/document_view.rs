mod layout;
pub(super) mod paint;

use eframe::egui::{self, Sense, Vec2};
use vast::{Navigation, Session};

use super::navigation::{keyboard_navigation, scroll_steps};
use super::{Reader, editor, markdown, scrollbar};
use layout::DocumentLayout;

#[derive(Default)]
pub(super) struct ScrollState {
    pub(super) wheel_remainder: Vec2,
    pub(super) displayed_inset: f32,
    pub(super) dragging_vertical: bool,
    // 后台交付下一帧之前，连续横滚仍从最近一次请求的列继续累加。
    pub(super) requested_column: Option<u64>,
    // 后台可以预读下一行；横条仅随用户实际见过的行宽扩展。
    pub(super) widest_visible_line: u64,
}

impl ScrollState {
    /// 行列导航会改变已显示的原点，只清理该命令实际移动的轴。
    pub(super) fn on_navigation(&mut self, target: Navigation) {
        match target {
            Navigation::Byte(_)
            | Navigation::Line(_)
            | Navigation::CenterByte(_)
            | Navigation::CenterLine(_) => {
                self.wheel_remainder = Vec2::ZERO;
                self.displayed_inset = 0.0;
                self.requested_column = None;
            }
            Navigation::ScrollToByte(_) | Navigation::ScrollToLine(_) => {
                self.wheel_remainder.y = 0.0;
                self.displayed_inset = 0.0;
            }
            Navigation::HorizontalTo(column) => {
                self.requested_column = Some(column);
            }
            _ => {}
        }
    }

    fn horizontal_max(
        &mut self,
        session: &Session,
        visible_rows: usize,
        columns: usize,
        word_wrap: bool,
    ) -> u64 {
        // 按住纵条时冻结横轴的比例尺。松手后才将刚看到的更宽内容纳入行程。
        if !word_wrap
            && !self.dragging_vertical
            && let Some(view) = session.view()
        {
            let visible_width = view
                .rows
                .iter()
                .take(visible_rows)
                .map(|row| row.width_columns)
                .max()
                .unwrap_or(0);
            self.widest_visible_line = self.widest_visible_line.max(visible_width);
        }
        if word_wrap {
            0
        } else {
            self.widest_visible_line.saturating_sub(columns as u64)
        }
    }

    /// 滚轮与拖选共用像素余量；抵达边界时舍弃朝视口外的累积量。
    fn wheel_steps(
        &mut self,
        delta: Vec2,
        layout: &DocumentLayout,
        anchor: u64,
        at_last_row: bool,
        horizontal_max: u64,
    ) -> (i32, i32) {
        let mut vertical = scroll_steps(&mut self.wheel_remainder.y, delta.y, layout.row_height);
        // 视口顶部保存当前行已划出的正像素数，向上划过行首时要先取回前一行。
        if self.wheel_remainder.y < 0.0 {
            self.wheel_remainder.y += layout.row_height;
            vertical = vertical.saturating_sub(1);
        }
        if (anchor == 0 && vertical < 0) || (at_last_row && delta.y < 0.0) {
            self.wheel_remainder.y = 0.0;
            vertical = 0;
        }
        let horizontal = if horizontal_max > 0 {
            scroll_steps(&mut self.wheel_remainder.x, delta.x, layout.cell)
        } else {
            self.wheel_remainder.x = 0.0;
            0
        };
        (vertical, horizontal)
    }
}

impl Reader {
    /// 绘制局部视口与命中高亮，滚动滑块叠在正文之上。
    pub(super) fn document(&mut self, ui: &mut egui::Ui) {
        let Some(session) = self
            .documents
            .display()
            .filter(|session| session.view().is_some() || session.error().is_none())
        else {
            self.scroll.dragging_vertical = false;
            ui.allocate_response(ui.available_size(), Sense::click())
                .context_menu(|ui| self.document_menu(ui));
            return;
        };
        let length = session.length();
        let editor_id = ui.id().with("正文");
        // 正文首次接收键盘时，egui 的焦点锁要下一帧才生效；这一帧的 Tab 也应交给缩进。
        if self.is_active
            && ui.is_enabled()
            && self.find.is_none()
            && session.is_editable()
            && ui.input(|input| input.key_pressed(egui::Key::Tab))
            && !egui::Popup::is_any_open(ui.ctx())
        {
            ui.memory_mut(|memory| {
                if memory.focused().is_none_or(|id| id == editor_id) {
                    memory.move_focus(egui::FocusDirection::None);
                }
            });
        }
        let (layout, viewport) = DocumentLayout::allocate(ui, session, self.show_line_numbers);
        let editor_hovered = scrollbar::pane_hovered(ui, layout.bounds);
        let anchor = session.view().map_or(0, |view| view.anchor);
        let at_last_row = session
            .view()
            .is_some_and(|view| view.rows.len() == 1 && !view.rows[0].continues_right);
        if !session.is_loading() {
            if at_last_row {
                self.scroll.wheel_remainder.y = 0.0;
            }
            self.scroll.displayed_inset = self.scroll.wheel_remainder.y.min(layout.row_height);
        }
        let row_capacity = layout.row_capacity();
        let rows = row_capacity.ceil() as usize + 1;
        let columns = layout.columns();
        if self.dimensions != (rows, columns) {
            self.dimensions = (rows, columns);
            self.navigate(Navigation::Refresh);
        }

        let Some(session) = self.documents.display() else {
            return;
        };
        let pane = ui.interact(layout.text_rect, editor_id, Sense::click_and_drag());
        let [horizontal_track, vertical_track] = scrollbar::tracks(layout.text_rect);
        let position = scrollbar::VerticalPosition::for_viewport(
            session,
            row_capacity,
            self.scroll.displayed_inset / layout.row_height,
        );
        let (vertical_target, vertical_held, vertical_thumb) =
            scrollbar::vertical_bar(ui, vertical_track, position, editor_hovered);
        if let Some(target) = vertical_target {
            self.navigate(target);
        }
        if self.scroll.dragging_vertical {
            // 反向或松手的最终坐标须先入队，否则本帧仍可能显示刚越过的新目标。
            self.poll_viewport(vertical_held);
        }
        self.scroll.dragging_vertical = vertical_held;
        let visible_rows = layout.visible_rows(self.scroll.displayed_inset);
        if let Some(session) = self.documents.display_mut() {
            session.request_highlight(visible_rows);
        }
        let Some(session) = self.documents.display() else {
            return;
        };
        let current_view = session.view().is_some();
        if self.is_active
            && self.focus_editor_on_load
            && self.find.is_none()
            && (session.view().is_some() || session.path().is_none())
        {
            pane.request_focus();
            self.focus_editor_on_load = false;
        }
        // 行号只展示元数据，点击时保留原有的正文焦点和输入法位置。
        if let Some(gutter) = layout.gutter
            && pane.lost_focus()
            && viewport.contains_pointer()
            && ui.input(|input| {
                input
                    .pointer
                    .interact_pos()
                    .is_some_and(|pos| gutter.rect.contains(pos))
                    && (input.pointer.any_pressed() || input.pointer.any_released())
            })
        {
            pane.request_focus();
        }
        let horizontal_offset = session.view().map_or(0, |view| view.horizontal_offset);
        let horizontal_max =
            self.scroll
                .horizontal_max(session, visible_rows, columns, self.word_wrap);
        let (dragged_column, horizontal_thumb) = scrollbar::horizontal_bar(
            ui,
            horizontal_track,
            horizontal_offset,
            horizontal_max,
            columns,
            editor_hovered,
            vertical_thumb.as_ref(),
        );
        // 两个滑块在右下角相交时，纵向滑块最后绘制，也优先接收交叠处的按压。
        let thumbs = [horizontal_thumb, vertical_thumb];
        let selection_enabled = ui.is_enabled() && self.find.is_none();
        let editable = session.is_editable();
        let drag_scroll = if selection_enabled {
            match self.editor.pointer(
                ui,
                &pane,
                session,
                editor::TextArea {
                    rect: layout.text_rect,
                    cell: layout.cell,
                    row_height: layout.row_height,
                    inset: self.scroll.displayed_inset,
                    horizontal_max,
                    thumb_rects: thumbs
                        .each_ref()
                        .map(|thumb| thumb.as_ref().map(|t| t.hit_rect)),
                },
            ) {
                Ok(scroll) => scroll,
                Err(error) => {
                    self.notifications.message = Some(error.to_string());
                    Vec2::ZERO
                }
            }
        } else {
            Vec2::ZERO
        };
        let selecting_text = selection_enabled && self.editor.active;
        let editing = selecting_text && editable;
        if current_view {
            self.editor.painted_cursor = self.editor.cursor.clone();
        }
        // 键盘输入可能在本帧末尾发布新版本。状态栏跟随已绘制的光标，保留旧正文时也保留其行列。
        if self.is_active && (current_view || session.view_for_paint().is_none()) {
            self.status.update(session, self.caret_byte());
        }
        let feedback = self.paint_document_rows(
            ui,
            &layout,
            session,
            visible_rows,
            selecting_text,
            editing && pane.has_focus(),
        );
        for thumb in thumbs.into_iter().flatten() {
            thumb.paint(ui);
        }
        // 窗口变宽时，可见内容需要的最大偏移可能缩小。
        let clamp_column =
            !self.word_wrap && !session.is_loading() && horizontal_offset > horizontal_max;

        if feedback.move_find_bar
            && let Some(find) = &mut self.find
        {
            find.avoid_covering(ui.ctx());
        }
        if !ui.is_enabled() {
            return;
        }
        if editing && self.editor.reveal && !session.is_loading() {
            self.editor.reveal = false;
            if !feedback.caret_visible && pane.has_focus() {
                self.navigate(Navigation::CenterByte(self.editor.cursor.head));
                self.jump.mark = None;
            }
        }
        if let Some(column) = dragged_column {
            self.scroll.wheel_remainder.x = 0.0;
            self.navigate(Navigation::HorizontalTo(column));
        } else if clamp_column && !vertical_held && vertical_target.is_none() {
            self.scroll.wheel_remainder.x = 0.0;
            self.navigate(Navigation::HorizontalTo(horizontal_max));
        }
        if pane.clicked() || vertical_target.is_some() || dragged_column.is_some() {
            pane.request_focus();
        }
        // 拖选越界仍需滚动。复用滚轮的像素余量，跨过整行时才请求新视口。
        let wheel = if viewport.contains_pointer() {
            ui.input(|i| i.raw_scroll_delta)
        } else {
            Vec2::ZERO
        };
        let delta = wheel - drag_scroll;
        if delta != Vec2::ZERO {
            let (vertical, horizontal) =
                self.scroll
                    .wheel_steps(delta, &layout, anchor, at_last_row, horizontal_max);
            if vertical != 0 {
                self.navigate(Navigation::Rows(vertical));
            }
            if horizontal != 0 {
                self.scroll_columns(horizontal, horizontal_max);
            }
            if delta.y != 0.0 {
                ui.ctx().request_repaint();
            }
        }
        self.handle_document_keyboard(ui, &pane, visible_rows, length, horizontal_max);
        pane.context_menu(|ui| self.document_menu(ui));
    }

    /// 先交付编辑，再把仍未被消耗的导航键交给文档。分栏预览保留自己的键盘焦点。
    fn handle_document_keyboard(
        &mut self,
        ui: &mut egui::Ui,
        pane: &egui::Response,
        visible_rows: usize,
        length: Option<u64>,
        horizontal_max: u64,
    ) {
        if !self.is_active || (self.markdown.mode == markdown::Mode::Split && !pane.has_focus()) {
            return;
        }
        if self.find.is_none() {
            let initial = self.caret_byte();
            if let Some(session) = self.documents.display_mut() {
                let revision = session.revision();
                let input = self.editor.keyboard(ui, pane, session, initial);
                if revision != session.revision() {
                    self.jump.mark = None;
                    self.notifications.message = None;
                    self.scroll.requested_column = None;
                    self.scroll.widest_visible_line = 0;
                }
                if let Err(error) = input {
                    self.notifications.message = Some(error.to_string());
                }
                if self.editor.reveal {
                    ui.ctx().request_repaint();
                }
            }
        }
        if (!ui.ctx().wants_keyboard_input() || pane.has_focus())
            && let Some(target) = keyboard_navigation(ui.ctx(), visible_rows, length)
        {
            match target {
                Navigation::Horizontal(delta) => self.scroll_columns(delta, horizontal_max),
                _ => self.navigate(target),
            }
        }
    }
}
