//! Markdown 的两种预览布局共享同一个文档会话，源码编辑仍由原编辑器处理。
mod render;

use super::Reader;
use eframe::egui::{self, Rect, Sense, Ui, UiBuilder};

const MIN_PANE_WIDTH: f32 = 120.0;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Mode {
    #[default]
    Source,
    Reading,
    Split,
}

#[derive(Default)]
pub(super) struct MarkdownView {
    pub(super) mode: Mode,
    source_fraction: Option<f32>,
    divider_grab_offset: f32,
    renderer: render::MarkdownRenderer,
    source: vast::MarkdownSource<render::PreparedDocument>,
}

impl MarkdownView {
    /// 以两栏可用宽度保存比例，缩放窗口时仍保留阅读空间。分隔线单独命中，避免与源码滑块争抢拖动。
    fn divider_rect(&mut self, ui: &Ui, bounds: Rect, id: egui::Id) -> Rect {
        let radius = ui
            .style()
            .interaction
            .resize_grab_radius_side
            .min(bounds.width() / 2.0);
        let available = bounds.width() - 2.0 * radius;
        let minimum = MIN_PANE_WIDTH.min(available / 2.0);
        let limit = |width: f32| width.clamp(minimum, available - minimum);
        let mut source_width = limit(available * self.source_fraction.unwrap_or(0.5));
        let primary = egui::PointerButton::Primary;
        if ui.is_enabled()
            && let Some(handle) = ui.ctx().read_response(id)
            && (handle.dragged_by(primary) || handle.drag_stopped_by(primary))
            && let Some(pointer) = handle.interact_pointer_pos()
            && available > 2.0 * minimum
        {
            if handle.drag_started()
                && let Some(origin) = ui.input(|i| i.pointer.press_origin())
            {
                self.divider_grab_offset = origin.x - handle.rect.center().x;
            }
            // 按下和移动可能在同一帧到达，先让两栏在原边界处理按下事件，避免误选正文。
            if !ui.input(|i| i.pointer.primary_pressed()) {
                source_width = limit(pointer.x - self.divider_grab_offset - bounds.left() - radius);
                self.source_fraction = Some(source_width / available);
            }
        }
        let left = bounds.left() + source_width;
        Rect::from_x_y_ranges(left..=left + 2.0 * radius, bounds.y_range())
    }

    /// 后台读取期间继续呈现上一份完整预览；首次加载和读取失败均在预览栏中反馈。
    fn show(&mut self, ui: &mut Ui, session: &vast::Session) {
        match self.source.update(session, render::PreparedDocument::new) {
            Ok(Some((revision, document))) => self.renderer.show(ui, document, revision),
            Ok(None) => {
                ui.spinner();
            }
            Err(message) => {
                ui.colored_label(ui.visuals().error_fg_color, message);
            }
        }
    }
}

impl Reader {
    /// 再次点击选中的模式返回源码。切换布局保留同一文档的修改和撤销历史。
    pub(super) fn markdown_menu(&mut self, ui: &mut Ui) {
        for (mode, title) in [
            (Mode::Reading, "Reading Mode"),
            (Mode::Split, "Split Editor"),
        ] {
            let mut selected = self.markdown.mode == mode;
            if ui.checkbox(&mut selected, title).changed() {
                if selected {
                    self.markdown.mode = mode;
                } else {
                    self.markdown = MarkdownView {
                        source_fraction: self.markdown.source_fraction,
                        ..Default::default()
                    };
                }
                self.editor.suspend_input();
                self.editor.cancel_clipboard_read();
                self.close_find(ui.ctx());
                self.close_jump(ui.ctx());
                self.dragging_vertical = false;
                self.focus_editor_on_load = self.markdown.mode != Mode::Reading;
                ui.close();
                ui.ctx().request_repaint();
            }
        }
    }

    /// 两栏分别裁剪和滚动；先处理左侧输入，使右侧取到本帧最新的版本。
    pub(super) fn document_panes(&mut self, ui: &mut Ui) {
        let bounds = ui.available_rect_before_wrap();
        match self.markdown.mode {
            Mode::Source => self.document(ui),
            Mode::Reading => self.markdown_preview(ui, bounds),
            Mode::Split => {
                let id = ui.id().with("Markdown 分隔线");
                let divider = self.markdown.divider_rect(ui, bounds, id);
                let left = bounds.with_max_x(divider.left());
                let right = bounds.with_min_x(divider.right());
                let mut source =
                    ui.new_child(UiBuilder::new().id_salt("Markdown 源码").max_rect(left));
                source.shrink_clip_rect(left);
                if ui.rect_contains_pointer(right) && ui.input(|i| i.pointer.primary_pressed()) {
                    ui.memory_mut(|m| m.surrender_focus(source.id().with("正文")));
                }
                self.document(&mut source);
                if self.markdown.mode != Mode::Split {
                    return;
                }
                self.markdown_preview(ui, right);
                let handle = ui
                    .interact(divider, id, Sense::drag())
                    .on_hover_and_drag_cursor(egui::CursorIcon::ResizeHorizontal);
                let stroke = if handle.dragged() || handle.hovered() {
                    ui.style().interact(&handle).fg_stroke
                } else {
                    ui.visuals().widgets.noninteractive.bg_stroke
                };
                ui.painter()
                    .vline(divider.center().x, bounds.y_range(), stroke);
            }
        }
    }

    /// 预览使用整篇文档，菜单覆盖正文、链接、图片及文末留白。
    fn markdown_preview(&mut self, ui: &mut Ui, bounds: Rect) {
        let Some(session) = &self.session else { return };
        let mut preview = ui.new_child(
            UiBuilder::new()
                .id_salt(("Markdown 预览", session.path()))
                .max_rect(bounds),
        );
        preview.shrink_clip_rect(bounds);
        let area = preview.interact(bounds, preview.id().with("菜单"), Sense::hover());
        self.markdown.show(&mut preview, session);
        let open = preview.is_enabled()
            && preview.rect_contains_pointer(bounds)
            && preview.input(|i| i.pointer.button_clicked(egui::PointerButton::Secondary));
        egui::Popup::context_menu(&area)
            .open_memory(open.then_some(egui::SetOpenCommand::Bool(true)))
            .show(|ui| self.document_menu(ui));
    }
}
