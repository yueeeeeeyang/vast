mod dialog;
mod divider_click;
mod document_view;
mod edit_cursor;
mod editor;
mod file_actions;
mod find;
mod folder_tree;
mod fonts;
mod grid;
mod image_decode;
mod json;
mod markdown;
mod media_preview;
mod navigation;
mod notifications;
mod scrollbar;
mod split;
mod status;
mod submenu;
mod terminal;
mod workspace;

use workspace::PaneCommand;
pub(crate) use workspace::Workspace;

use std::path::PathBuf;

use eframe::egui::{self, Align2, FontId, Key, Modifiers, Pos2, Rect, Vec2};
use vast::{Navigation, Session, TextEncoding};

use file_actions::OpenTarget;
use navigation::{JumpMark, JumpState, parse_jump};
use notifications::PaneNotifications;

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
    status: status::CaretStatus,
    show_line_numbers: bool,
    word_wrap: bool,
    find: Option<find::FindBar>,
    jump: JumpState,
    notifications: PaneNotifications,
    dimensions: (usize, usize),
    scroll: document_view::ScrollState,
}

impl Default for Reader {
    fn default() -> Self {
        Self {
            is_active: false,
            can_close_split: false,
            pane_command: None,
            documents: Default::default(),
            focus_editor_on_load: false,
            editor: Default::default(),
            json: Default::default(),
            markdown: Default::default(),
            files: Default::default(),
            copy_job: None,
            status: Default::default(),
            show_line_numbers: true,
            word_wrap: false,
            find: None,
            jump: Default::default(),
            notifications: Default::default(),
            dimensions: (0, 0),
            scroll: Default::default(),
        }
    }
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
            notifications: PaneNotifications {
                font_warning: fonts::install_fonts(ctx).err().map(|err| err.to_string()),
                ..Default::default()
            },
            ..Self::default()
        };
        if let Some(path) = initial_file {
            reader.open(ctx, path);
        }
        if reader.documents.source().is_none() && reader.documents.media().is_none() {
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
                self.notifications.message = Some(match self.notifications.message.take() {
                    Some(previous) => format!("{previous}\n{message}"),
                    None => message,
                });
            }
        }
    }

    /// 替换当前文件会话。工作线程只负责唤醒窗口，桌面状态始终由主线程更新。
    fn load_file(&mut self, ctx: &egui::Context, path: PathBuf, encoding: Option<TextEncoding>) {
        if encoding.is_none()
            && let Some(kind) = media_preview::MediaKind::for_path(&path)
        {
            match media_preview::MediaPreview::open(ctx, &path, kind) {
                Ok(preview) => {
                    self.reset_document(ctx);
                    self.documents.open_media(preview);
                    self.notifications.message = None;
                }
                Err(error) => {
                    self.notifications.message =
                        Some(format!("无法打开 {}：{error}", path.display()));
                }
            }
            return;
        }
        self.load_text_file(ctx, path, encoding);
    }

    fn load_text_file(
        &mut self,
        ctx: &egui::Context,
        path: PathBuf,
        encoding: Option<TextEncoding>,
    ) {
        let repaint = ctx.clone();
        match Session::open_with_encoding(path.clone(), encoding, move || repaint.request_repaint())
        {
            Ok(mut session) => {
                if encoding.is_some()
                    && let Some(previous) = self.documents.display()
                    && previous.path() == session.path()
                {
                    session.copy_highlight_settings(previous);
                }
                self.use_session(ctx, session, encoding.is_some());
                self.notifications.message = None;
            }
            Err(error) => {
                self.notifications.message = Some(format!("无法打开 {}：{error}", path.display()))
            }
        }
    }

    fn use_session(&mut self, ctx: &egui::Context, mut session: Session, focus_editor: bool) {
        self.reset_document(ctx);
        session.set_word_wrap(self.word_wrap);
        self.documents.open(session);
        self.focus_editor_on_load = focus_editor;
    }

    /// 先撤回旧文档的查找和读取，再交接新内容；编码副本仍由发起它的窗格负责。
    fn reset_document(&mut self, ctx: &egui::Context) {
        self.reset_viewport(ctx);
        self.focus_editor_on_load = false;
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
        self.close_jump(ctx);
        self.jump = JumpState::default();
        self.notifications.dismissed_error = None;
        self.notifications.waiting_since = None;
    }

    /// 将跳转目标和最新视口大小一起提交，保留尺寸变化前的提示和标记。
    fn navigate(&mut self, target: Navigation) {
        if let Some(session) = self.documents.display_mut() {
            let (rows, columns) = self.dimensions;
            self.jump.mark = match target {
                Navigation::Byte(offset) | Navigation::CenterByte(offset) => {
                    Some(JumpMark::Byte(offset))
                }
                Navigation::CenterLine(number) => Some(JumpMark::Line(number)),
                Navigation::Refresh => self.jump.mark,
                _ => None,
            };
            self.scroll.on_navigation(target);
            session.navigate(target, rows.max(1), columns.max(1));
            if target != Navigation::Refresh {
                self.jump.caret_pending = false;
                self.editor.reveal = false;
                self.notifications.message = None;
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
        if let Some(path) = self.documents.path().filter(|p| media_preview::is_svg(p)) {
            let viewing_image = self.documents.media().is_some();
            let label = if viewing_image {
                "查看 SVG 源码"
            } else {
                "预览 SVG 图片"
            };
            if ui.button(label).clicked() {
                let path = path.to_owned();
                ui.close();
                if viewing_image {
                    self.load_text_file(ui.ctx(), path, None);
                } else {
                    self.open(ui.ctx(), path);
                }
                return;
            }
            ui.separator();
        } else if self.is_json_file() {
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
                PaneCommand::OpenTerminal(OpenTarget::CurrentWindow) => {
                    self.request_terminal(ui.ctx())
                }
                other => self.pane_command = Some(other),
            }
        }
        if self.documents.media().is_some() {
            Self::theme_menu(ui);
            return;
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
        submenu::button(ui, "Theme", |ui| {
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
        self.jump.input.clear();
        self.jump.error = None;
        self.jump.is_open = true;
        ctx.memory_mut(|memory| memory.request_focus(egui::Id::new(JUMP_FIELD_ID)));
    }

    fn close_jump(&mut self, ctx: &egui::Context) {
        if !self.jump.is_open {
            return;
        }
        self.jump.is_open = false;
        self.jump.error = None;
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
        match self.jump.mark? {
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
                self.jump.mark = None;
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
                            &mut self.jump.input,
                        );
                        if input.changed() {
                            self.jump.error = None;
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
                if let Some(error) = self.jump.error {
                    ui.set_max_width(ui.min_size().x);
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                submitted
            });
        if response.should_close() {
            self.close_jump(ctx);
        } else if response.inner {
            match parse_jump(&self.jump.input, length) {
                Ok(target) => {
                    self.notifications.dismissed_error = None;
                    self.close_jump(ctx);
                    self.navigate(target);
                    self.jump.caret_pending = true;
                }
                Err(error) => {
                    self.jump.error = Some(error);
                    ctx.memory_mut(|memory| memory.request_focus(egui::Id::new(JUMP_FIELD_ID)));
                }
            }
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
                if std::mem::take(&mut self.jump.caret_pending)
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
        if let Some(media) = self.documents.media_mut() {
            media.poll();
            return;
        }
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
            self.notifications.message = Some(error.to_owned());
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
        if self.jump.is_open && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            self.close_jump(ctx);
        }
        if self.find.is_some() && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            self.close_find(ctx);
        }
        if self.is_active {
            self.find_bar(ctx, bounds);
        }
        if self.jump.is_open || self.files.has_dialog() {
            ui.disable();
        }
        if let Some(media) = self.documents.media_mut() {
            let bounds = ui.available_rect_before_wrap();
            let area = ui.interact(bounds, ui.id().with("媒体预览菜单"), egui::Sense::hover());
            media.show(ui);
            let open = ui.is_enabled()
                && ui.rect_contains_pointer(bounds)
                && ui.input(|i| i.pointer.button_clicked(egui::PointerButton::Secondary));
            egui::Popup::context_menu(&area)
                .open_memory(open.then_some(egui::SetOpenCommand::Bool(true)))
                .show(|ui| self.document_menu(ui));
        } else {
            self.document_panes(ui);
        }
        // 同一帧可能收到最后一次输入及保存或关窗操作，先交付正文输入，再固定要保存的版本。
        if save {
            self.save(ctx);
        }
        if let Some(path) = dropped {
            self.pane_command = Some(PaneCommand::OpenPath(path));
        } else if open {
            self.pane_command = Some(PaneCommand::OpenFile(OpenTarget::CurrentWindow));
        }
        self.poll_file_tasks(ctx);
        self.show_notifications(ctx, bounds, pane_id);
        if self.jump.is_open
            && let Some(length) = length
        {
            self.jump_dialog(ctx, length, bounds);
        }
        if let Some(session) = self.documents.display()
            && let Err(error) = self.editor.poll_clipboard(ctx, session)
        {
            self.notifications.message = Some(error.to_string());
            ctx.request_repaint();
        }
    }
}

#[cfg(test)]
mod tests;
