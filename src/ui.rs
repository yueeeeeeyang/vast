mod dialog;
mod document_view;
mod edit_cursor;
mod editor;
mod file_actions;
mod find;
mod fonts;
mod grid;
mod json;
mod markdown;
mod navigation;
mod scrollbar;
mod split;
mod status;
mod terminal;
mod workspace;

use workspace::PaneCommand;
pub(crate) use workspace::Workspace;

use std::{path::PathBuf, time::Duration};

use eframe::egui::{self, Align2, FontId, Key, Modifiers, Pos2, Rect, Vec2};
use vast::{Navigation, Session, TextEncoding};

use file_actions::OpenTarget;
use navigation::parse_jump;

const FONT_SIZE: f32 = 14.0;
const STATUS_BAR_HEIGHT: f32 = 24.0;
const ROW_PADDING: f32 = 4.0;
const GUTTER_LEFT_PADDING: f32 = 3.0;
const GUTTER_BACKGROUND_TINT: f32 = 0.06;
const FULL_WIDTH_GUTTER_DIGITS: u32 = 6;
const EXTRA_GUTTER_DIGIT_WIDTH: f32 = 0.75;
const RAIL_WIDTH: f32 = 15.0;
const JUMP_FIELD_ID: &str = "跳转目标";

/// 按下位置以窗格左上边界为起点，排除右下边界；已开始的拖动可以越过边缘。
fn pane_accepts_press(ui: &egui::Ui, pos: Pos2) -> bool {
    ui.clip_rect().contains(pos)
        && pos.x < ui.clip_rect().right()
        && pos.y < ui.clip_rect().bottom()
        && ui.ctx().layer_id_at(pos) == Some(ui.layer_id())
}

/// 正文与状态栏共用字形和字号，使中英文在两处的视觉大小一致。
fn editor_font() -> FontId {
    FontId::monospace(FONT_SIZE)
}

/// 保存确认框的强调色随编辑区主题切换。
fn ink_color(dark: bool) -> egui::Color32 {
    if dark {
        egui::Color32::from_rgb(207, 220, 211)
    } else {
        egui::Color32::from_rgb(45, 79, 77)
    }
}

#[derive(Default)]
pub struct Reader {
    is_active: bool,
    can_close_split: bool,
    pane_command: Option<PaneCommand>,
    documents: json::DocumentSessions,
    focus_editor_on_load: bool,
    editor: editor::Editor,
    json: json::JsonView,
    markdown: markdown::MarkdownView,
    files: file_actions::FileActions,
    copy_job: Option<vast::TranscodeTask>,
    copy_status: Option<String>,
    status: status::CaretStatus,
    show_line_numbers: bool,
    word_wrap: bool,
    find: Option<find::FindBar>,
    jump_input: String,
    jump_open: bool,
    jump_error: Option<&'static str>,
    notice: Option<String>,
    font_notice: Option<String>,
    dismissed_error: Option<String>,
    waiting_since: Option<f64>,
    dimensions: (usize, usize),
    scroll: document_view::ScrollState,
    jump_mark: Option<JumpMark>,
    jump_caret_pending: bool,
}

/// 行号跳转只在精确行号就绪后显示标记，避免把估算行号作为查找起点。
#[derive(Clone, Copy)]
enum JumpMark {
    Byte(u64),
    Line(u64),
}

impl Reader {
    /// 同步编辑区与原生窗口外观，选择 System 时将标题栏交由系统管理。
    fn apply_theme(ctx: &egui::Context, preference: egui::ThemePreference) {
        let native = match preference {
            egui::ThemePreference::Light => egui::SystemTheme::Light,
            egui::ThemePreference::Dark => egui::SystemTheme::Dark,
            egui::ThemePreference::System => egui::SystemTheme::SystemDefault,
        };
        ctx.set_theme(preference);
        ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(native));
    }

    /// 初始化字体与编辑区，直接启动时创建未命名文档，带路径时打开指定文件。
    fn new(ctx: &egui::Context, initial_file: Option<PathBuf>) -> Self {
        let mut reader = Self {
            font_notice: fonts::install_fonts(ctx).err().map(|err| err.to_string()),
            ..Self::default()
        };
        if let Some(path) = initial_file {
            reader.open(ctx, path);
        }
        if reader.documents.source().is_none() {
            reader.start_untitled(ctx);
        }
        reader
    }

    /// 未命名文档直接取得输入焦点，首次按键可以写入第一行。
    fn start_untitled(&mut self, ctx: &egui::Context) {
        let repaint = ctx.clone();
        match Session::untitled(move || repaint.request_repaint()) {
            Ok(session) => {
                self.use_session(ctx, session, true);
                self.editor.active = true;
                self.editor.cursor.place(0, false);
            }
            Err(error) => {
                let message = format!("无法创建未命名文档：{error}");
                self.notice = Some(match self.notice.take() {
                    Some(previous) => format!("{previous}\n{message}"),
                    None => message,
                });
            }
        }
    }

    /// 替换当前文件会话。工作线程只负责唤醒窗口，桌面状态始终由主线程更新。
    fn load_file(&mut self, ctx: &egui::Context, path: PathBuf, encoding: Option<TextEncoding>) {
        let repaint = ctx.clone();
        match Session::open_with_encoding(path.clone(), encoding, move || repaint.request_repaint())
        {
            Ok(session) => {
                self.use_session(ctx, session, encoding.is_some());
                self.notice = None;
            }
            Err(error) => self.notice = Some(format!("Could not open {}: {error}", path.display())),
        }
    }

    fn use_session(&mut self, ctx: &egui::Context, mut session: Session, focus_editor: bool) {
        self.reset_viewport(ctx);
        session.set_word_wrap(self.word_wrap);
        self.documents.open(session);
        self.focus_editor_on_load = focus_editor;
        self.editor = editor::Editor::default();
        self.json = json::JsonView::default();
        self.markdown = markdown::MarkdownView::default();
        self.files = file_actions::FileActions::default();
    }

    /// 视图切换后，选区读取、查找、定位和滚动余量都应对应新视图的字节坐标。
    fn reset_viewport(&mut self, ctx: &egui::Context) {
        self.close_find(ctx);
        self.editor.suspend_input();
        self.editor.cancel_clipboard_read();
        self.status = status::CaretStatus::default();
        self.dimensions = (0, 0);
        self.scroll = Default::default();
        self.jump_mark = None;
        self.jump_caret_pending = false;
        self.jump_input.clear();
        self.close_jump(ctx);
        self.dismissed_error = None;
        self.waiting_since = None;
    }

    /// 将跳转目标和最新视口大小一起提交，保留尺寸变化前的提示和标记。
    fn navigate(&mut self, target: Navigation) {
        if let Some(session) = self.documents.display_mut() {
            let (rows, columns) = self.dimensions;
            self.jump_mark = match target {
                Navigation::Byte(offset) | Navigation::CenterByte(offset) => {
                    Some(JumpMark::Byte(offset))
                }
                Navigation::CenterLine(number) => Some(JumpMark::Line(number)),
                Navigation::Refresh => self.jump_mark,
                _ => None,
            };
            self.scroll.on_navigation(target);
            session.navigate(target, rows.max(1), columns.max(1));
            if target != Navigation::Refresh {
                self.jump_caret_pending = false;
                self.editor.reveal = false;
                self.notice = None;
            }
        }
    }

    /// 将滚轮和按键增量约束到可见行的列范围，预读行不能把正文卷出视口。
    fn scroll_columns(&mut self, delta: i32, maximum: u64) {
        let Some(view) = self.documents.display().and_then(Session::view) else {
            return;
        };
        let current = self
            .scroll
            .requested_column
            .unwrap_or(view.horizontal_offset);
        let target = current.saturating_add_signed(i64::from(delta)).min(maximum);
        if target != current {
            self.navigate(Navigation::HorizontalTo(target));
        }
    }

    /// 正文右键菜单只在用户请求时出现，打开后沿用与快捷键相同的入口。
    fn document_menu(&mut self, ui: &mut egui::Ui) {
        workspace::scroll_menu(ui, |ui| self.document_menu_items(ui));
    }

    fn document_menu_items(&mut self, ui: &mut egui::Ui) {
        if self.is_json_file() {
            self.json_menu(ui);
            ui.separator();
        } else if self.documents.display().is_some_and(Session::is_markdown) {
            self.markdown_menu(ui);
            ui.separator();
        }
        let source_visible = self.markdown.mode != markdown::Mode::Reading;
        let can_navigate =
            source_visible && self.documents.display().and_then(Session::length).is_some();
        if let Some(command) = workspace::window_menu(ui, self.can_close_split) {
            match command {
                PaneCommand::OpenTerminal => self.request_terminal(ui.ctx()),
                PaneCommand::OpenFile(target) => self.choose_file(ui.ctx(), target),
                other => self.pane_command = Some(other),
            }
        }
        let can_save =
            self.documents.source().is_some_and(Session::is_editable) && self.document_needs_save();
        if ui
            .add_enabled(can_save, egui::Button::new("Save"))
            .clicked()
        {
            ui.close();
            self.save(ui.ctx());
        }
        if ui
            .add_enabled(self.can_save_as(), egui::Button::new("Save As…"))
            .clicked()
        {
            ui.close();
            self.save_as(ui.ctx());
        }
        if ui
            .add_enabled(can_navigate, egui::Button::new("Find…"))
            .clicked()
        {
            ui.close();
            self.open_find(ui.ctx());
        }
        if ui
            .add_enabled(can_navigate, egui::Button::new("Go to…"))
            .clicked()
        {
            ui.close();
            self.open_jump(ui.ctx());
        }
        ui.add_enabled_ui(source_visible, |ui| {
            if ui.checkbox(&mut self.word_wrap, "Word Wrap").changed() {
                if let Some(session) = self.documents.display_mut() {
                    session.set_word_wrap(self.word_wrap);
                }
                self.scroll = Default::default();
                ui.close();
            }
            if ui
                .checkbox(&mut self.show_line_numbers, "Show Line Numbers")
                .changed()
            {
                ui.close();
            }
            if let Some(session) = self
                .documents
                .display_mut()
                .filter(|session| session.supports_highlighting())
            {
                let mut enabled = session.is_highlight_enabled();
                if ui.checkbox(&mut enabled, "Syntax Highlighting").changed() {
                    session.set_highlight_enabled(enabled);
                    ui.close();
                }
            }
        });
        self.encoding_menu(ui);
        Self::theme_menu(ui);
    }

    fn theme_menu(ui: &mut egui::Ui) {
        ui.menu_button("Theme", |ui| {
            use egui::ThemePreference::{Dark, Light, System};
            let current = ui.ctx().options(|options| options.theme_preference);
            for (label, preference) in [("Light", Light), ("Dark", Dark), ("System", System)] {
                if ui.radio(current == preference, label).clicked() {
                    Self::apply_theme(ui.ctx(), preference);
                    egui::Popup::close_all(ui.ctx());
                    ui.close();
                }
            }
        });
        ui.separator();
        ui.weak(concat!("Vast v", env!("CARGO_PKG_VERSION")));
    }

    /// 新的跳转从空输入开始，并将键盘焦点移出正文。
    fn open_jump(&mut self, ctx: &egui::Context) {
        self.editor.blur();
        self.close_find(ctx);
        self.jump_input.clear();
        self.jump_error = None;
        self.jump_open = true;
        ctx.memory_mut(|memory| memory.request_focus(egui::Id::new(JUMP_FIELD_ID)));
    }

    fn close_jump(&mut self, ctx: &egui::Context) {
        if !self.jump_open {
            return;
        }
        self.jump_open = false;
        self.jump_error = None;
        ctx.memory_mut(|memory| memory.surrender_focus(egui::Id::new(JUMP_FIELD_ID)));
    }

    /// 查找和跳转共用正文的导航入口，一次只保留一个键盘输入框。
    fn open_find(&mut self, ctx: &egui::Context) {
        self.close_jump(ctx);
        let find = self.find.get_or_insert_with(|| {
            let mut find = find::FindBar::default();
            if self.editor.active
                && let Some(session) = self.documents.display()
            {
                find.read_selection(session, self.editor.cursor.selection());
            }
            find
        });
        self.editor.blur();
        find.focus(ctx);
    }

    /// 撤回在途读取，同时清除当前文件的命中和输入焦点。
    fn close_find(&mut self, ctx: &egui::Context) {
        if self.find.take().is_some() {
            find::FindBar::surrender_focus(ctx);
            if let Some(session) = self.documents.display_mut() {
                session.cancel_search();
            }
        }
    }

    /// 返回当前已展示的命中字节区间，供可见行按文档映射绘制。
    fn find_match(&self) -> Option<&std::ops::Range<u64>> {
        self.find.as_ref()?.hit.as_ref()
    }

    /// 根据已确认的顶行行号，把跳转标记解析为逻辑字节，供定位绘制和后续搜索复用。
    fn marked_byte(&self) -> Option<u64> {
        match self.jump_mark? {
            JumpMark::Byte(offset) => Some(offset),
            JumpMark::Line(number) => {
                let view = self.documents.display()?.view()?;
                let offset = usize::try_from(number.checked_sub(view.first_line_number?)?).ok()?;
                let (first, rest) = view.rows.split_first()?;
                std::iter::once(first)
                    .chain(rest.iter().filter(|row| !row.is_wrap_continuation()))
                    .nth(offset)
                    .map(|row| row.start)
            }
        }
    }

    /// 从显式定位点或正文左上角开始查找，后台结果每次只触发一次定位。
    fn find_bar(&mut self, ctx: &egui::Context, bounds: Rect) {
        let marked_byte = self.marked_byte();
        let (Some(find), Some(session)) = (&mut self.find, self.documents.display_mut()) else {
            return;
        };
        let start = marked_byte.unwrap_or_else(|| {
            session
                .view()
                .and_then(|view| view.rows.first().map(|row| row.start))
                .unwrap_or(0)
        });
        match find.show(ctx, session, start, bounds) {
            find::Action::Close => self.close_find(ctx),
            find::Action::Reveal(offset) => {
                self.navigate(Navigation::CenterByte(offset));
                self.jump_mark = None;
                ctx.request_repaint();
            }
            find::Action::None => {}
        }
    }

    /// 正文暂时失焦时仍保留已经放置的光标。首次输入沿用当前视口的初始位置。
    fn caret_byte(&self) -> u64 {
        if self.editor.cursor.positioned {
            self.editor.cursor.head
        } else {
            self.marked_byte()
                .or_else(|| self.documents.display()?.view().map(|view| view.anchor))
                .unwrap_or(0)
        }
    }

    /// 透明模态背景拦截正文输入；取消或成功提交后，把焦点交还给正文。
    fn jump_dialog(&mut self, ctx: &egui::Context, length: u64, bounds: Rect) {
        let id = egui::Id::new("跳转浮层");
        let response = egui::Modal::new(id)
            .area(egui::Modal::default_area(id).constrain_to(bounds).anchor(
                Align2::RIGHT_TOP,
                Vec2::new(-dialog::NAVIGATION_RIGHT_INSET, 10.0),
            ))
            .backdrop_color(egui::Color32::TRANSPARENT)
            .frame(egui::Frame::popup(&ctx.style()))
            .show(ctx, |ui| {
                egui::containers::menu::menu_style(ui.style_mut());
                let submitted = ui
                    .horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = ui.spacing().icon_spacing;
                        let input = dialog::jump_field(
                            ui,
                            egui::Id::new(JUMP_FIELD_ID),
                            &mut self.jump_input,
                        );
                        if input.changed() {
                            self.jump_error = None;
                        }
                        let enter = input.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                        // 浮层首次测量时控件暂时不可见，待文本框注册后再确认焦点。
                        if !enter && ui.memory(|memory| memory.focused().is_none()) {
                            input.request_focus();
                        }
                        let go = egui::Button::new("Go").min_size(egui::vec2(
                            ui.spacing().interact_size.x,
                            input.rect.height(),
                        ));
                        let response = ui.add(go).on_hover_cursor(egui::CursorIcon::PointingHand);
                        response.clicked() || enter
                    })
                    .inner;
                if let Some(error) = self.jump_error {
                    ui.set_max_width(ui.min_size().x);
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                submitted
            });
        if response.should_close() {
            self.close_jump(ctx);
        } else if response.inner {
            match parse_jump(&self.jump_input, length) {
                Ok(target) => {
                    self.dismissed_error = None;
                    self.close_jump(ctx);
                    self.navigate(target);
                    self.jump_caret_pending = true;
                }
                Err(error) => {
                    self.jump_error = Some(error);
                    ctx.memory_mut(|memory| memory.request_focus(egui::Id::new(JUMP_FIELD_ID)));
                }
            }
        }
    }

    /// 提示浮于正文之上。快速滚动不闪烁加载提示，较慢的定位可以看到索引进度。
    fn notifications(&mut self, ctx: &egui::Context, bounds: Rect, pane_id: split::PaneId) {
        const WAIT_DELAY: f64 = 0.25;
        const EDGE_INSET: f32 = 12.0;
        let highlight_error = self.documents.display().and_then(Session::highlight_error);
        let session_error = self.documents.display().and_then(Session::error);
        let message = session_error.or(highlight_error.as_deref());
        if message.is_none() {
            self.dismissed_error = None;
        }
        let error = message.filter(|&text| Some(text) != self.dismissed_error.as_deref());
        let selection_pending = self.editor.selection_pending();
        let copying = self.editor.clipboard_read_pending();
        let waiting = if (selection_pending
            || copying
            || self.documents.display().is_some_and(Session::is_loading))
            && session_error.is_none()
        {
            let now = ctx.input(|input| input.time);
            let remaining = WAIT_DELAY - (now - *self.waiting_since.get_or_insert(now));
            if remaining > 0.0 {
                ctx.request_repaint_after(Duration::from_secs_f64(remaining));
            }
            remaining <= 0.0
        } else {
            self.waiting_since = None;
            false
        };
        let has_notice = self.notice.is_some()
            || error.is_some()
            || self.font_notice.is_some()
            || self.copy_status.is_some();
        if !has_notice && !waiting {
            return;
        }
        let id = egui::Id::new(("临时提示", pane_id));
        let previous_rect = ctx.memory(|memory| memory.area_rect(id));
        let popup = egui::Area::new(id)
            .constrain_to(bounds)
            .anchor(Align2::RIGHT_BOTTOM, Vec2::new(-EDGE_INSET, -EDGE_INSET))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                let popup = egui::Frame::popup(ui.style());
                let width = bounds.width() - 2.0 * EDGE_INSET - popup.total_margin().sum().x;
                popup
                    .show(ui, |ui| {
                        ui.set_max_width(width.clamp(1.0, 480.0));
                        for message in [self.notice.as_deref(), error].into_iter().flatten() {
                            ui.colored_label(ui.visuals().error_fg_color, message);
                        }
                        if let Some(warning) = &self.font_notice {
                            ui.colored_label(ui.visuals().warn_fg_color, warning);
                        }
                        if let Some(status) = &self.copy_status {
                            ui.label(status);
                        }
                        if waiting && selection_pending {
                            ui.label("Resolving selection…");
                        } else if waiting && copying {
                            ui.label("Copying selection…");
                        } else if waiting && let Some(session) = self.documents.display() {
                            let progress = session.progress();
                            if let Some(length) = session.length().filter(|_| !progress.complete) {
                                let percent =
                                    100.0 * progress.scanned as f64 / length.max(1) as f64;
                                ui.label(format!("Locating… Line index {percent:.1}% complete"));
                            } else {
                                ui.label("Locating…");
                            }
                        }
                        has_notice && ui.small_button("Dismiss").clicked()
                    })
                    .inner
            });
        // Area 按上次尺寸贴右下角。短进度变成长错误时，在同一帧重新定位文字和关闭按钮。
        if previous_rect.is_some_and(|rect| rect.size() != popup.response.rect.size()) {
            ctx.request_discard("通知尺寸变化，重新定位右下角");
        }
        if popup.inner {
            self.dismissed_error = message.map(str::to_owned);
            self.font_notice = None;
            self.notice = None;
            self.copy_status = None;
        }
    }

    /// 根据纵条按压状态接收结果；最新目标交付后结束横向请求的累加。
    fn poll_viewport(&mut self, preview: bool) {
        if let Some(session) = self.documents.display_mut() {
            if preview {
                session.poll_drag_preview();
            } else {
                session.poll();
            }
            if !session.is_loading() {
                self.scroll.requested_column = None;
                if std::mem::take(&mut self.jump_caret_pending)
                    && !self.editor.active
                    && session.error().is_none()
                    && let Some(byte) = self.marked_byte()
                {
                    // 显式跳转收到精确位置后只移动一次，随后滚动时保留此光标。
                    self.editor.cursor.place(byte, false);
                }
            }
        }
    }

    /// 先接收后台视口和打开结果，让本帧的窗格与共享状态栏使用相同的文档尺寸。
    fn poll_document(&mut self, ctx: &egui::Context) {
        if !self.scroll.dragging_vertical || ctx.input(|i| i.pointer.primary_pressed()) {
            self.scroll.dragging_vertical = false;
            self.poll_viewport(false);
        }
        if !self.documents.is_formatted_json()
            && let Some(error) = self
                .documents
                .source()
                .filter(|session| session.path().is_some() && session.length().is_none())
                .and_then(Session::error)
        {
            self.notice = Some(error.to_owned());
            self.documents.close();
            self.start_untitled(ctx);
        }
    }

    /// 每帧合并文件输入和后台结果，确保同一帧只绘制当前文件。
    fn show_pane(&mut self, ctx: &egui::Context, ui: &mut egui::Ui, pane_id: split::PaneId) {
        let bounds = ui.max_rect();
        if self.is_active
            && ctx.input(|input| {
                input
                    .events
                    .iter()
                    .any(|event| matches!(event, egui::Event::Copy | egui::Event::Cut))
            })
        {
            self.editor.cancel_clipboard_read();
        }
        let accepts_shortcuts = self.is_active && ui.is_enabled() && !self.files.has_dialog();
        let dropped = if accepts_shortcuts {
            ctx.input(|i| {
                i.raw
                    .dropped_files
                    .iter()
                    .find_map(|file| file.path.clone())
            })
        } else {
            None
        };
        let open =
            accepts_shortcuts && ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::O));
        let save =
            accepts_shortcuts && ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::S));
        let length = self.documents.display().and_then(Session::length);
        let source_navigation =
            accepts_shortcuts && length.is_some() && self.markdown.mode != markdown::Mode::Reading;
        if source_navigation && ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::G)) {
            self.open_jump(ctx);
        }
        if source_navigation && ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::F)) {
            self.open_find(ctx);
        }
        if self.jump_open && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            self.close_jump(ctx);
        }
        if self.find.is_some() && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            self.close_find(ctx);
        }
        if self.is_active {
            self.find_bar(ctx, bounds);
        }
        if self.jump_open || self.files.has_dialog() {
            ui.disable();
        }
        self.document_panes(ui);
        // 同一帧可能收到最后一次输入及保存或关窗操作，先交付正文输入，再固定要保存的版本。
        if save {
            self.save(ctx);
        }
        if let Some(path) = dropped {
            self.open(ctx, path);
        } else if open {
            self.choose_file(ctx, OpenTarget::CurrentWindow);
        }
        self.poll_file_tasks(ctx);
        self.notifications(ctx, bounds, pane_id);
        if self.jump_open
            && let Some(length) = length
        {
            self.jump_dialog(ctx, length, bounds);
        }
        if let Some(session) = self.documents.display()
            && let Err(error) = self.editor.poll_clipboard(ctx, session)
        {
            self.notice = Some(error.to_string());
            ctx.request_repaint();
        }
    }
}

#[cfg(test)]
mod tests;
