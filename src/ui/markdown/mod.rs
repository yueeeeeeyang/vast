//! Markdown 的两种预览布局共享同一个文档会话，源码编辑仍由原编辑器处理。
mod remote;
mod render;

use super::{Reader, divider_click::DividerClicks};
use eframe::egui::{self, Rect, Sense, Ui, UiBuilder, emath::GuiRounding};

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
    divider_clicks: DividerClicks,
    renderer: render::MarkdownRenderer,
    remote: remote::RemoteImages,
    anchor_search: Option<vast::MarkdownPageSearch<String>>,
}

impl MarkdownView {
    /// 另存改变了相对链接的基准目录；仍为 Markdown 时保留阅读位置与分栏宽度。
    pub(super) fn refresh_path(&mut self, is_markdown: bool) {
        self.anchor_search = None;
        self.remote = Default::default();
        if is_markdown {
            self.renderer.clear_pages();
        } else {
            self.mode = Mode::Source;
            self.renderer = Default::default();
        }
    }

    /// 两栏共用一条边界。拖动热区从边界向预览侧展开，源码滑块可以占满左栏。
    fn divider_rect(&mut self, ui: &Ui, bounds: Rect, id: egui::Id) -> Rect {
        let available = bounds.width();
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
                self.divider_grab_offset = origin.x - handle.rect.left();
            }
            // 按下和移动可能在同一帧到达，先让两栏在原边界处理按下事件，避免误选正文。
            if !ui.input(|i| i.pointer.primary_pressed()) {
                source_width = limit(pointer.x - self.divider_grab_offset - bounds.left());
                self.source_fraction = Some(source_width / available);
            }
        }
        // 比例换回坐标后对齐物理像素，保证下一帧仍能按住刚刚绘制的那条线。
        let x = (bounds.left() + source_width).round_to_pixels(ui.pixels_per_point());
        let end = (x + 2.0 * ui.style().interaction.resize_grab_radius_side).min(bounds.right());
        Rect::from_x_y_ranges(x..=end, bounds.y_range())
    }

    /// 两种布局共享同一读取窗口，离开预览时随视图释放。
    fn show(&mut self, ui: &mut Ui, session: &vast::Session) -> Option<String> {
        if self
            .anchor_search
            .as_ref()
            .is_some_and(|search| search.revision() != session.revision())
        {
            self.anchor_search = None;
        }
        if self.anchor_search.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("正在查找文档锚点…");
                if ui.button("取消").clicked() {
                    self.anchor_search = None;
                }
            });
        }
        // 先受理本帧点击，再领取后台结果，防止早先的查找覆盖最新的跳转。
        if let Some(action) = self.renderer.show(ui, session, &self.remote) {
            self.anchor_search = None;
            ui.ctx().request_repaint();
            match action {
                render::AnchorAction::Local(fragment) => self.renderer.go_to_anchor(0, fragment),
                render::AnchorAction::Find(fragment) => {
                    match render::find_anchor(session, &fragment) {
                        Ok(task) => self.anchor_search = Some(task),
                        Err(error) => return Some(format!("无法开始查找 Markdown 锚点：{error}")),
                    }
                }
            }
        } else if let Some(result) = self.anchor_search.as_ref().and_then(|search| search.poll()) {
            self.anchor_search = None;
            ui.ctx().request_repaint();
            match result {
                Ok(Some((page, fragment))) => self.renderer.go_to_anchor(page, fragment),
                Ok(None) => return Some("文档中没有找到此 Markdown 锚点。".into()),
                Err(error) => return Some(format!("无法定位 Markdown 锚点：{error}")),
            }
        }
        None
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
                    self.markdown.mode = Mode::Source;
                    self.markdown.anchor_search = None;
                    self.markdown.remote.clear();
                    self.markdown.renderer = Default::default();
                }
                self.editor.suspend_input();
                self.editor.cancel_clipboard_read();
                self.close_find(ui.ctx());
                self.close_jump(ui.ctx());
                self.scroll.dragging_vertical = false;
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
                let mut grip = self.markdown.divider_rect(ui, bounds, id);
                let x = grip.left();
                let left = bounds.with_max_x(x);
                let right = bounds.with_min_x(x);
                let mut source =
                    ui.new_child(UiBuilder::new().id_salt("Markdown 源码").max_rect(left));
                source.shrink_clip_rect(left);
                let editor_id = source.id().with("正文");
                let editor_focused = ui.memory(|memory| memory.has_focus(editor_id));
                if ui.rect_contains_pointer(right)
                    && !ui.rect_contains_pointer(grip)
                    && ui.input(|i| i.pointer.primary_pressed())
                {
                    // 从相邻文档直接点击预览时，不能再把焦点交给刚激活窗格中的源码。
                    self.focus_editor_on_load = false;
                    ui.memory_mut(|m| m.surrender_focus(editor_id));
                }
                self.document(&mut source);
                if self.markdown.mode != Mode::Split {
                    return;
                }
                self.markdown_preview(ui, right);
                // 横向滑块滑到预览左下角时，由滑块独占交叠的按压位置。
                if let Some(thumb) = self.markdown.renderer.horizontal_thumb
                    && grip.intersects(thumb)
                {
                    grip.max.y = thumb.top().next_down();
                }
                let handle = ui
                    .interact(grip, id, Sense::click_and_drag())
                    .on_hover_and_drag_cursor(egui::CursorIcon::ResizeHorizontal);
                if editor_focused && (handle.is_pointer_button_down_on() || handle.clicked()) {
                    ui.memory_mut(|memory| memory.request_focus(editor_id));
                }
                // 先按点击时的栏宽处理输入，再重排，避免同帧的按压落到移动后的正文或预览。
                if self.markdown.divider_clicks.double_clicked(&handle)
                    && self.markdown.source_fraction.take().is_some()
                {
                    ui.ctx().request_discard("Markdown 双栏恢复等宽");
                    ui.ctx().request_repaint();
                }
                let stroke = if handle.dragged() || handle.hovered() {
                    ui.style().interact(&handle).fg_stroke
                } else {
                    ui.visuals().widgets.noninteractive.bg_stroke
                };
                ui.painter().vline(x, bounds.y_range(), stroke);
            }
        }
    }

    /// 阅读和分栏均按需读取，菜单覆盖正文、链接、图片及文末留白。
    fn markdown_preview(&mut self, ui: &mut Ui, bounds: Rect) {
        let Some(session) = self.documents.display() else {
            return;
        };
        let mut preview = ui.new_child(
            UiBuilder::new()
                .id_salt(("Markdown 预览", session.path()))
                .max_rect(bounds),
        );
        preview.shrink_clip_rect(bounds);
        let area = preview.interact(bounds, preview.id().with("菜单"), Sense::hover());
        if let Some(notice) = self.markdown.show(&mut preview, session) {
            self.notifications.message = Some(notice);
        }
        let open = preview.is_enabled()
            && preview.rect_contains_pointer(bounds)
            && preview.input(|i| i.pointer.button_clicked(egui::PointerButton::Secondary));
        egui::Popup::context_menu(&area)
            .open_memory(open.then_some(egui::SetOpenCommand::Bool(true)))
            .show(|ui| self.document_menu(ui));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    #[test]
    fn activating_a_markdown_pane_from_its_preview_keeps_typing_out_of_the_source() {
        let ctx = egui::Context::default();
        let mut reader = Reader::default();
        reader.start_untitled(&ctx);
        reader.is_active = true;
        reader.markdown.mode = Mode::Split;
        let frame = |reader: &mut Reader, events| {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(640.0, 300.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| reader.document_panes(ui));
                },
            );
        };
        frame(&mut reader, vec![]);
        reader.focus_editor_on_load = true;
        let pos = egui::pos2(480.0, 80.0);
        frame(
            &mut reader,
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        frame(&mut reader, vec![egui::Event::Text("文本".into())]);
        assert_eq!(reader.documents.display().unwrap().length(), Some(0));
    }

    #[test]
    fn local_anchor_click_cancels_an_older_document_search() {
        for fragment in ["#", "#local"] {
            let mut session = vast::Session::untitled(|| {}).unwrap();
            session
                .replace(0..0, &format!("[Go]({fragment})\n\n# Local"))
                .unwrap();
            let (release, blocked) = mpsc::channel();
            let search = vast::MarkdownPageSearch::start(&session, move |_, _| {
                blocked
                    .recv_timeout(Duration::from_secs(5))
                    .map_err(std::io::Error::other)?;
                Ok(Some("obsolete".to_owned()))
            })
            .unwrap();
            let mut view = MarkdownView {
                anchor_search: Some(search),
                ..Default::default()
            };
            let ctx = egui::Context::default();
            let mut frame = |events| {
                ctx.run(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(500.0, 300.0),
                        )),
                        events,
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            assert_eq!(view.show(ui, &session), None);
                        });
                    },
                )
            };
            let limit = Instant::now() + Duration::from_secs(5);
            let pos = loop {
                if let Some(pos) = frame(vec![]).shapes.into_iter().find_map(|item| {
                    if let egui::Shape::Text(text) = item.shape
                        && text.galley.text() == "Go"
                    {
                        Some(text.visual_bounding_rect().center())
                    } else {
                        None
                    }
                }) {
                    break pos;
                }
                assert!(Instant::now() < limit, "没有显示待点击的锚点");
                std::thread::yield_now();
            };
            for pressed in [true, false] {
                frame(vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ]);
            }
            assert!(
                view.anchor_search.is_none(),
                "点击 {fragment} 后仍保留了旧导航"
            );
            drop(release);
        }
    }
}
