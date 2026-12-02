mod dialog;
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
mod workspace;

use workspace::PaneCommand;
pub(crate) use workspace::Workspace;

use std::{path::PathBuf, time::Duration};

use eframe::egui::{self, Align2, FontId, Key, Modifiers, Pos2, Rect, Sense, Vec2};
use vast::{Navigation, Row, Session, TextEncoding, WindowOffset};

use file_actions::OpenTarget;
use navigation::{parse_jump, scroll_steps};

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
    session: Option<Session>,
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
    wheel_remainder: Vec2,
    displayed_inset: f32,
    dragging_vertical: bool,
    jump_mark: Option<JumpMark>,
    jump_caret_pending: bool,
    // 后台交付下一帧之前，连续横滚仍从最近一次请求的列继续累加。
    requested_column: Option<u64>,
    // 后台可以预读下一行；横条仅随用户实际见过的行宽扩展。
    widest_visible_line: u64,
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
        if reader.session.is_none() {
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
        self.session = Some(session);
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
        self.widest_visible_line = 0;
        self.wheel_remainder = Vec2::ZERO;
        self.displayed_inset = 0.0;
        self.dragging_vertical = false;
        self.jump_mark = None;
        self.jump_caret_pending = false;
        self.requested_column = None;
        self.jump_input.clear();
        self.close_jump(ctx);
        self.dismissed_error = None;
        self.waiting_since = None;
    }

    /// 将跳转目标和最新视口大小一起提交，保留尺寸变化前的提示和标记。
    fn navigate(&mut self, target: Navigation) {
        if let Some(session) = &mut self.session {
            let (rows, columns) = self.dimensions;
            self.jump_mark = match target {
                Navigation::Byte(offset) | Navigation::CenterByte(offset) => {
                    Some(JumpMark::Byte(offset))
                }
                Navigation::CenterLine(number) => Some(JumpMark::Line(number)),
                Navigation::Refresh => self.jump_mark,
                _ => None,
            };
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
        let Some(view) = self.session.as_ref().and_then(Session::view) else {
            return;
        };
        let current = self.requested_column.unwrap_or(view.horizontal_offset);
        let target = current.saturating_add_signed(i64::from(delta)).min(maximum);
        if target != current {
            self.navigate(Navigation::HorizontalTo(target));
        }
    }

    /// 正文右键菜单只在用户请求时出现，打开后沿用与快捷键相同的入口。
    fn document_menu(&mut self, ui: &mut egui::Ui) {
        // 小窗口也要能滚动到菜单底部，预留弹层自身的上下边距。
        let height = ui.ctx().content_rect().height()
            - egui::Frame::popup(ui.style()).total_margin().sum().y;
        egui::ScrollArea::vertical()
            .max_height(height.max(0.0))
            .show(ui, |ui| self.document_menu_items(ui));
    }

    fn document_menu_items(&mut self, ui: &mut egui::Ui) {
        if self.is_json_file() {
            self.json_menu(ui);
            ui.separator();
        } else if self.session.as_ref().is_some_and(Session::is_markdown) {
            self.markdown_menu(ui);
            ui.separator();
        }
        let source_visible = self.markdown.mode != markdown::Mode::Reading;
        let can_navigate =
            source_visible && self.session.as_ref().and_then(Session::length).is_some();
        ui.menu_button("Open File", |ui| {
            for (label, target) in [
                ("Current", OpenTarget::CurrentWindow),
                ("New Window", OpenTarget::NewWindow),
            ] {
                if ui.button(label).clicked() {
                    egui::Popup::close_all(ui.ctx());
                    ui.close();
                    self.choose_file(ui.ctx(), target);
                }
            }
        });
        if ui.button("New Window").clicked() {
            ui.close();
            if let Err(error) = crate::window::open_new_window(ui.ctx(), None) {
                self.notice = Some(format!("无法打开新窗口：{error}"));
            }
        }
        ui.menu_button("Split", |ui| {
            use split::Direction::{Down, Left, Right, Up};
            for (label, direction) in [("Right", Right), ("Left", Left), ("Down", Down), ("Up", Up)]
            {
                if ui.button(label).clicked() {
                    self.pane_command = Some(PaneCommand::Split(direction));
                    egui::Popup::close_all(ui.ctx());
                    ui.close();
                }
            }
        });
        if ui
            .add_enabled(self.can_close_split, egui::Button::new("Close Split"))
            .clicked()
        {
            self.pane_command = Some(PaneCommand::Close);
            ui.close();
        }
        let can_save =
            self.source_session().is_some_and(Session::is_editable) && self.document_needs_save();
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
                if let Some(session) = &mut self.session {
                    session.set_word_wrap(self.word_wrap);
                }
                self.requested_column = None;
                self.widest_visible_line = 0;
                self.wheel_remainder = Vec2::ZERO;
                self.displayed_inset = 0.0;
                self.dragging_vertical = false;
                ui.close();
            }
            if ui
                .checkbox(&mut self.show_line_numbers, "Show Line Numbers")
                .changed()
            {
                ui.close();
            }
            if let Some(session) = self
                .session
                .as_mut()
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
                && let Some(session) = &self.session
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
            if let Some(session) = &mut self.session {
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
                let view = self.session.as_ref()?.view()?;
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
        let (Some(find), Some(session)) = (&mut self.find, &mut self.session) else {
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
                .or_else(|| self.session.as_ref()?.view().map(|view| view.anchor))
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
        let highlight_error = self.session.as_ref().and_then(Session::highlight_error);
        let session_error = self.session.as_ref().and_then(Session::error);
        let message = session_error.or(highlight_error.as_deref());
        if message.is_none() {
            self.dismissed_error = None;
        }
        let error = message.filter(|&text| Some(text) != self.dismissed_error.as_deref());
        let selection_pending = self.editor.selection_pending();
        let copying = self.editor.clipboard_read_pending();
        let waiting = if (selection_pending
            || copying
            || self.session.as_ref().is_some_and(Session::is_loading))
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
        let dismiss = egui::Area::new(egui::Id::new(("临时提示", pane_id)))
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
                        } else if waiting && let Some(session) = &self.session {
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
            })
            .inner;
        if dismiss {
            self.dismissed_error = message.map(str::to_owned);
            self.font_notice = None;
            self.notice = None;
            self.copy_status = None;
        }
    }

    /// 绘制局部视口与命中高亮，滚动滑块叠在正文之上。
    fn document(&mut self, ui: &mut egui::Ui) {
        let Some(session) = self
            .session
            .as_ref()
            .filter(|session| session.view().is_some() || session.error().is_none())
        else {
            self.dragging_vertical = false;
            ui.allocate_response(ui.available_size(), Sense::click())
                .context_menu(|ui| self.document_menu(ui));
            return;
        };
        let length = session.length();
        let font = editor_font();
        let (cell, font_height) =
            ui.fonts_mut(|fonts| (fonts.glyph_width(&font, '0'), fonts.row_height(&font)));
        let row_height = font_height.ceil() + ROW_PADDING;
        let (bounds, viewport) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
        let editor_hovered = scrollbar::pane_hovered(ui, bounds);
        let anchor = session.view().map_or(0, |view| view.anchor);
        let at_last_row = session
            .view()
            .is_some_and(|view| view.rows.len() == 1 && !view.rows[0].continues_right);
        if !session.is_loading() {
            if at_last_row {
                self.wheel_remainder.y = 0.0;
            }
            self.displayed_inset = self.wheel_remainder.y.min(row_height);
        }
        let gutter_layout = self.show_line_numbers.then(|| {
            let digits = session.line_number_digits().unwrap_or(1);
            // 大文件用字节数给行号位数定上界。高位预留得紧一些，首屏和末页共用同一栏宽。
            let full_digits = digits.min(FULL_WIDTH_GUTTER_DIGITS);
            let cells =
                full_digits as f32 + (digits - full_digits) as f32 * EXTRA_GUTTER_DIGIT_WIDTH;
            let number_right = bounds.left() + GUTTER_LEFT_PADDING + cells * cell;
            let edge = (number_right + cell / 2.0).min(bounds.right());
            let rect = Rect::from_min_max(bounds.min, Pos2::new(edge, bounds.bottom()));
            let visuals = ui.visuals();
            let fill = visuals
                .panel_fill
                .lerp_to_gamma(visuals.text_color(), GUTTER_BACKGROUND_TINT);
            ui.painter().rect_filled(rect, 0, fill);
            (rect, number_right, cells)
        });
        let text_rect =
            bounds.with_min_x(gutter_layout.map_or(bounds.left(), |(rect, _, _)| rect.right()));
        let row_capacity = (text_rect.height() / row_height).max(1.0);
        let rows = row_capacity.ceil() as usize + 1;
        let columns = (text_rect.width() / cell).floor().max(1.0) as usize;
        if self.dimensions != (rows, columns) {
            self.dimensions = (rows, columns);
            self.navigate(Navigation::Refresh);
        }

        let Some(session) = &self.session else {
            return;
        };
        let pane = ui.interact(text_rect, ui.id().with("正文"), Sense::click_and_drag());
        let [horizontal_track, vertical_track] = scrollbar::tracks(text_rect);
        let position = scrollbar::VerticalPosition::for_viewport(
            session,
            row_capacity,
            self.displayed_inset / row_height,
        );
        let (vertical_target, vertical_held, vertical_thumb) =
            scrollbar::vertical_bar(ui, vertical_track, position, editor_hovered);
        if let Some(target) = vertical_target {
            self.navigate(target);
        }
        if self.dragging_vertical {
            // 反向或松手的最终坐标须先入队，否则本帧仍可能显示刚越过的新目标。
            self.poll_viewport(vertical_held);
        }
        self.dragging_vertical = vertical_held;
        let visible_rows =
            ((text_rect.height() + self.displayed_inset) / row_height).ceil() as usize;
        if let Some(session) = &mut self.session {
            session.request_highlight(visible_rows);
        }
        let Some(session) = &self.session else { return };
        let current_view = session.view().is_some();
        let marked_byte = self.marked_byte().filter(|_| current_view);
        let mut move_find_bar = false;
        if self.is_active
            && self.focus_editor_on_load
            && self.find.is_none()
            && (session.view().is_some() || session.path().is_none())
        {
            pane.request_focus();
            self.focus_editor_on_load = false;
        }
        // 行号只展示元数据，点击时保留原有的正文焦点和输入法位置。
        if let Some((gutter_rect, _, _)) = gutter_layout
            && pane.lost_focus()
            && viewport.contains_pointer()
            && ui.input(|input| {
                input
                    .pointer
                    .interact_pos()
                    .is_some_and(|pos| gutter_rect.contains(pos))
                    && (input.pointer.any_pressed() || input.pointer.any_released())
            })
        {
            pane.request_focus();
        }
        let horizontal_offset = session.view().map_or(0, |view| view.horizontal_offset);
        // 按住纵条时冻结横轴的比例尺。松手后才将刚看到的更宽内容纳入行程。
        if !self.word_wrap
            && !vertical_held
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
        let horizontal_max = if self.word_wrap {
            0
        } else {
            self.widest_visible_line.saturating_sub(columns as u64)
        };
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
                    rect: text_rect,
                    cell,
                    row_height,
                    inset: self.displayed_inset,
                    horizontal_max,
                    thumb_rects: thumbs
                        .each_ref()
                        .map(|thumb| thumb.as_ref().map(|t| t.hit_rect)),
                },
            ) {
                Ok(scroll) => scroll,
                Err(error) => {
                    self.notice = Some(error.to_string());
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
        let selection = self.editor.painted_cursor.selection();
        let mut caret_visible = false;
        if let Some((view, highlights)) = session.view_for_paint() {
            let text_painter = ui.painter_at(text_rect);
            let find_rect = self
                .find_match()
                .and_then(|_| ui.memory(|memory| memory.area_rect(egui::Id::new(find::AREA_ID))));
            let rows = &view.rows[..visible_rows.min(view.rows.len())];
            if let Some((gutter_rect, gutter_right, gutter_cells)) = gutter_layout {
                let gutter_left = gutter_rect.left() + GUTTER_LEFT_PADDING;
                let gutter_painter = ui.painter_at(gutter_rect);
                let visuals = ui.visuals();
                let mut number_color = visuals.weak_text_color();
                if visuals.dark_mode {
                    number_color = number_color.lerp_to_gamma(visuals.text_color(), 0.5);
                }
                let (first_number, prefix, number_hint) =
                    match (view.first_line_number, view.estimated_first_line_number) {
                        (Some(exact), _) => (exact, "", None),
                        (None, Some(estimate)) => (
                            estimate,
                            "≈",
                            Some("Estimated line number. Updates when indexing reaches this line."),
                        ),
                        (None, None) => (
                            1,
                            "+",
                            Some("Line number within this view while the file is being indexed."),
                        ),
                    };
                let last_number = first_number
                    .saturating_add(view.logical_line_offset(rows.len().saturating_sub(1)));
                let label_digits = last_number.max(1).ilog10() + 1 + u32::from(!prefix.is_empty());
                // 仅在整页最长标签放不下时统一缩小行号，给估算标记和高位数字留足空间。
                let number_font =
                    FontId::monospace(font.size * (gutter_cells / label_digits as f32).min(1.0));
                let mut number = first_number;
                for (index, row) in rows.iter().enumerate() {
                    let y = text_rect.top() + index as f32 * row_height - self.displayed_inset;
                    if !row.is_wrap_continuation() {
                        if index != 0 {
                            number = number.saturating_add(1);
                        }
                        let number_rect = gutter_painter.text(
                            Pos2::new(gutter_right, y + font_height / 2.0),
                            Align2::RIGHT_CENTER,
                            number,
                            number_font.clone(),
                            number_color,
                        );
                        if !prefix.is_empty() {
                            gutter_painter.text(
                                number_rect.left_center(),
                                Align2::RIGHT_CENTER,
                                prefix,
                                number_font.clone(),
                                number_color,
                            );
                        }
                    }
                    let line_rect = Rect::from_min_max(
                        Pos2::new(bounds.left(), y),
                        Pos2::new(gutter_rect.right(), y + row_height),
                    );
                    let gutter = ui.interact(
                        line_rect.intersect(gutter_rect),
                        ui.id().with(("行号", index)),
                        Sense::hover(),
                    );
                    if !row.invalid.is_empty() {
                        gutter_painter.line_segment(
                            [
                                Pos2::new(gutter_left, y + font_height),
                                Pos2::new(gutter_right, y + font_height),
                            ],
                            (1.5, ui.visuals().warn_fg_color),
                        );
                        let mut ranges = row
                            .invalid
                            .iter()
                            .take(8)
                            .map(|range| format!("[{}, {})", range.start, range.end))
                            .collect::<Vec<_>>()
                            .join(", ");
                        if row.invalid.len() > 8 {
                            ranges.push('…');
                        }
                        gutter.on_hover_text(format!(
                            "Invalid {} sequences: {}. Byte ranges: {ranges}",
                            session
                                .file_format()
                                .map_or("text", |format| format.encoding.name()),
                            row.invalid.len()
                        ));
                    } else {
                        gutter.on_hover_ui(|ui| {
                            if let Some(hint) = number_hint {
                                ui.label(hint);
                            }
                            ui.label(format!("Starting at byte {}", row.start));
                        });
                    }
                }
            }
            for (index, row) in rows.iter().enumerate() {
                let y = text_rect.top() + index as f32 * row_height - self.displayed_inset;
                let origin = Pos2::new(text_rect.left() - row.leading_clip as f32 * cell, y);
                let mut marked_columns = None;
                if selecting_text
                    && !selection.is_empty()
                    && let Some((_, columns, highlight)) = match_bounds(
                        row,
                        &selection,
                        origin,
                        cell,
                        font_height,
                        view.horizontal_offset,
                    )
                {
                    marked_columns = Some(columns);
                    text_painter.rect_filled(highlight, 0.0, ui.visuals().selection.bg_fill);
                }
                if current_view
                    && let Some(hit) = self.find_match()
                    && let Some((covered, columns, highlight)) =
                        match_bounds(row, hit, origin, cell, font_height, view.horizontal_offset)
                {
                    let clip = text_painter.clip_rect();
                    let obscured =
                        find_rect.is_some_and(|popup| popup.intersects(highlight.intersect(clip)));
                    // 长命中的起点优先，避免两端各遮住一行时浮层来回移动。
                    if covered.start == hit.start && obscured && !session.is_loading() {
                        move_find_bar = true;
                    }
                    marked_columns = Some(columns);
                    text_painter.rect_filled(highlight, 0.0, ui.visuals().selection.bg_fill);
                }
                if let Some(offset) = marked_byte
                    && let Some(index) = target_character(
                        row,
                        view.rows.get(index + 1).map(|next| next.start),
                        offset,
                    )
                {
                    let column: usize = row
                        .text
                        .chars()
                        .take(index)
                        .map(vast::display_columns)
                        .sum();
                    let x = origin.x + column as f32 * cell;
                    text_painter.line_segment(
                        [Pos2::new(x, y), Pos2::new(x, y + font_height)],
                        (2.0, ui.visuals().selection.stroke.color),
                    );
                }
                let ink = grid::RowInk::new(row, &highlights, ui.visuals(), marked_columns);
                let painted_columns = ink.paint(&text_painter, origin, &font, cell);
                let preview_x = origin.x + painted_columns as f32 * cell;
                if let Some(glyph) = row.right_preview
                    && preview_x < text_rect.right()
                {
                    text_painter.text(
                        Pos2::new(preview_x, y),
                        Align2::LEFT_TOP,
                        glyph,
                        font.clone(),
                        ink.preview_color(),
                    );
                }
                if editing && pane.has_focus() {
                    let first_cell = Rect::from_min_size(origin, egui::vec2(cell, font_height));
                    caret_visible |= self.editor.paint_caret(
                        ui,
                        &text_painter,
                        row,
                        first_cell,
                        &font,
                        ink.plain,
                    );
                }
            }
        }
        for thumb in thumbs.into_iter().flatten() {
            thumb.paint(ui);
        }
        // 窗口变宽时，可见内容需要的最大偏移可能缩小。
        let clamp_column =
            !self.word_wrap && !session.is_loading() && horizontal_offset > horizontal_max;

        if move_find_bar && let Some(find) = &mut self.find {
            find.avoid_covering(ui.ctx());
        }
        if !ui.is_enabled() {
            return;
        }
        if editing && self.editor.reveal && !session.is_loading() {
            self.editor.reveal = false;
            if !caret_visible && pane.has_focus() {
                self.navigate(Navigation::CenterByte(self.editor.cursor.head));
                self.jump_mark = None;
            }
        }
        if let Some(column) = dragged_column {
            self.wheel_remainder.x = 0.0;
            self.navigate(Navigation::HorizontalTo(column));
        } else if clamp_column && !vertical_held && vertical_target.is_none() {
            self.wheel_remainder.x = 0.0;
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
            let mut vertical = scroll_steps(&mut self.wheel_remainder.y, delta.y, row_height);
            // 视口顶部保存当前行已划出的正像素数，向上划过行首时要先取回前一行。
            if self.wheel_remainder.y < 0.0 {
                self.wheel_remainder.y += row_height;
                vertical = vertical.saturating_sub(1);
            }
            if (anchor == 0 && vertical < 0) || (at_last_row && delta.y < 0.0) {
                self.wheel_remainder.y = 0.0;
                vertical = 0;
            }
            let horizontal = if horizontal_max > 0 {
                scroll_steps(&mut self.wheel_remainder.x, delta.x, cell)
            } else {
                self.wheel_remainder.x = 0.0;
                0
            };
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
        let source_focused =
            self.is_active && (self.markdown.mode != markdown::Mode::Split || pane.has_focus());
        if selection_enabled && source_focused {
            let initial = self.caret_byte();
            if let Some(session) = &mut self.session {
                let revision = session.revision();
                let input = self.editor.keyboard(ui, &pane, session, initial);
                if revision != session.revision() {
                    self.jump_mark = None;
                    self.notice = None;
                    self.requested_column = None;
                    self.widest_visible_line = 0;
                }
                if let Err(error) = input {
                    self.notice = Some(error.to_string());
                }
                if self.editor.reveal {
                    ui.ctx().request_repaint();
                }
            }
        }
        if source_focused
            && (!ui.ctx().wants_keyboard_input() || pane.has_focus())
            && let Some(target) = keyboard_navigation(ui.ctx(), visible_rows, length)
        {
            match target {
                Navigation::Horizontal(delta) => self.scroll_columns(delta, horizontal_max),
                _ => self.navigate(target),
            }
        }
        pane.context_menu(|ui| self.document_menu(ui));
    }

    /// 根据纵条按压状态接收结果；最新目标交付后结束横向请求的累加。
    fn poll_viewport(&mut self, preview: bool) {
        if let Some(session) = &mut self.session {
            if preview {
                session.poll_drag_preview();
            } else {
                session.poll();
            }
            if !session.is_loading() {
                self.requested_column = None;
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
        if !self.dragging_vertical || ctx.input(|i| i.pointer.primary_pressed()) {
            self.dragging_vertical = false;
            self.poll_viewport(false);
        }
        if self.json.source.is_none()
            && let Some(error) = self
                .session
                .as_ref()
                .filter(|session| session.path().is_some() && session.length().is_none())
                .and_then(Session::error)
        {
            self.notice = Some(error.to_owned());
            self.session = None;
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
        let length = self.session.as_ref().and_then(Session::length);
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
        if let Some(session) = &self.session
            && let Err(error) = self.editor.poll_clipboard(ctx, session)
        {
            self.notice = Some(error.to_string());
            ctx.request_repaint();
        }
    }
}

/// 非空匹配染色；零宽匹配在插入点绘制窄条，使空行与文件末尾也有可见反馈。
fn match_bounds(
    row: &Row,
    hit: &std::ops::Range<u64>,
    origin: Pos2,
    cell: f32,
    height: f32,
    horizontal: u64,
) -> Option<(std::ops::Range<u64>, std::ops::Range<usize>, Rect)> {
    let (covered, columns) = if hit.is_empty() {
        // 短行已被横向滚动完全移出时，空文本片段没有可见的插入点。
        if horizontal > row.width_columns {
            return None;
        }
        let at = hit.start;
        let end = row.document_offset(WindowOffset(row.text.len()))?.0;
        let column = if (row.start..=end).contains(&at) {
            let index = target_character(row, None, at)?;
            row.text
                .chars()
                .take(index)
                .map(vast::display_columns)
                .sum()
        } else {
            row.project_range(&(at..at.checked_add(1)?))?.1.start
        };
        (hit.clone(), column..column)
    } else {
        row.project_range(hit)?
    };
    let x = origin.x + columns.start as f32 * cell;
    let width = if hit.is_empty() {
        2.0
    } else {
        columns.len() as f32 * cell
    };
    Some((
        covered,
        columns,
        Rect::from_min_size(Pos2::new(x, origin.y), Vec2::new(width, height)),
    ))
}

/// 求精确跳转落在的显示字符。若给定字节位于多字节字符内部，则定位到该字符。
fn target_character(row: &Row, next_start: Option<u64>, target: u64) -> Option<usize> {
    let end = row.document_offset(WindowOffset(row.text.len()))?.0;
    if row.wraps_to_next() && target == end {
        return None;
    }
    let right_edge = if row.continues_right {
        end
    } else {
        next_start
            .and_then(|start| start.checked_sub(1))
            .unwrap_or(end)
    };
    if !(row.start..=right_edge).contains(&target) {
        return None;
    }
    Some(
        row.text
            .char_indices()
            .map(|(byte, _)| byte)
            .chain([row.text.len()])
            .enumerate()
            .filter_map(|(index, byte)| {
                row.document_offset(WindowOffset(byte))
                    .map(|position| (index, position.0))
            })
            .take_while(|&(_, offset)| offset <= target)
            .last()?
            .0,
    )
}

/// 快捷键均产生文档导航命令，翻页量随窗口可见行数变化。
fn keyboard_navigation(
    ctx: &egui::Context,
    rows: usize,
    length: Option<u64>,
) -> Option<Navigation> {
    let page = rows.clamp(1, i32::MAX as usize) as i32;
    ctx.input_mut(|i| {
        for (key, target) in [
            (Key::ArrowUp, Navigation::Rows(-1)),
            (Key::ArrowDown, Navigation::Rows(1)),
            (Key::PageUp, Navigation::Rows(-page)),
            (Key::PageDown, Navigation::Rows(page)),
            (Key::ArrowLeft, Navigation::Horizontal(-1)),
            (Key::ArrowRight, Navigation::Horizontal(1)),
            (Key::Home, Navigation::Byte(0)),
            (Key::End, Navigation::Byte(length?)),
        ] {
            if i.consume_key(Modifiers::NONE, key) {
                return Some(target);
            }
        }
        None
    })
}

#[cfg(test)]
mod tests {
    mod dialogs;
    mod editing;
    mod gutter;
    mod highlighting;
    mod java_benchmark;
    mod json_display;
    mod markdown_divider;
    mod markdown_modes;
    mod markdown_scrollbar;
    mod markdown_syntax;
    mod selection;
    mod source_scrollbar;
    mod splits;
    mod status_bar;
    mod utf16_benchmark;
    mod window_menu;
    mod word_wrap;
    use super::Workspace as Reader;
    use super::*;
    use std::{
        io::Write,
        thread,
        time::{Duration, Instant},
    };

    fn frame(ctx: &egui::Context, reader: &mut Reader, mut input: egui::RawInput) {
        input.screen_rect = Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(900.0, 600.0)));
        let output = ctx.run(input, |ctx| reader.show(ctx));
        std::hint::black_box(ctx.tessellate(output.shapes, output.pixels_per_point));
    }

    #[test]
    fn tiny_source_panes_keep_the_entire_available_clip() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), "x").unwrap();
        let ctx = egui::Context::default();
        let mut reader = Reader::new(&ctx, Some(file.path().into()));
        reader.show_line_numbers = false;
        ready(&ctx, &mut reader);
        for size in [Vec2::ZERO, egui::vec2(1.0, 8.0), egui::vec2(8.0, 1.0)] {
            let window = size + egui::vec2(0.0, STATUS_BAR_HEIGHT);
            let output = scroll_frame(&ctx, &mut reader, window, vec![]);
            let clip = output.shapes.iter().find_map(|item| match &item.shape {
                egui::Shape::Text(text) if text.galley.text() == "x" => Some(item.clip_rect),
                _ => None,
            });
            if size == Vec2::ZERO {
                assert!(clip.is_none_or(|clip| !clip.is_positive()));
            } else {
                assert_eq!(clip, Some(Rect::from_min_size(Pos2::ZERO, size)));
            }
        }
    }

    fn ready(ctx: &egui::Context, reader: &mut Reader) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            frame(ctx, reader, egui::RawInput::default());
            let session = reader.session.as_ref().unwrap();
            assert!(session.error().is_none(), "{:?}", session.error());
            if !session.is_loading() && session.view().is_some() {
                return;
            }
            assert!(Instant::now() < deadline, "等待读取视口超时");
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn key_event(key: Key, modifiers: Modifiers) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    /// 从正常绘图输出取得已绘制文字及中心点，验证浮层是否占据了正文空间。
    fn painted_text(ctx: &egui::Context, reader: &mut Reader) -> Vec<(String, Pos2)> {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(900.0, 600.0))),
            ..Default::default()
        };
        let output = ctx.run(input, |ctx| reader.show(ctx));
        output
            .shapes
            .into_iter()
            .filter_map(|shape| {
                if let egui::Shape::Text(text) = shape.shape {
                    Some((
                        text.galley.job.text.clone(),
                        text.pos + text.galley.size() / 2.0,
                    ))
                } else {
                    None
                }
            })
            .collect()
    }

    fn click(ctx: &egui::Context, reader: &mut Reader, pos: Pos2, button: egui::PointerButton) {
        for pressed in [true, false] {
            frame(
                ctx,
                reader,
                egui::RawInput {
                    events: vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button,
                            pressed,
                            modifiers: Modifiers::NONE,
                        },
                    ],
                    ..Default::default()
                },
            );
        }
    }

    fn drag_primary(ctx: &egui::Context, reader: &mut Reader, start: Pos2, end: Pos2) {
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        find_input(
            ctx,
            reader,
            vec![egui::Event::PointerMoved(start), button(start, true)],
        );
        find_input(ctx, reader, vec![egui::Event::PointerMoved(end)]);
        find_input(ctx, reader, vec![button(end, false)]);
    }

    fn find_input(ctx: &egui::Context, reader: &mut Reader, events: Vec<egui::Event>) {
        let mut input = egui::RawInput::default();
        for event in events {
            input.events.push(event.clone());
            if let egui::Event::Key {
                key,
                physical_key,
                modifiers,
                ..
            } = event
            {
                input.events.push(egui::Event::Key {
                    key,
                    physical_key,
                    pressed: false,
                    repeat: false,
                    modifiers,
                });
            }
        }
        frame(ctx, reader, input);
    }

    fn await_find(ctx: &egui::Context, reader: &mut Reader, expected: vast::SearchStatus) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            frame(ctx, reader, egui::RawInput::default());
            let session = reader.session.as_ref().unwrap();
            let status = session.search_status();
            let drawn = match &expected {
                vast::SearchStatus::Found(range) => reader.find_match() == Some(range),
                _ => true,
            };
            if drawn && !session.is_loading() && status == expected {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "等待 {expected:?} 超时，状态为 {status:?}，命中 {:?}",
                reader.find_match()
            );
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn find_next_starts_at_current_position_and_wraps_only_when_requested() {
        use vast::SearchStatus;
        let file = tempfile::NamedTempFile::new().unwrap();
        let contents = format!("河流\n中间\n河流\n{}", "其他\n".repeat(100));
        std::fs::write(file.path(), &contents).unwrap();
        let ctx = egui::Context::default();
        let mut reader = Reader::default();
        find_input(
            &ctx,
            &mut reader,
            vec![key_event(Key::F, Modifiers::COMMAND)],
        );
        assert!(reader.find.is_none());
        reader.open(&ctx, file.path().to_owned());
        ready(&ctx, &mut reader);
        let offset = contents.find("中间").unwrap() as u64;
        let second = contents.rfind("河流").unwrap() as u64;
        reader.navigate(Navigation::Byte(offset));
        ready(&ctx, &mut reader);
        assert_eq!(
            reader.session.as_ref().unwrap().view().unwrap().anchor,
            offset
        );
        find_input(
            &ctx,
            &mut reader,
            vec![key_event(Key::F, Modifiers::COMMAND)],
        );
        frame(
            &ctx,
            &mut reader,
            egui::RawInput {
                events: vec![
                    egui::Event::Text("河流".into()),
                    key_event(Key::Enter, Modifiers::NONE),
                ],
                ..Default::default()
            },
        );
        await_find(&ctx, &mut reader, SearchStatus::Found(second..second + 6));
        assert_eq!(
            reader.session.as_ref().unwrap().view().unwrap().anchor,
            0,
            "命中靠近文件开头，应显示首行及其下文"
        );
        // 首次回车仍按住时的键盘自动重复事件不能跳过当前命中。
        find_input(
            &ctx,
            &mut reader,
            vec![key_event(Key::Enter, Modifiers::NONE)],
        );
        assert_eq!(reader.find_match(), Some(&(second..second + 6)));
        assert_eq!(
            reader.session.as_ref().unwrap().search_status(),
            SearchStatus::Found(second..second + 6)
        );
        frame(&ctx, &mut reader, wheel_input(-220.0));
        ready(&ctx, &mut reader);
        let after_scroll = reader.session.as_ref().unwrap().view().unwrap().anchor;
        assert!(after_scroll > second, "搜索框打开时仍可滚动");
        find_input(
            &ctx,
            &mut reader,
            vec![key_event(Key::Enter, Modifiers::NONE)],
        );
        await_find(&ctx, &mut reader, SearchStatus::NotFound);
        let labels = painted_text(&ctx, &mut reader);
        assert!(
            labels
                .iter()
                .any(|(label, _)| label == "End of file. Press Enter to search from the start.")
        );
        assert_eq!(
            reader.session.as_ref().unwrap().view().unwrap().anchor,
            after_scroll
        );
        find_input(
            &ctx,
            &mut reader,
            vec![key_event(Key::Enter, Modifiers::NONE)],
        );
        await_find(&ctx, &mut reader, SearchStatus::Found(0..6));
        assert_eq!(reader.session.as_ref().unwrap().view().unwrap().anchor, 0);
        find_input(
            &ctx,
            &mut reader,
            vec![key_event(Key::Escape, Modifiers::NONE)],
        );
        assert!(reader.find.is_none());
        assert_eq!(
            reader.session.as_ref().unwrap().search_status(),
            SearchStatus::Idle
        );
    }

    #[test]
    fn find_centers_visible_and_distant_hits_without_moving_between_hits_on_one_line() {
        let mut contents = String::new();
        for line in 1..=150 {
            if line == 21 {
                contents.push_str("first HIT and another HIT\n");
            } else if line == 92 {
                contents.push_str(&"x".repeat(420));
                contents.push_str("HIT at the end\n");
            } else {
                contents.push_str("row\n");
            }
        }
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), &contents).unwrap();
        let ctx = egui::Context::default();
        let mut reader = Reader::default();
        reader.open(&ctx, file.path().to_owned());
        ready(&ctx, &mut reader);
        find_input(
            &ctx,
            &mut reader,
            vec![key_event(Key::F, Modifiers::COMMAND)],
        );
        find_input(&ctx, &mut reader, vec![egui::Event::Text("HIT".into())]);
        let mut first_anchor = None;
        for (index, (offset, needle)) in contents.match_indices("HIT").enumerate() {
            if index > 0 {
                find_input(
                    &ctx,
                    &mut reader,
                    vec![key_event(Key::Enter, Modifiers::NONE)],
                );
            }
            await_find(
                &ctx,
                &mut reader,
                vast::SearchStatus::Found(offset as u64..(offset + needle.len()) as u64),
            );
            let output = scroll_frame(&ctx, &mut reader, egui::vec2(900.0, 600.0), Vec::new());
            let (highlight, clip) = output
                .shapes
                .iter()
                .find_map(|item| {
                    if let egui::Shape::Rect(rect) = &item.shape
                        && rect.fill == ctx.style().visuals.selection.bg_fill
                        && item.clip_rect.height() > 500.0
                    {
                        return Some((rect.rect, item.clip_rect));
                    }
                    None
                })
                .expect("正文中应已绘制命中");
            assert!(
                (highlight.center().y - clip.center().y).abs() < FONT_SIZE + ROW_PADDING,
                "命中应位于正文中央的一行以内 {highlight:?} {clip:?}"
            );
            assert!(
                clip.contains(highlight.center()),
                "长行的命中应已横向滚入视口"
            );
            let view = reader.session.as_ref().unwrap().view().unwrap();
            if index == 0 {
                first_anchor = Some(view.anchor);
            } else if index == 1 {
                assert_eq!(
                    Some(view.anchor),
                    first_anchor,
                    "同一行的连续命中应保持位置"
                );
            }
        }
        let centered_anchor = reader.session.as_ref().unwrap().view().unwrap().anchor;
        frame(&ctx, &mut reader, wheel_input(-150.0));
        ready(&ctx, &mut reader);
        let manual_anchor = reader.session.as_ref().unwrap().view().unwrap().anchor;
        assert_ne!(manual_anchor, centered_anchor);
        for _ in 0..4 {
            frame(&ctx, &mut reader, egui::RawInput::default());
        }
        assert_eq!(
            reader.session.as_ref().unwrap().view().unwrap().anchor,
            manual_anchor,
            "手动滚动后应保留所选位置"
        );
    }

    #[test]
    fn editing_a_query_discards_a_ready_result_before_it_can_navigate() {
        use vast::SearchStatus;
        let file = tempfile::NamedTempFile::new().unwrap();
        let contents = format!("{}目标", "只有一行\n".repeat(150));
        std::fs::write(file.path(), &contents).unwrap();
        let ctx = egui::Context::default();
        let mut reader = Reader::default();
        reader.open(&ctx, file.path().to_owned());
        ready(&ctx, &mut reader);
        find_input(
            &ctx,
            &mut reader,
            vec![key_event(Key::F, Modifiers::COMMAND)],
        );
        find_input(&ctx, &mut reader, vec![egui::Event::Text("目标".into())]);
        assert_eq!(
            reader.session.as_ref().unwrap().search_status(),
            SearchStatus::Idle
        );
        // 刻意让后台完成而不推进 UI 帧，精确重现用户改词时旧命中已就绪的时序。
        let session = reader.session.as_mut().unwrap();
        session
            .start_search("目标", 0, vast::SearchOptions::default())
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !matches!(session.search_status(), SearchStatus::Found(_)) {
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        find_input(&ctx, &mut reader, vec![egui::Event::Text("甲".into())]);
        await_find(&ctx, &mut reader, SearchStatus::Idle);
        assert!(reader.find_match().is_none());
        assert_eq!(reader.session.as_ref().unwrap().view().unwrap().anchor, 0);
        find_input(
            &ctx,
            &mut reader,
            vec![key_event(Key::Enter, Modifiers::NONE)],
        );
        await_find(&ctx, &mut reader, SearchStatus::NotFound);
        assert!(
            painted_text(&ctx, &mut reader)
                .iter()
                .any(|(label, _)| label == "No matches")
        );
        await_counter(&ctx, &mut reader, "0 / 0");
        let replacement = tempfile::NamedTempFile::new().unwrap();
        reader.open(&ctx, replacement.path().to_owned());
        ready(&ctx, &mut reader);
        assert!(reader.find.is_none());
        assert_eq!(
            reader.session.as_ref().unwrap().search_status(),
            SearchStatus::Idle
        );
    }

    /// 同一批中后台可先交付命中再交付计数，等到真正显示的数字就绪。
    fn await_counter(ctx: &egui::Context, reader: &mut Reader, counter: &str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !painted_text(ctx, reader)
            .iter()
            .any(|(label, _)| label == counter)
        {
            assert!(Instant::now() < deadline, "查找框未显示 {counter}");
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn inline_find_modes_rerun_the_query_and_update_its_ordinal() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), "foo.\nFOO.\nfoox\n").unwrap();
        let ctx = egui::Context::default();
        let mut reader = Reader::default();
        reader.open(&ctx, file.path().to_owned());
        ready(&ctx, &mut reader);
        find_input(
            &ctx,
            &mut reader,
            vec![key_event(Key::F, Modifiers::COMMAND)],
        );
        find_input(&ctx, &mut reader, vec![egui::Event::Text("foo.".into())]);
        // 输入停顿后自动提交，首个命中无需用户先按回车。
        await_counter(&ctx, &mut reader, "1 / 1");
        for (label, counter) in [("Aa", "1 / 2"), (".*", "1 / 3")] {
            let center = painted_text(&ctx, &mut reader)
                .into_iter()
                .find(|(text, _)| text == label)
                .unwrap()
                .1;
            click(&ctx, &mut reader, center, egui::PointerButton::Primary);
            await_counter(&ctx, &mut reader, counter);
            assert!(ctx.memory(|m| m.has_focus(egui::Id::new("查找文字"))));
        }
        find_input(
            &ctx,
            &mut reader,
            vec![key_event(Key::Enter, Modifiers::NONE)],
        );
        await_find(&ctx, &mut reader, vast::SearchStatus::Found(5..9));
        await_counter(&ctx, &mut reader, "2 / 3");
        find_input(
            &ctx,
            &mut reader,
            vec![key_event(Key::Enter, Modifiers::NONE)],
        );
        await_find(&ctx, &mut reader, vast::SearchStatus::Found(10..14));
        await_counter(&ctx, &mut reader, "3 / 3");
        click(
            &ctx,
            &mut reader,
            egui::pos2(80.0, 180.0),
            egui::PointerButton::Primary,
        );
        assert!(reader.find.is_none());
    }

    #[test]
    fn outside_press_on_the_gutter_dismisses_a_ready_hit_without_navigating() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let line = "日常记录\n";
        std::fs::write(file.path(), format!("{}位于屏幕外的命中", line.repeat(150))).unwrap();
        let ctx = egui::Context::default();
        let mut reader = reader_with_line_numbers();
        reader.open(&ctx, file.path().to_owned());
        ready(&ctx, &mut reader);
        find_input(
            &ctx,
            &mut reader,
            vec![key_event(Key::F, Modifiers::COMMAND)],
        );
        let gutter = painted_text(&ctx, &mut reader)
            .into_iter()
            .find(|(label, _)| label == "2")
            .unwrap()
            .1;
        let session = reader.session.as_mut().unwrap();
        session
            .start_search("命中", 0, vast::SearchOptions::default())
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        // 暂停界面轮询，让查找结果与栏外点击在同一帧到达。
        while !matches!(session.search_status(), vast::SearchStatus::Found(_)) {
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        click(&ctx, &mut reader, gutter, egui::PointerButton::Primary);
        ready(&ctx, &mut reader);
        assert!(reader.find.is_none());
        let session = reader.session.as_ref().unwrap();
        assert_eq!(session.search_status(), vast::SearchStatus::Idle);
        assert_eq!(session.view().unwrap().anchor, 0);
        assert_eq!(reader.marked_byte(), None);
    }

    #[test]
    fn first_search_frame_uses_the_anchored_bounds_for_inside_presses() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let ctx = egui::Context::default();
        let mut reader = Reader::default();
        reader.open(&ctx, file.path().to_owned());
        ready(&ctx, &mut reader);
        let corner = Pos2::new(878.0, 24.0);
        find_input(
            &ctx,
            &mut reader,
            vec![
                key_event(Key::F, Modifiers::COMMAND),
                egui::Event::PointerMoved(corner),
                egui::Event::PointerButton {
                    pos: corner,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                },
            ],
        );
        assert!(
            reader.find.is_some(),
            "首次尺寸测量也应保留右侧内边距的点击"
        );
    }

    #[test]
    fn search_hitbox_keeps_inside_presses_and_allows_outside_controls_to_receive_clicks() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), "定位记录\n".repeat(200)).unwrap();
        let ctx = egui::Context::default();
        let mut reader = Reader::default();
        reader.open(&ctx, file.path().to_owned());
        ready(&ctx, &mut reader);
        let open = |reader: &mut Reader| {
            find_input(&ctx, reader, vec![key_event(Key::F, Modifiers::COMMAND)]);
            frame(&ctx, reader, egui::RawInput::default());
        };
        let outside = Pos2::new(180.0, 140.0);
        let touch = egui::Event::Touch {
            device_id: egui::TouchDeviceId(1),
            id: egui::TouchId(1),
            phase: egui::TouchPhase::Start,
            pos: outside,
            force: None,
        };
        // 首次显示时尚无上一帧尺寸，也要按本次实际布局识别栏外点按。
        find_input(
            &ctx,
            &mut reader,
            vec![key_event(Key::F, Modifiers::COMMAND), touch],
        );
        assert!(reader.find.is_none());
        open(&mut reader);
        let bounds = ctx
            .memory(|m| m.area_rect(egui::Id::new(find::AREA_ID)))
            .unwrap();
        click(
            &ctx,
            &mut reader,
            bounds.min + egui::vec2(2.0, 2.0),
            egui::PointerButton::Primary,
        );
        assert!(reader.find.is_some(), "点击查找框内边距应保留查找");
        let counter = painted_text(&ctx, &mut reader)
            .into_iter()
            .find(|(label, _)| label == "— / —")
            .unwrap()
            .1;
        click(&ctx, &mut reader, counter, egui::PointerButton::Primary);
        find_input(&ctx, &mut reader, vec![egui::Event::PointerMoved(outside)]);
        frame(&ctx, &mut reader, wheel_input(-25.0));
        assert!(reader.find.is_some(), "计数、鼠标移动和滚轮都应保留查找");
        ready(&ctx, &mut reader);
        let output = scroll_frame(&ctx, &mut reader, egui::vec2(900.0, 600.0), vec![]);
        let start = thumb_in_area(&output, painted_thumb_areas(&output)[1].unwrap()).center();
        drag_primary(&ctx, &mut reader, start, Pos2::new(start.x, 420.0));
        ready(&ctx, &mut reader);
        assert!(reader.find.is_none());
        assert!(
            reader
                .session
                .as_ref()
                .unwrap()
                .view()
                .unwrap()
                .first_line_number
                .unwrap()
                > 100,
            "关闭查找的同一次按压应能拖动滑块"
        );
        open(&mut reader);
        click(&ctx, &mut reader, outside, egui::PointerButton::Secondary);
        assert!(reader.find.is_none());
        assert!(
            painted_text(&ctx, &mut reader)
                .iter()
                .any(|(label, _)| label == "Open File"),
            "同一次右击应打开原有正文菜单"
        );
    }

    #[test]
    fn invalid_pattern_clears_previous_counts_and_disabling_regex_recovers() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), "a( a(").unwrap();
        let ctx = egui::Context::default();
        let mut reader = Reader::default();
        reader.open(&ctx, file.path().to_owned());
        ready(&ctx, &mut reader);
        find_input(
            &ctx,
            &mut reader,
            vec![key_event(Key::F, Modifiers::COMMAND)],
        );
        find_input(&ctx, &mut reader, vec![egui::Event::Text("a(".into())]);
        await_counter(&ctx, &mut reader, "1 / 2");
        let regex = painted_text(&ctx, &mut reader)
            .into_iter()
            .find(|(text, _)| text == ".*")
            .unwrap()
            .1;
        click(&ctx, &mut reader, regex, egui::PointerButton::Primary);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !painted_text(&ctx, &mut reader)
            .iter()
            .any(|(label, _)| label.contains("Invalid regex"))
        {
            assert!(Instant::now() < deadline, "无效模式应显示编译错误");
        }
        await_counter(&ctx, &mut reader, "— / —");
        assert!(reader.find_match().is_none());
        click(&ctx, &mut reader, regex, egui::PointerButton::Primary);
        await_counter(&ctx, &mut reader, "1 / 2");
    }

    #[test]
    fn empty_regular_expression_hit_has_a_visible_caret_and_wraps_at_eof() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let ctx = egui::Context::default();
        let mut reader = Reader::default();
        reader.open(&ctx, file.path().to_owned());
        ready(&ctx, &mut reader);
        find_input(
            &ctx,
            &mut reader,
            vec![key_event(Key::F, Modifiers::COMMAND)],
        );
        let regex = painted_text(&ctx, &mut reader)
            .into_iter()
            .find(|(text, _)| text == ".*")
            .unwrap()
            .1;
        click(&ctx, &mut reader, regex, egui::PointerButton::Primary);
        find_input(
            &ctx,
            &mut reader,
            vec![
                egui::Event::Text("^$".into()),
                key_event(Key::Enter, Modifiers::NONE),
            ],
        );
        await_find(&ctx, &mut reader, vast::SearchStatus::Found(0..0));
        await_counter(&ctx, &mut reader, "1 / 1");
        let output = scroll_frame(&ctx, &mut reader, egui::vec2(900.0, 600.0), vec![]);
        assert!(output.shapes.iter().any(|item| matches!(&item.shape, egui::Shape::Rect(rect)
            if rect.fill == ctx.style().visuals.selection.bg_fill && rect.rect.width() == 2.0 && rect.rect.top() == ctx.content_rect().top())));
        find_input(
            &ctx,
            &mut reader,
            vec![key_event(Key::Enter, Modifiers::NONE)],
        );
        await_find(&ctx, &mut reader, vast::SearchStatus::NotFound);
        find_input(
            &ctx,
            &mut reader,
            vec![key_event(Key::Enter, Modifiers::NONE)],
        );
        await_find(&ctx, &mut reader, vast::SearchStatus::Found(0..0));
    }

    #[test]
    fn compact_window_keeps_the_search_controls_on_screen() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let ctx = egui::Context::default();
        let mut reader = Reader::default();
        reader.open(&ctx, file.path().to_owned());
        ready(&ctx, &mut reader);
        let compact = egui::vec2(540.0, 280.0);
        scroll_frame(
            &ctx,
            &mut reader,
            compact,
            vec![key_event(Key::F, Modifiers::COMMAND)],
        );
        let output = scroll_frame(&ctx, &mut reader, compact, Vec::new());
        let screen = Rect::from_min_size(Pos2::ZERO, compact);
        for label in ["Find", "Aa", ".*", "— / —"] {
            let bounds = output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text == label => {
                        Some(text.visual_bounding_rect())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("缺少 {label}"));
            assert!(screen.contains_rect(bounds), "{label} 越界 {bounds:?}");
        }
        for removed in ["下一个（Enter）", "从头查找（Enter）", "关闭查找（Esc）"]
        {
            assert!(
                ctx.read_response(egui::Id::new((find::AREA_ID, removed)))
                    .is_none(),
                "不应保留 {removed} 的交互区域"
            );
        }
        for label in ["Match case", "Use regular expression"] {
            let icon = ctx
                .read_response(egui::Id::new((find::AREA_ID, label)))
                .unwrap();
            assert!(screen.contains_rect(icon.rect), "{label} 图标越界");
        }
    }

    #[test]
    fn search_bar_moves_away_from_a_covered_first_line_hit_and_stays_put() {
        const HIT_COLUMN: usize = 90;
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), format!("{}X", " ".repeat(HIT_COLUMN))).unwrap();
        let ctx = egui::Context::default();
        let mut reader = Reader::default();
        reader.open(&ctx, file.path().to_owned());
        ready(&ctx, &mut reader);
        find_input(
            &ctx,
            &mut reader,
            vec![key_event(Key::F, Modifiers::COMMAND)],
        );
        frame(&ctx, &mut reader, egui::RawInput::default());
        let popup = || {
            ctx.memory(|memory| memory.area_rect(egui::Id::new(find::AREA_ID)))
                .unwrap()
        };
        let before = popup();
        find_input(
            &ctx,
            &mut reader,
            vec![
                egui::Event::Text("X".into()),
                key_event(Key::Enter, Modifiers::NONE),
            ],
        );
        let hit = HIT_COLUMN as u64;
        await_find(&ctx, &mut reader, vast::SearchStatus::Found(hit..hit + 1));
        let bounds = ctx.content_rect();
        for _ in 0..5 {
            let output = scroll_frame(&ctx, &mut reader, bounds.size(), Vec::new());
            let highlight = output
                .shapes
                .iter()
                .find_map(|item| {
                    if let egui::Shape::Rect(rect) = &item.shape
                        && rect.fill == ctx.style().visuals.selection.bg_fill
                        && rect.rect.top() == bounds.top()
                    {
                        return Some(rect.rect);
                    }
                    None
                })
                .expect("首行命中应已绘制");
            assert!(before.intersects(highlight), "原浮层应遮住该词");
            let after = popup();
            assert!(
                after.center().y > bounds.center().y && !after.intersects(highlight),
                "查找框应稳定在下方且不再遮挡首行 {after:?} {highlight:?}"
            );
            assert_eq!(reader.session.as_ref().unwrap().view().unwrap().anchor, 0);
        }
    }

    #[test]
    fn normal_view_has_a_status_bar_and_escape_restores_it_after_invalid_input() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(b"first line\nsecond line").unwrap();
        let ctx = egui::Context::default();
        let mut reader = Reader::default();
        reader.open(&ctx, file.path().to_owned());
        ready(&ctx, &mut reader);
        let plain = painted_text(&ctx, &mut reader);
        let status_top = ctx.content_rect().bottom() - STATUS_BAR_HEIGHT;
        let body: Vec<_> = plain
            .iter()
            .filter(|(_, center)| center.y < status_top)
            .map(|(label, _)| label.as_str())
            .collect();
        assert_eq!(body, ["first line", "second line"]);
        assert!(plain.iter().any(|(label, center)| center.y >= status_top
            && label == file.path().to_string_lossy().as_ref()));
        let first = plain
            .iter()
            .find(|(label, _)| label == "first line")
            .unwrap()
            .1;
        let first_height = ctx.fonts_mut(|fonts| {
            fonts
                .layout_no_wrap(
                    "first line".into(),
                    FontId::monospace(FONT_SIZE),
                    egui::Color32::WHITE,
                )
                .size()
                .y
        });
        assert_eq!(first.y - first_height / 2.0, ctx.content_rect().top());
        frame(
            &ctx,
            &mut reader,
            egui::RawInput {
                events: vec![key_event(Key::G, Modifiers::COMMAND)],
                ..Default::default()
            },
        );
        assert!(reader.jump_open);
        frame(
            &ctx,
            &mut reader,
            egui::RawInput {
                events: vec![
                    egui::Event::Text(":0".into()),
                    key_event(Key::Enter, Modifiers::NONE),
                ],
                ..Default::default()
            },
        );
        let prompt = painted_text(&ctx, &mut reader);
        assert!(
            prompt
                .iter()
                .any(|(label, _)| label.contains("Enter a whole line number")),
            "{prompt:?}"
        );
        frame(&ctx, &mut reader, wheel_input(-120.0));
        frame(
            &ctx,
            &mut reader,
            egui::RawInput {
                events: vec![key_event(Key::ArrowDown, Modifiers::NONE)],
                ..Default::default()
            },
        );
        assert_eq!(reader.session.as_ref().unwrap().view().unwrap().anchor, 0);
        frame(
            &ctx,
            &mut reader,
            egui::RawInput {
                events: vec![key_event(Key::Escape, Modifiers::NONE)],
                ..Default::default()
            },
        );
        assert!(!reader.jump_open);
        assert_eq!(painted_text(&ctx, &mut reader), plain);
        click(
            &ctx,
            &mut reader,
            Pos2::new(400.0, 160.0),
            egui::PointerButton::Secondary,
        );
        let menu = painted_text(&ctx, &mut reader);
        assert!(
            menu.iter().any(|(label, _)| label == "Open File"),
            "{menu:?}"
        );
        let target = menu.iter().find(|(label, _)| label == "Go to…").unwrap().1;
        click(&ctx, &mut reader, target, egui::PointerButton::Primary);
        assert!(reader.jump_open);
        assert!(ctx.memory(|memory| memory.has_focus(egui::Id::new(JUMP_FIELD_ID))));
    }

    #[test]
    fn text_interaction_area_fills_the_space_between_gutter_window_and_status_bar() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(b"one line").unwrap();
        let ctx = egui::Context::default();
        let mut reader = reader_with_line_numbers();
        reader.open(&ctx, file.path().to_owned());
        ready(&ctx, &mut reader);
        click(
            &ctx,
            &mut reader,
            ctx.content_rect().center(),
            egui::PointerButton::Primary,
        );
        let pane = ctx
            .interaction_snapshot(|snapshot| snapshot.clicked)
            .unwrap();
        let bounds = ctx.read_response(pane).unwrap().rect;
        let screen = ctx.content_rect();
        let output = scroll_frame(&ctx, &mut reader, screen.size(), vec![]);
        let gutter = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Rect(rect)
                    if rect.rect.min == screen.min && rect.rect.width() < screen.width() =>
                {
                    Some(rect.rect)
                }
                _ => None,
            })
            .expect("行号栏应从视口左上角开始");
        assert_eq!(bounds.left(), gutter.right());
        assert_eq!(bounds.top(), screen.top());
        assert_eq!(bounds.right(), screen.right());
        assert_eq!(bounds.bottom(), gutter.bottom());
        assert_eq!(bounds.bottom(), screen.bottom() - STATUS_BAR_HEIGHT);
    }

    #[test]
    fn opening_error_is_dismissible_and_file_selection_remains_available() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        ctx.set_os(egui::os::OperatingSystem::Mac);
        let mut reader = Reader::new(&ctx, Some(dir.path().join("不存在的文件")));
        let deadline = Instant::now() + Duration::from_secs(5);
        let close = loop {
            let labels = painted_text(&ctx, &mut reader);
            if let Some((_, center)) = labels.iter().find(|(label, _)| label == "Dismiss") {
                let bounds = ctx
                    .memory(|m| m.area_rect(egui::Id::new(("临时提示", split::PaneId::ROOT))))
                    .unwrap();
                assert!((ctx.content_rect().right() - bounds.right() - 12.0).abs() < 1.0);
                assert!(bounds.bottom() < ctx.content_rect().bottom() - STATUS_BAR_HEIGHT);
                assert!(
                    labels
                        .iter()
                        .any(|(label, _)| label.contains("不存在的文件"))
                );
                break *center;
            }
            assert!(Instant::now() < deadline, "未显示打开错误");
            thread::yield_now();
        };
        click(&ctx, &mut reader, close, egui::PointerButton::Primary);
        ready(&ctx, &mut reader);
        let session = reader.session.as_ref().unwrap();
        assert!(session.path().is_none() && session.is_editable());
        assert_eq!(session.length(), Some(0));
        let labels = painted_text(&ctx, &mut reader);
        assert!(
            labels
                .iter()
                .any(|(label, _)| label == file_actions::UNTITLED_NAME)
        );
        assert!(!labels.iter().any(|(label, _)| label == "Dismiss"));
        let existing = dir.path().join("重试.txt");
        std::fs::write(&existing, "再次打开成功").unwrap();
        frame(
            &ctx,
            &mut reader,
            egui::RawInput {
                dropped_files: vec![egui::DroppedFile {
                    path: Some(existing),
                    ..Default::default()
                }],
                ..Default::default()
            },
        );
        ready(&ctx, &mut reader);
        assert_eq!(
            reader.session.as_ref().unwrap().view().unwrap().rows[0].text,
            "再次打开成功"
        );
    }

    #[test]
    fn long_notification_wraps_above_the_status_bar_in_a_narrow_window() {
        let ctx = egui::Context::default();
        let mut reader = Reader::new(&ctx, None);
        ready(&ctx, &mut reader);
        let message = "这是一条用于核对窗口换行的复制提示。".repeat(3);
        reader.copy_status = Some(message.clone());
        let size = egui::vec2(300.0, 280.0);
        scroll_frame(&ctx, &mut reader, size, vec![]);
        let output = scroll_frame(&ctx, &mut reader, size, vec![]);
        let popup = ctx
            .memory(|m| m.area_rect(egui::Id::new(("临时提示", split::PaneId::ROOT))))
            .unwrap();
        assert!(ctx.content_rect().contains_rect(popup));
        assert!((size.x - popup.right() - 12.0).abs() < 1.0);
        assert!((size.y - STATUS_BAR_HEIGHT - popup.bottom() - 12.0).abs() < 1.0);
        assert!(
            output
                .shapes
                .iter()
                .any(|item| matches!(&item.shape, egui::Shape::Text(run)
            if run.galley.text() == message && run.galley.rows.len() > 1))
        );
        assert!(output.shapes.iter().any(|item| matches!(&item.shape, egui::Shape::Text(run)
            if run.galley.text() == "Dismiss" && popup.contains_rect(run.galley.rect.translate(run.pos.to_vec2())))));
    }

    #[test]
    fn startup_accepts_input_in_the_untitled_document_without_a_click() {
        let ctx = egui::Context::default();
        let mut reader = Reader::new(&ctx, None);
        let session = reader.session.as_ref().unwrap();
        assert!(session.path().is_none() && session.is_editable() && !session.is_dirty());
        assert_eq!(session.line_count(), Some(1));

        let first = scroll_frame(
            &ctx,
            &mut reader,
            egui::vec2(900.0, 600.0),
            vec![egui::Event::Text("第一行".into())],
        );
        assert!(
            first.viewport_output[&egui::ViewportId::ROOT]
                .commands
                .iter()
                .any(
                    |cmd| matches!(cmd, egui::ViewportCommand::Title(title) if title == "Untitled*")
                )
        );
        ready(&ctx, &mut reader);
        let session = reader.session.as_ref().unwrap();
        assert!(session.is_dirty());
        assert_eq!(session.view().unwrap().rows[0].text, "第一行");
        assert_eq!(reader.editor.cursor.head, "第一行".len() as u64);
        let labels = painted_text(&ctx, &mut reader);
        assert!(labels.iter().any(|(name, _)| name == "Untitled"));
        assert!(labels.iter().any(|(name, _)| name == "Editable"));
        let point = ctx.content_rect().center();
        click(&ctx, &mut reader, point, egui::PointerButton::Secondary);
        let menu = painted_text(&ctx, &mut reader);
        for label in [
            "Open File",
            "New Window",
            "Save",
            concat!("Vast v", env!("CARGO_PKG_VERSION")),
        ] {
            assert!(menu.iter().any(|(name, _)| name == label));
        }
    }

    #[test]
    fn untitled_and_named_documents_paint_the_same_theme_background() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let size = egui::vec2(900.0, 600.0);
        let screen = Rect::from_min_size(Pos2::ZERO, size);
        let custom = egui::Visuals {
            panel_fill: egui::Color32::from_rgb(42, 61, 67),
            ..egui::Visuals::dark()
        };
        for visuals in [egui::Visuals::light(), egui::Visuals::dark(), custom] {
            let ctx = egui::Context::default();
            let theme = if visuals.dark_mode {
                egui::Theme::Dark
            } else {
                egui::Theme::Light
            };
            let panel_fill = visuals.panel_fill;
            ctx.set_theme(theme);
            ctx.set_visuals_of(theme, visuals);
            let mut reader = Reader::new(&ctx, None);
            let background = |reader: &mut Reader, content: Rect| {
                // 后画的整页填充会遮住中央面板，两者都需纳入实际显示颜色的判定。
                scroll_frame(&ctx, reader, size, vec![])
                    .shapes
                    .iter()
                    .rev()
                    .find_map(|shape| match &shape.shape {
                        egui::Shape::Rect(rect)
                            if rect.rect.contains_rect(content)
                                && shape.clip_rect.contains_rect(content)
                                && rect.fill.a() != 0 =>
                        {
                            Some(rect.fill)
                        }
                        _ => None,
                    })
                    .expect("视口应有铺满窗口的背景")
            };
            let body =
                Rect::from_min_max(screen.min, screen.max - egui::vec2(0.0, STATUS_BAR_HEIGHT));
            ready(&ctx, &mut reader);
            let untitled_fill = background(&mut reader, body);
            reader.open(&ctx, file.path().to_owned());
            ready(&ctx, &mut reader);
            let document_fill = background(&mut reader, body);
            assert_eq!(document_fill, panel_fill);
            assert_eq!(untitled_fill, document_fill);
        }
    }

    fn wheel_input(delta: f32) -> egui::RawInput {
        egui::RawInput {
            events: vec![
                egui::Event::PointerMoved(Pos2::new(430.0, 280.0)),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, delta),
                    modifiers: Modifiers::NONE,
                },
            ],
            ..Default::default()
        }
    }

    fn scroll_frame(
        ctx: &egui::Context,
        reader: &mut Reader,
        size: Vec2,
        events: Vec<egui::Event>,
    ) -> egui::FullOutput {
        ctx.run(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                events,
                ..Default::default()
            },
            |ctx| reader.show(ctx),
        )
    }

    /// 从绘制结果取得横向和纵向滑块所在区域，每个区域只允许绘制一个滑块。
    fn painted_thumb_areas(output: &egui::FullOutput) -> [Option<Rect>; 2] {
        let mut horizontal = None;
        let mut vertical = None;
        for item in &output.shapes {
            let clip = item.clip_rect;
            let area = if clip.height() == RAIL_WIDTH && clip.width() > RAIL_WIDTH {
                &mut horizontal
            } else if clip.width() == RAIL_WIDTH && clip.height() > RAIL_WIDTH {
                &mut vertical
            } else {
                continue;
            };
            let egui::Shape::Rect(thumb) = &item.shape else {
                panic!("滑块区域内出现了额外图元 {:?}", item.shape);
            };
            // 由滚动比例换算的滑块端点允许浮点运算产生的亚像素误差。
            assert!(thumb.fill.a() > 0 && clip.expand(0.01).contains_rect(thumb.rect));
            assert!(area.replace(clip).is_none(), "每个方向只应绘制一个滑块");
        }
        [horizontal, vertical]
    }

    fn thumb_in_area(output: &egui::FullOutput, area: Rect) -> Rect {
        output
            .shapes
            .iter()
            .find_map(|item| match &item.shape {
                egui::Shape::Rect(thumb) if item.clip_rect == area => Some(thumb.rect),
                _ => None,
            })
            .expect("已绘制的滚动区域中应有滑块")
    }

    #[test]
    fn status_strip_keeps_the_same_editor_boundary_with_or_without_window_decorations() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), format!("{}\n", "x".repeat(160)).repeat(60)).unwrap();
        let ctx = egui::Context::default();
        let mut reader = Reader::default();
        reader.open(&ctx, file.path().into());
        ready(&ctx, &mut reader);
        let size = egui::vec2(900.0, 600.0);
        let top = size.y - STATUS_BAR_HEIGHT;
        for (title_height, fullscreen) in [(32.0, false), (40.0, false), (0.0, true)] {
            let mut input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                events: vec![egui::Event::PointerMoved((size * 0.5).to_pos2())],
                ..Default::default()
            };
            let viewport = input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap();
            viewport.fullscreen = Some(fullscreen);
            viewport.inner_rect = Some(Rect::from_min_size(egui::pos2(40.0, 100.0), size));
            viewport.outer_rect = Some(Rect::from_min_max(
                egui::pos2(37.0, 100.0 - title_height),
                egui::pos2(943.0, 703.0),
            ));
            let output = ctx.run(input, |ctx| reader.show(ctx));
            let text_clip = output.shapes.iter().find_map(|item| match &item.shape {
                egui::Shape::Text(text) if text.galley.text().starts_with('x') => {
                    Some(item.clip_rect)
                }
                _ => None,
            });
            let pane = Rect::from_min_max(Pos2::ZERO, egui::pos2(size.x, top));
            assert_eq!(text_clip.expect("应绘制正文"), pane);
            let [Some(horizontal), Some(vertical)] = painted_thumb_areas(&output) else {
                panic!("鼠标在正文时应显示两个滑块");
            };
            assert_eq!(thumb_in_area(&output, horizontal).bottom(), top);
            assert_eq!(thumb_in_area(&output, vertical).right(), size.x);
            assert_eq!(vertical.bottom(), top);
            assert_eq!(horizontal.right(), size.x);
            assert!(output.shapes.iter().any(|item| matches!(&item.shape,
                egui::Shape::Rect(shape) if shape.rect == Rect::from_min_max(egui::pos2(0.0, top), size.to_pos2())
            )));
        }
    }

    fn check_scrollbar_layout(
        ctx: &egui::Context,
        reader: &mut Reader,
        size: Vec2,
        expected: [bool; 2],
    ) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let output = scroll_frame(
                ctx,
                reader,
                size,
                vec![egui::Event::PointerMoved((size * 0.5).to_pos2())],
            );
            let session = reader.session.as_ref().unwrap();
            assert!(session.error().is_none(), "{:?}", session.error());
            if !session.is_loading() && session.view().is_some() {
                let areas = painted_thumb_areas(&output);
                assert_eq!(areas.map(|area| area.is_some()), expected);
                if let Some(horizontal) = areas[0] {
                    assert_eq!(
                        thumb_in_area(&output, horizontal).bottom(),
                        size.y - STATUS_BAR_HEIGHT
                    );
                    assert_eq!(horizontal.right(), size.x);
                }
                if let Some(vertical) = areas[1] {
                    assert_eq!(vertical.bottom(), size.y - STATUS_BAR_HEIGHT);
                    assert_eq!(thumb_in_area(&output, vertical).right(), size.x);
                }
                return;
            }
            assert!(Instant::now() < deadline);
            thread::park_timeout(Duration::from_millis(1));
        }
    }

    #[test]
    fn scrollable_thumbs_reach_the_editor_corner_at_their_limits() {
        let size = egui::vec2(900.0, 600.0);
        let corner = egui::pos2(size.x, size.y - STATUS_BAR_HEIGHT);
        for (columns, lines, expected) in [
            (240, 1, [true, false]),
            (1, 100, [false, true]),
            (240, 100, [true, true]),
        ] {
            let mut file = tempfile::NamedTempFile::new().unwrap();
            let row = "x".repeat(columns);
            file.write_all(vec![row.as_str(); lines].join("\n").as_bytes())
                .unwrap();
            let ctx = egui::Context::default();
            let mut reader = Reader::new(&ctx, Some(file.path().into()));
            check_scrollbar_layout(&ctx, &mut reader, size, expected);
            let output = scroll_frame(&ctx, &mut reader, size, vec![]);
            let [horizontal, vertical] = painted_thumb_areas(&output)
                .map(|area| area.map(|rect| thumb_in_area(&output, rect).center()));
            if let Some(start) = horizontal {
                drag_primary(
                    &ctx,
                    &mut reader,
                    start,
                    egui::pos2(corner.x - 1.0, start.y),
                );
                ready(&ctx, &mut reader);
            }
            if let Some(start) = vertical {
                drag_primary(
                    &ctx,
                    &mut reader,
                    start,
                    egui::pos2(start.x, corner.y - 1.0),
                );
                ready(&ctx, &mut reader);
            }
            let view = reader.session.as_ref().unwrap().view().unwrap();
            assert_eq!(view.horizontal_offset, view.horizontal_max);
            assert_eq!(view.first_line_number, Some(lines as u64));
            let output = scroll_frame(&ctx, &mut reader, size, vec![]);
            let areas = painted_thumb_areas(&output);
            assert_eq!(areas.map(|area| area.is_some()), expected);
            for area in areas.into_iter().flatten() {
                assert_eq!(thumb_in_area(&output, area).right_bottom(), corner);
            }
        }
    }

    #[test]
    fn both_thumbs_follow_editor_hover_without_changing_the_text_layout() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        writeln!(file, "{}", "abcd".repeat(120)).unwrap();
        file.write_all("row\n".repeat(60).as_bytes()).unwrap();
        let ctx = egui::Context::default();
        let mut reader = Reader::default();
        reader.open(&ctx, file.path().to_owned());
        ready(&ctx, &mut reader);
        let size = egui::vec2(900.0, 600.0);
        let output = scroll_frame(&ctx, &mut reader, size, vec![]);
        let text_bounds = |output: &egui::FullOutput| {
            output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text().starts_with("abcd") => {
                        Some((text.pos, shape.clip_rect))
                    }
                    _ => None,
                })
                .unwrap()
        };
        let bounds = text_bounds(&output);
        let dimensions = reader.dimensions;
        assert_eq!(painted_thumb_areas(&output), [None; 2]);
        for (event, visible) in [
            (egui::Event::PointerMoved(egui::pos2(0.0, 0.0)), true),
            (egui::Event::PointerMoved(egui::pos2(895.0, 300.0)), true),
            (
                egui::Event::PointerMoved(egui::pos2(300.0, size.y - STATUS_BAR_HEIGHT - 5.0)),
                true,
            ),
            (
                egui::Event::PointerMoved(egui::pos2(300.0, size.y - 5.0)),
                false,
            ),
            (egui::Event::PointerMoved(egui::pos2(901.0, 300.0)), false),
            (egui::Event::PointerMoved(egui::pos2(420.0, 300.0)), true),
            (egui::Event::PointerGone, false),
        ] {
            let output = scroll_frame(&ctx, &mut reader, size, vec![event]);
            assert_eq!(
                painted_thumb_areas(&output).map(|area| area.is_some()),
                [visible; 2]
            );
            assert_eq!(text_bounds(&output), bounds);
            assert_eq!(reader.dimensions, dimensions);
            assert!(!reader.session.as_ref().unwrap().is_loading());
        }
        scroll_frame(
            &ctx,
            &mut reader,
            size,
            vec![key_event(Key::F, Modifiers::COMMAND)],
        );
        let find = ctx
            .memory(|m| m.area_rect(egui::Id::new(find::AREA_ID)))
            .unwrap();
        let output = scroll_frame(
            &ctx,
            &mut reader,
            size,
            vec![egui::Event::PointerMoved(find.center())],
        );
        assert_eq!(painted_thumb_areas(&output), [None; 2]);
        let output = scroll_frame(
            &ctx,
            &mut reader,
            size,
            vec![egui::Event::PointerMoved((size * 0.5).to_pos2())],
        );
        let [Some(_), Some(vertical)] = painted_thumb_areas(&output) else {
            panic!("鼠标回到正文时应恢复两个滑块");
        };
        let thumb = thumb_in_area(&output, vertical);
        assert!(output.shapes.iter().take_while(|item| item.clip_rect != vertical).any(|item| {
            matches!(&item.shape, egui::Shape::Text(run)
                if run.galley.rect.translate(run.pos.to_vec2()).intersect(item.clip_rect).intersect(thumb).is_positive())
        }), "右侧滑块下方应已绘制正文");
        let output = scroll_frame(
            &ctx,
            &mut reader,
            size,
            vec![
                egui::Event::PointerMoved(egui::pos2(430.0, 42.0)),
                key_event(Key::G, Modifiers::COMMAND),
            ],
        );
        assert!(reader.jump_open);
        assert_eq!(painted_thumb_areas(&output), [None; 2]);
        scroll_frame(
            &ctx,
            &mut reader,
            size,
            vec![key_event(Key::Escape, Modifiers::NONE)],
        );
        check_scrollbar_layout(&ctx, &mut reader, size, [true, true]);
    }

    #[test]
    fn vertical_thumb_moves_by_equal_distances_across_unequal_lines() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        for line in 1..=400 {
            if line == 187 {
                file.write_all(&vec![b'x'; 300_000]).unwrap();
            } else {
                file.write_all(b"x").unwrap();
            }
            if line < 400 {
                file.write_all(b"\n").unwrap();
            }
        }
        let ctx = egui::Context::default();
        let mut reader = Reader::default();
        reader.open(&ctx, file.path().to_owned());
        ready(&ctx, &mut reader);
        let size = egui::vec2(900.0, 600.0);
        let mut centers = Vec::new();
        for line in [170, 180, 190, 200] {
            reader.navigate(Navigation::Line(line));
            ready(&ctx, &mut reader);
            assert_eq!(
                reader
                    .session
                    .as_ref()
                    .unwrap()
                    .view()
                    .unwrap()
                    .first_line_number,
                Some(line)
            );
            let output = scroll_frame(
                &ctx,
                &mut reader,
                size,
                vec![egui::Event::PointerMoved((size * 0.5).to_pos2())],
            );
            let center = output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Rect(rect)
                        if shape.clip_rect.right() == size.x
                            && rect.rect.width() < rect.rect.height()
                            && rect.rect.width() < RAIL_WIDTH =>
                    {
                        Some(rect.rect.center())
                    }
                    _ => None,
                })
                .unwrap();
            centers.push(center);
        }
        let step = centers[1].y - centers[0].y;
        assert!(step > 10.0);
        for pair in centers.windows(2) {
            assert!((pair[1].y - pair[0].y - step).abs() < 0.01);
        }
        drag_primary(&ctx, &mut reader, centers[3], centers[0]);
        ready(&ctx, &mut reader);
        assert_eq!(
            reader
                .session
                .as_ref()
                .unwrap()
                .view()
                .unwrap()
                .first_line_number,
            Some(170)
        );
    }

    #[test]
    fn dragged_thumb_remains_visible_until_release_outside_the_editor() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        let long = "abcdefghijklmnop".repeat(32);
        file.write_all(vec![long.as_str(); 100].join("\n").as_bytes())
            .unwrap();
        let ctx = egui::Context::default();
        let mut reader = Reader::default();
        reader.open(&ctx, file.path().to_owned());
        ready(&ctx, &mut reader);
        let size = egui::vec2(900.0, 600.0);
        drag_primary(
            &ctx,
            &mut reader,
            egui::pos2(140.0, 45.0),
            egui::pos2(220.0, 45.0),
        );
        let selection = reader.editor.cursor.selection();
        assert!(!selection.is_empty());
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let output = scroll_frame(&ctx, &mut reader, size, vec![]);
        let [horizontal, vertical] =
            painted_thumb_areas(&output).map(|area| thumb_in_area(&output, area.unwrap()).center());
        for (horizontal, start, outside) in [
            (true, horizontal, egui::pos2(size.x + 5.0, horizontal.y)),
            (false, vertical, egui::pos2(vertical.x, size.y + 5.0)),
        ] {
            scroll_frame(
                &ctx,
                &mut reader,
                size,
                vec![egui::Event::PointerMoved(start), button(start, true)],
            );
            let status = egui::pos2(size.x / 2.0, size.y - STATUS_BAR_HEIGHT / 2.0);
            for event in [
                egui::Event::PointerMoved(status),
                egui::Event::PointerGone,
                egui::Event::PointerMoved(outside),
            ] {
                let output = scroll_frame(&ctx, &mut reader, size, vec![event]);
                assert_eq!(
                    painted_thumb_areas(&output).map(|area| area.is_some()),
                    [horizontal, !horizontal],
                    "鼠标移出编辑区后应只显示正在拖动的滑块"
                );
            }
            ready(&ctx, &mut reader);
            let session = reader.session.as_ref().unwrap();
            if horizontal {
                let view = session.view().unwrap();
                assert!(view.horizontal_max > 0);
                assert_eq!(view.horizontal_offset, view.horizontal_max);
            } else {
                assert_eq!(session.view().unwrap().first_line_number, Some(100));
                assert_eq!(reader.marked_byte(), None);
            }
            let released = scroll_frame(&ctx, &mut reader, size, vec![button(outside, false)]);
            assert_eq!(painted_thumb_areas(&released), [None; 2]);
            ready(&ctx, &mut reader);
            assert_eq!(
                reader.editor.cursor.selection(),
                selection,
                "拖动滑块应保留正文选区"
            );
            scroll_frame(
                &ctx,
                &mut reader,
                size,
                vec![egui::Event::PointerMoved(start)],
            );
            assert!(!reader.session.as_ref().unwrap().is_loading());
        }
    }

    #[test]
    fn fast_vertical_drag_previews_progress_and_rejects_reversed_or_released_results() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        for line in 1..=1000 {
            writeln!(file, "行 {line}").unwrap();
        }
        check_fast_vertical_drag(file.path(), None);
    }

    #[test]
    fn fast_byte_drag_paints_numbered_preview_across_ten_million_lines() {
        use std::io::{Seek, SeekFrom};

        const LENGTH: u64 = 100 << 30;
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.as_file().set_len(LENGTH).unwrap();
        file.write_all(&b"opening row\n".repeat(100)).unwrap();
        // 首次拖动实际跨过一千万个换行，稀疏区只提供跨度中其余的字节。
        file.seek(SeekFrom::Start(1 << 30)).unwrap();
        let breaks = vec![b'\n'; 1_000_000];
        for _ in 0..10 {
            file.write_all(&breaks).unwrap();
        }
        let records = b"draggable row\n".repeat(4096);
        for fraction in [0.15, 0.30, 0.50, 0.85] {
            let target = (LENGTH as f64 * fraction) as u64;
            file.seek(SeekFrom::Start(target - records.len() as u64 / 2))
                .unwrap();
            file.write_all(&records).unwrap();
        }
        check_fast_vertical_drag(file.path(), Some(LENGTH));
    }

    fn check_fast_vertical_drag(path: &std::path::Path, byte_length: Option<u64>) {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
            mpsc,
        };

        let pause = Arc::new(AtomicBool::new(false));
        let gated = pause.clone();
        let (notify, notified) = mpsc::channel();
        let ctx = egui::Context::default();
        let session = Session::open(path.to_owned(), move || {
            if thread::current().name() == Some("vast-reader")
                && gated.load(Ordering::Acquire)
                && notify.send(thread::current()).is_ok()
            {
                thread::park_timeout(Duration::from_secs(5));
            }
        })
        .unwrap();
        let mut reader = Reader::default();
        reader.session = Some(session);
        reader.show_line_numbers = byte_length.is_some();
        ready(&ctx, &mut reader);
        let size = egui::vec2(900.0, 600.0);
        let output = scroll_frame(
            &ctx,
            &mut reader,
            size,
            vec![egui::Event::PointerMoved((size * 0.5).to_pos2())],
        );
        let track = painted_thumb_areas(&output)[1].unwrap();
        let thumb = thumb_in_area(&output, track);
        let start = thumb.center();
        let travel = track.height() - thumb.height();
        pause.store(true, Ordering::Release);
        let worker = || notified.recv_timeout(Duration::from_secs(5)).unwrap();
        let point = |fraction| egui::pos2(start.x, start.y + travel * fraction);
        let button = |fraction, pressed| egui::Event::PointerButton {
            pos: point(fraction),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let position = |r: &Reader| {
            let view = r.session.as_ref().unwrap().view().unwrap();
            match byte_length {
                Some(length) => view.anchor * 1000 / length,
                None => view.first_line_number.unwrap(),
            }
        };

        scroll_frame(
            &ctx,
            &mut reader,
            size,
            vec![egui::Event::PointerMoved(start), button(0.0, true)],
        );
        scroll_frame(
            &ctx,
            &mut reader,
            size,
            vec![egui::Event::PointerMoved(point(0.15))],
        );
        let first = worker();
        let output = scroll_frame(
            &ctx,
            &mut reader,
            size,
            vec![egui::Event::PointerMoved(point(0.50))],
        );
        let preview = position(&reader);
        assert!((100..200).contains(&preview));
        assert!(reader.session.as_ref().unwrap().is_loading());
        if byte_length.is_some() {
            let view = reader.session.as_ref().unwrap().view().unwrap();
            assert_eq!(view.rows[0].text, "draggable row");
            let number = view
                .first_line_number
                .or(view.estimated_first_line_number)
                .unwrap()
                .to_string();
            assert!(
                output
                    .shapes
                    .iter()
                    .any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == number))
            );
        }

        first.unpark();
        let second = worker();
        scroll_frame(
            &ctx,
            &mut reader,
            size,
            vec![egui::Event::PointerMoved(point(0.30))],
        );
        assert_eq!(position(&reader), preview, "反向拖动应淘汰过冲结果");

        second.unpark();
        let third = worker();
        scroll_frame(
            &ctx,
            &mut reader,
            size,
            vec![egui::Event::PointerMoved(point(0.85)), button(0.85, false)],
        );
        assert_eq!(position(&reader), preview, "松手后应只等待最终目标");
        assert!(reader.session.as_ref().unwrap().is_loading());
        pause.store(false, Ordering::Release);
        third.unpark();
        ready(&ctx, &mut reader);
        assert!(position(&reader).abs_diff(850) <= 2);
    }

    #[test]
    fn page_keys_use_the_same_height_for_short_and_overflowing_lines() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        let line = "x".repeat(60);
        file.write_all(vec![line.as_str(); 20].join("\n").as_bytes())
            .unwrap();
        let ctx = egui::Context::default();
        let mut reader = Reader::default();
        reader.open(&ctx, file.path().to_owned());
        ready(&ctx, &mut reader);
        let row_height = ctx
            .fonts_mut(|fonts| fonts.row_height(&FontId::monospace(FONT_SIZE)))
            .ceil()
            + ROW_PADDING;
        for (width, rows) in [(900.0, 3), (300.0, 3), (300.0, 7)] {
            let size = egui::vec2(width, row_height * rows as f32 + STATUS_BAR_HEIGHT);
            check_scrollbar_layout(&ctx, &mut reader, size, [width == 300.0, true]);
            // 额外一行仅供预读，翻页使用状态栏上方实际能绘制的行数。
            assert_eq!(reader.dimensions.0, rows + 1);
            for (key, line) in [(Key::PageDown, rows as u64 + 1), (Key::PageUp, 1)] {
                scroll_frame(
                    &ctx,
                    &mut reader,
                    size,
                    vec![key_event(key, Modifiers::NONE)],
                );
                check_scrollbar_layout(&ctx, &mut reader, size, [width == 300.0, true]);
                assert_eq!(
                    reader
                        .session
                        .as_ref()
                        .unwrap()
                        .view()
                        .unwrap()
                        .first_line_number,
                    Some(line)
                );
            }
        }
    }

    #[test]
    fn vertical_thumb_height_tracks_the_visible_share_of_document_lines() {
        let ctx = egui::Context::default();
        for total in [15, 60] {
            let mut file = tempfile::NamedTempFile::new().unwrap();
            file.write_all(vec!["x"; total].join("\n").as_bytes())
                .unwrap();
            let mut reader = Reader::new(&ctx, Some(file.path().into()));
            ready(&ctx, &mut reader);
            let row_height = ctx
                .fonts_mut(|fonts| fonts.row_height(&editor_font()))
                .ceil()
                + ROW_PADDING;
            for visible in [12, 14] {
                let size = egui::vec2(600.0, visible as f32 * row_height + STATUS_BAR_HEIGHT);
                check_scrollbar_layout(&ctx, &mut reader, size, [false, true]);
                for line in [1, total] {
                    reader.navigate(Navigation::Line(line as u64));
                    check_scrollbar_layout(&ctx, &mut reader, size, [false, true]);
                    let output = scroll_frame(&ctx, &mut reader, size, vec![]);
                    let track = painted_thumb_areas(&output)[1].unwrap();
                    let thumb = thumb_in_area(&output, track);
                    let expected = track.height() * visible as f32 / total as f32;
                    assert!(
                        (thumb.height() - expected).abs() < 0.01,
                        "窗口可见 {visible}/{total} 行，当前位于第 {line} 行，期望滑块高度 {expected}，实际 {}",
                        thumb.height()
                    );
                }
            }
        }
    }

    #[test]
    fn unwrapped_long_log_line_only_needs_the_horizontal_thumb() {
        let mut file = tempfile::Builder::new().suffix(".log").tempfile().unwrap();
        // 复现只读日志：第二行含无效 UTF-8 且远宽于窗口。
        file.write_all(b"x\n\xff").unwrap();
        file.write_all(&vec![b'x'; 64 * 1024]).unwrap();
        let ctx = egui::Context::default();
        let mut reader = Reader::new(&ctx, Some(file.path().into()));
        let size = egui::vec2(900.0, 600.0);
        check_scrollbar_layout(&ctx, &mut reader, size, [true, false]);
        frame(&ctx, &mut reader, wheel_input(-4.0));
        check_scrollbar_layout(&ctx, &mut reader, size, [true, false]);
        reader.navigate(Navigation::Line(2));
        check_scrollbar_layout(&ctx, &mut reader, size, [true, false]);
        let session = reader.session.as_ref().unwrap();
        assert!(!session.is_editable());
        assert_eq!(session.view().unwrap().first_line_number, Some(2));
    }

    #[test]
    fn hovered_thumbs_follow_overflow_on_each_axis_after_resizing() {
        const LINE_WIDTH: usize = 60;
        let mut file = tempfile::NamedTempFile::new().unwrap();
        let ctx = egui::Context::default();
        let mut reader = Reader::new(&ctx, Some(file.path().into()));
        reader.show_line_numbers = true;
        check_scrollbar_layout(&ctx, &mut reader, egui::vec2(300.0, 230.0), [false; 2]);
        write!(file, "{}\nb\nc", "x".repeat(LINE_WIDTH)).unwrap();
        reader.open(&ctx, file.path().into());
        ready(&ctx, &mut reader);
        let gutter_width = scroll_frame(&ctx, &mut reader, egui::vec2(900.0, 600.0), vec![])
            .shapes
            .iter()
            .find_map(|item| match &item.shape {
                egui::Shape::Text(text) if text.galley.text() == "1" => {
                    Some(item.clip_rect.width())
                }
                _ => None,
            })
            .expect("应显示行号栏");
        let font = FontId::monospace(FONT_SIZE);
        let (cell, glyph_height) =
            ctx.fonts_mut(|fonts| (fonts.glyph_width(&font, '0'), fonts.row_height(&font)));
        // 多留半格，避免窗口宽度取整改变完整列数。
        let width = (gutter_width + (LINE_WIDTH as f32 + 0.5) * cell).round();
        let narrow_width = (width - cell).round();
        let height = 3.0 * (glyph_height.ceil() + ROW_PADDING) + STATUS_BAR_HEIGHT;
        for (window_width, window_height, expected) in [
            (width, height, [false, false]),
            (narrow_width, height, [true, false]),
            (narrow_width, height - 1.0, [true, true]),
            (width, height - 1.0, [false, true]),
            (width, height, [false, false]),
        ] {
            let size = egui::vec2(window_width, window_height);
            check_scrollbar_layout(&ctx, &mut reader, size, expected);
            assert_eq!(
                reader.dimensions.1,
                LINE_WIDTH - usize::from(window_width < width)
            );
        }
        let size = egui::vec2(width, height);
        reader.navigate(Navigation::Line(3));
        check_scrollbar_layout(&ctx, &mut reader, size, [false, false]);
        assert_eq!(
            reader
                .session
                .as_ref()
                .unwrap()
                .view()
                .unwrap()
                .first_line_number,
            Some(3)
        );
        reader.navigate(Navigation::Line(1));
        check_scrollbar_layout(&ctx, &mut reader, size, [false, false]);
    }

    #[test]
    fn only_displayed_lines_extend_the_horizontal_range_and_short_lines_preserve_the_column() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        let wide = "abcdefgh".repeat(100);
        write!(file, "a\nb\nc\n{wide}\nend").unwrap();
        let ctx = egui::Context::default();
        let mut reader = Reader::default();
        reader.open(&ctx, file.path().to_owned());
        // 先建立字体图集，然后选一个仅展示三行、正好预读第四行的窗口。
        let _output = ctx.run(egui::RawInput::default(), |_| {});
        let height = ctx
            .fonts_mut(|fonts| fonts.row_height(&FontId::monospace(FONT_SIZE)))
            .ceil()
            + ROW_PADDING;
        let size = egui::vec2(570.0, height * 3.0 + STATUS_BAR_HEIGHT);
        check_scrollbar_layout(&ctx, &mut reader, size, [false, true]);
        let view = reader.session.as_ref().unwrap().view().unwrap();
        assert_eq!(view.rows[3].width_columns, 800);
        assert_eq!(reader.widest_visible_line, 1);
        scroll_frame(
            &ctx,
            &mut reader,
            size,
            vec![key_event(Key::ArrowRight, Modifiers::NONE)],
        );
        assert!(!reader.session.as_ref().unwrap().is_loading());
        reader.navigate(Navigation::Rows(1));
        check_scrollbar_layout(&ctx, &mut reader, size, [true, true]);
        assert_eq!(reader.widest_visible_line, 800);
        reader.navigate(Navigation::HorizontalTo(32));
        check_scrollbar_layout(&ctx, &mut reader, size, [true, true]);
        reader.navigate(Navigation::Rows(-1));
        check_scrollbar_layout(&ctx, &mut reader, size, [true, true]);
        let view = reader.session.as_ref().unwrap().view().unwrap();
        assert_eq!(view.horizontal_offset, 32);
        assert!(view.rows[0].text.is_empty());
        reader.navigate(Navigation::HorizontalTo(0));
        check_scrollbar_layout(&ctx, &mut reader, size, [true, true]);
        assert_eq!(
            reader.session.as_ref().unwrap().view().unwrap().rows[0].text,
            "a"
        );
    }

    #[test]
    fn dragging_the_vertical_thumb_keeps_the_horizontal_thumb_and_selected_column_still() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        for row in 0..300 {
            let width = match row {
                0..50 => 320,
                200.. => 1500,
                _ => 4,
            };
            writeln!(file, "{}", "x".repeat(width)).unwrap();
        }
        let ctx = egui::Context::default();
        let mut reader = Reader::default();
        reader.open(&ctx, file.path().to_owned());
        ready(&ctx, &mut reader);
        reader.navigate(Navigation::HorizontalTo(40));
        ready(&ctx, &mut reader);
        let size = egui::vec2(900.0, 600.0);
        let output = scroll_frame(
            &ctx,
            &mut reader,
            size,
            vec![egui::Event::PointerMoved((size * 0.5).to_pos2())],
        );
        let areas = painted_thumb_areas(&output);
        let original = thumb_in_area(&output, areas[0].unwrap());
        let start = thumb_in_area(&output, areas[1].unwrap()).center();
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        scroll_frame(
            &ctx,
            &mut reader,
            size,
            vec![egui::Event::PointerMoved(start), button(start, true)],
        );
        for (y, lines) in [(290.0, 100..200), (510.0, 200..300)] {
            let point = egui::pos2(start.x, y);
            scroll_frame(
                &ctx,
                &mut reader,
                size,
                vec![egui::Event::PointerMoved(point)],
            );
            ready(&ctx, &mut reader);
            let view = reader.session.as_ref().unwrap().view().unwrap();
            assert!(lines.contains(&view.first_line_number.unwrap()));
            assert_eq!(view.horizontal_offset, 40);
            let output = scroll_frame(&ctx, &mut reader, size, vec![]);
            assert_eq!(thumb_in_area(&output, areas[0].unwrap()), original);
        }
        scroll_frame(
            &ctx,
            &mut reader,
            size,
            vec![button(egui::pos2(start.x, 510.0), false)],
        );
        ready(&ctx, &mut reader);
        assert_eq!(reader.widest_visible_line, 1500);
        assert_eq!(
            reader
                .session
                .as_ref()
                .unwrap()
                .view()
                .unwrap()
                .horizontal_offset,
            40
        );
        assert!(reader.marked_byte().is_none());
    }

    fn reader_with_line_numbers() -> Reader {
        let mut reader = Reader::default();
        reader.show_line_numbers = true;
        reader
    }

    #[test]
    fn gutter_background_reaches_the_status_bar_beside_the_horizontal_scrollbar() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), format!("body\n{}", "x".repeat(160))).unwrap();
        let size = egui::vec2(900.0, 600.0);
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            let ctx = egui::Context::default();
            ctx.set_theme(theme);
            let mut reader = reader_with_line_numbers();
            reader.open(&ctx, file.path().to_owned());
            ready(&ctx, &mut reader);
            let frame = scroll_frame(
                &ctx,
                &mut reader,
                size,
                vec![egui::Event::PointerMoved((size * 0.5).to_pos2())],
            );
            let (index, band) = frame
                .shapes
                .iter()
                .enumerate()
                .find_map(|(i, item)| {
                    let egui::Shape::Rect(shape) = &item.shape else {
                        return None;
                    };
                    (shape.rect.min == Pos2::ZERO
                        && shape.rect.bottom() == size.y - STATUS_BAR_HEIGHT
                        && shape.rect.right() < size.x)
                        .then_some((i, shape))
                })
                .expect("行号栏底色应从窗口左上角一直延伸到状态栏");
            let horizontal = painted_thumb_areas(&frame)[0].expect("横向滑块应位于行号栏右侧");
            assert_eq!(thumb_in_area(&frame, horizontal).left(), band.rect.right());
            assert_eq!(horizontal.bottom(), band.rect.bottom());
            let panel = ctx.style().visuals.panel_fill;
            assert_eq!(band.fill.r(), band.fill.g());
            assert_eq!(band.fill.g(), band.fill.b());
            if theme == egui::Theme::Light {
                assert!((225..panel.r()).contains(&band.fill.r()));
            } else {
                assert!(band.fill.r() > panel.r() && band.fill.r() < 64);
            }
            for label in ["1", "body"] {
                let shape = frame.shapes[index + 1..]
                    .iter()
                    .find_map(|item| match &item.shape {
                        egui::Shape::Text(shape) if shape.galley.job.text == label => Some(shape),
                        _ => None,
                    })
                    .expect("行号和正文应在背景之后绘制");
                let text = Rect::from_min_size(shape.pos, shape.galley.size());
                if label == "1" {
                    assert!(band.rect.contains_rect(text));
                    let visuals = &ctx.style().visuals;
                    let ink = band.fill.blend(shape.galley.job.sections[0].format.color);
                    let weak = band.fill.blend(visuals.weak_text_color());
                    if visuals.dark_mode {
                        assert!(weak.intensity() < ink.intensity());
                        assert!(ink.intensity() < visuals.text_color().intensity());
                    } else {
                        assert_eq!(ink, weak);
                    }
                } else {
                    assert!((text.left() - band.rect.right()).abs() <= 0.5);
                }
            }
        }
    }

    #[test]
    fn gutter_has_the_same_left_inset_for_one_and_two_digit_numbers() {
        let ctx = egui::Context::default();
        let mut reader = reader_with_line_numbers();
        for line_count in [12, 1] {
            let mut file = tempfile::NamedTempFile::new().unwrap();
            file.write_all(vec!["x"; line_count].join("\n").as_bytes())
                .unwrap();
            reader.open(&ctx, file.path().to_owned());
            ready(&ctx, &mut reader);

            let labels = painted_text(&ctx, &mut reader);
            let center_x = |label: &str| labels.iter().find(|(text, _)| text == label).unwrap().1.x;
            let number = line_count.to_string();
            let cell = ctx.fonts_mut(|fonts| fonts.glyph_width(&FontId::monospace(FONT_SIZE), '0'));
            let half_number = cell * number.len() as f32 / 2.0;
            let left = center_x(&number) - half_number;
            let right = center_x(&number) + half_number;
            let text_left = center_x("x") - cell / 2.0;
            assert!((left - ctx.content_rect().left() - 3.0).abs() < 0.5);
            assert!((text_left - right - cell / 2.0).abs() < 0.5);
        }
    }

    #[test]
    fn large_file_gutter_halves_the_nine_digit_margin_and_fits_the_full_label() {
        use std::{
            io::{Seek, SeekFrom},
            sync::{Mutex, mpsc},
        };

        let numbers = [209_715_141_u64, 100_000_000_001];
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.as_file().set_len(100 << 30).unwrap();
        // 首屏每行一字节，暂停索引即可在两个远端位置得到可复现的九位和十二位估算行号。
        file.write_all(&[b'\n'; 256]).unwrap();
        for number in numbers {
            file.seek(SeekFrom::Start(number - 2)).unwrap();
            file.write_all(b"\nx\n\n").unwrap();
        }
        let (resume, permission) = mpsc::channel();
        let permission = Mutex::new(Some(permission));
        let session = Session::open(file.path().into(), move || {
            if thread::current().name() == Some("vast-index")
                && let Some(permission) = permission.lock().unwrap().take()
            {
                permission.recv_timeout(Duration::from_secs(10)).unwrap();
            }
        })
        .unwrap();
        let ctx = egui::Context::default();
        let mut reader = reader_with_line_numbers();
        reader.session = Some(session);
        ready(&ctx, &mut reader);
        let cell = ctx.fonts_mut(|fonts| fonts.glyph_width(&FontId::monospace(FONT_SIZE), '0'));
        let mut text_left = None;
        for number in numbers {
            reader.navigate(Navigation::ScrollToByte(number - 1));
            ready(&ctx, &mut reader);
            let frame = scroll_frame(&ctx, &mut reader, egui::vec2(900.0, 600.0), vec![]);
            let bounds = |label: &str| {
                frame
                    .shapes
                    .iter()
                    .find_map(|item| match &item.shape {
                        egui::Shape::Text(shape) if shape.galley.job.text == label => {
                            Some(Rect::from_min_size(shape.pos, shape.galley.size()))
                        }
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("缺少标签 {label}"))
            };
            let label = bounds(&number.to_string());
            let marker = bounds("≈");
            let text = bounds("x");
            if number == numbers[0] {
                let old_margin = 6.0 + 12.0 * cell - label.width();
                assert!((label.left() - old_margin / 2.0).abs() <= 1.0);
                text_left = Some(text.left());
            }
            assert!(marker.left() >= 0.0 && marker.right() <= label.left() + 0.5);
            assert!(label.right() < text.left());
            assert_eq!(text_left, Some(text.left()));
        }
        resume.send(()).unwrap();
    }

    #[test]
    fn gutter_reserves_three_digits_from_the_first_page_to_the_last() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(vec!["x"; 110].join("\n").as_bytes())
            .unwrap();
        let ctx = egui::Context::default();
        let mut reader = reader_with_line_numbers();
        reader.open(&ctx, file.path().to_owned());
        for line in [1, 9, 10, 99, 100, 110] {
            if line != 1 {
                reader.navigate(Navigation::Line(line));
            }
            ready(&ctx, &mut reader);
            let labels = painted_text(&ctx, &mut reader);
            let cell = ctx.fonts_mut(|fonts| fonts.glyph_width(&FontId::monospace(FONT_SIZE), '0'));
            let first_text = labels.iter().find(|(text, _)| text == "x").unwrap().1;
            let expected_left = ctx.content_rect().left() + GUTTER_LEFT_PADDING + 3.5 * cell;
            assert!(
                (first_text.x - cell / 2.0 - expected_left).abs() < 0.5,
                "行 {line}"
            );
            assert!(labels.iter().any(|(text, _)| text == &line.to_string()));
        }
    }

    #[test]
    fn mixed_width_text_and_byte_marker_share_the_grid_to_the_right_edge() {
        let prefix = format!("{}\te\u{301}", "验证".repeat(9));
        let mut file = tempfile::Builder::new()
            .prefix("grid-X-")
            .tempfile()
            .unwrap();
        write!(file, "{prefix}{}尾", "X".repeat(256)).unwrap();
        let ctx = egui::Context::default();
        let mut reader = Reader::new(&ctx, Some(file.path().to_owned()));
        ready(&ctx, &mut reader);
        reader.navigate(Navigation::Byte(prefix.len() as u64));
        let cell = ctx.fonts_mut(|f| f.glyph_width(&FontId::monospace(FONT_SIZE), '0'));
        for offset in [0, 1] {
            if offset > 0 {
                reader.navigate(Navigation::HorizontalTo(offset));
            }
            ready(&ctx, &mut reader);
            let output = scroll_frame(&ctx, &mut reader, egui::vec2(900.0, 600.0), vec![]);
            let mut xs = Vec::new();
            let mut marker = None;
            let mut clip = Rect::NOTHING;
            // 状态栏的文件路径也包含 X，仅测量能绘入正文首行的图形。
            for item in output
                .shapes
                .into_iter()
                .filter(|item| item.clip_rect.y_range().contains(ctx.content_rect().top()))
            {
                match item.shape {
                    egui::Shape::Text(run) => {
                        for placed in &run.galley.rows {
                            for glyph in placed.glyphs.iter().filter(|g| g.chr == 'X') {
                                xs.push(run.pos.x + placed.pos.x + glyph.pos.x);
                                clip = item.clip_rect;
                            }
                        }
                    }
                    egui::Shape::LineSegment { points, stroke }
                        if stroke.color == ctx.style().visuals.selection.stroke.color
                            && points[0].x == points[1].x =>
                    {
                        marker = Some(points[0].x);
                    }
                    _ => {}
                }
            }
            // 18 个汉字、补至下一制表位及一个带组合音标的字符占用 41 列。
            let expected_x = clip.left() + (41 - offset) as f32 * cell;
            assert!(
                (xs[0] - expected_x).abs() <= 1.0,
                "文件 {:?}，偏移 {offset}，首个 X 位于 {}，预期 {expected_x}，裁切区 {clip:?}，列宽 {cell}",
                file.path(),
                xs[0],
            );
            assert_eq!(clip.right(), ctx.content_rect().right());
            // 最后的半列也要绘入裁切区，误差由字形的像素对齐产生。
            assert!((xs.last().unwrap() + cell) >= clip.right() - 1.0);
            if offset == 0 {
                assert!((marker.unwrap() - expected_x).abs() <= 1.0);
            }
        }
    }

    #[test]
    fn gutter_numbers_stay_consecutive_after_scrolling_and_jumping() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        write!(file, "起始行\r\n{}\n\r结尾", "日志".repeat(160)).unwrap();
        let ctx = egui::Context::default();
        let mut reader = reader_with_line_numbers();
        reader.open(&ctx, file.path().to_owned());
        let numbers = |reader: &mut Reader| {
            ready(&ctx, reader);
            painted_text(&ctx, reader)
                .into_iter()
                .filter_map(|(label, _)| label.parse::<u64>().ok())
                .collect::<Vec<_>>()
        };
        assert_eq!(numbers(&mut reader), [1, 2, 3, 4]);
        reader.navigate(Navigation::HorizontalTo(37));
        assert_eq!(numbers(&mut reader), [1, 2, 3, 4]);
        reader.navigate(Navigation::Rows(1));
        assert_eq!(numbers(&mut reader), [2, 3, 4]);
        reader.navigate(Navigation::Byte(200));
        assert_eq!(numbers(&mut reader), [2, 3, 4]);
        reader.navigate(Navigation::Line(4));
        assert_eq!(numbers(&mut reader), [4]);
    }

    #[test]
    fn gutter_marks_each_provisional_row_and_corrects_it_without_moving_text() {
        use std::{
            io::{Seek, SeekFrom},
            sync::{Mutex, mpsc},
        };

        const FRAGMENT: u64 = 2 << 20;
        const FINAL_ROWS: u64 = 3 << 20;
        let mut file = tempfile::NamedTempFile::new().unwrap();
        // 第一次远跳落在长行中间，视口中只有一个可靠行首；第二次可从三行取得样本。
        file.seek(SeekFrom::Start(FRAGMENT)).unwrap();
        file.write_all(b"fragment\n").unwrap();
        file.seek(SeekFrom::Start(FINAL_ROWS - 1)).unwrap();
        file.write_all(b"\nA\nB\nC").unwrap();

        let (resume, index_permission) = mpsc::channel();
        let index_permission = Mutex::new(Some(index_permission));
        let session = Session::open(file.path().into(), move || {
            // 在第一次索引进度通知处暂停，确保每个状态都能经由真实的绘制入口观察到。
            if thread::current().name() == Some("vast-index")
                && let Some(permission) = index_permission.lock().unwrap().take()
            {
                permission.recv_timeout(Duration::from_secs(10)).unwrap();
            }
        })
        .unwrap();
        let ctx = egui::Context::default();
        let mut reader = reader_with_line_numbers();
        reader.session = Some(session);
        ready(&ctx, &mut reader);
        let check_numbers = |labels: &[(String, Pos2)], first: u64, count: u64, marker: &str| {
            let numbers: Vec<_> = labels
                .iter()
                .filter_map(|(text, pos)| Some((text.parse::<u64>().ok()?, *pos)))
                .collect();
            assert_eq!(
                numbers.iter().map(|(n, _)| *n).collect::<Vec<_>>(),
                (first..first + count).collect::<Vec<_>>()
            );
            let markers: Vec<_> = labels
                .iter()
                .filter(|(text, _)| matches!(text.as_str(), "≈" | "+"))
                .collect();
            if marker.is_empty() {
                assert!(markers.is_empty());
            } else {
                assert_eq!(markers.len(), numbers.len());
                for ((text, mark), (_, number)) in markers.into_iter().zip(numbers) {
                    assert_eq!(text, marker);
                    assert!(mark.x < number.x && (mark.y - number.y).abs() <= 1.0);
                }
            }
        };
        reader.navigate(Navigation::ScrollToByte(FRAGMENT));
        ready(&ctx, &mut reader);
        check_numbers(&painted_text(&ctx, &mut reader), 1, 2, "+");

        reader.navigate(Navigation::ScrollToByte(FINAL_ROWS));
        ready(&ctx, &mut reader);
        let estimate = reader
            .session
            .as_ref()
            .unwrap()
            .view()
            .unwrap()
            .estimated_first_line_number
            .unwrap();
        let approximate = painted_text(&ctx, &mut reader);
        check_numbers(&approximate, estimate, 3, "≈");
        resume.send(()).unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        let corrected = loop {
            let labels = painted_text(&ctx, &mut reader);
            if reader
                .session
                .as_ref()
                .unwrap()
                .view()
                .unwrap()
                .first_line_number
                .is_some()
            {
                break labels;
            }
            assert!(Instant::now() < deadline, "等待视口行号校正超时");
            thread::sleep(Duration::from_millis(1));
        };
        check_numbers(&corrected, 3, 3, "");
        for row in ["A", "B", "C"] {
            let before = approximate.iter().find(|(label, _)| label == row).unwrap();
            let after = corrected.iter().find(|(label, _)| label == row).unwrap();
            assert_eq!(before.1, after.1);
        }
    }

    #[test]
    fn horizontal_input_scrolls_long_lines_below_a_short_first_line() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        let long = "0123456789abcdef".repeat(64);
        write!(file, "a\n{long}\n{long}").unwrap();
        let ctx = egui::Context::default();
        let mut reader = Reader::default();
        reader.open(&ctx, file.path().to_owned());
        ready(&ctx, &mut reader);

        let wheel = |delta, modifiers| egui::RawInput {
            events: vec![
                egui::Event::PointerMoved(Pos2::new(420.0, 200.0)),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta,
                    modifiers,
                },
            ],
            ..Default::default()
        };
        let offset = |reader: &Reader| {
            reader
                .session
                .as_ref()
                .unwrap()
                .view()
                .unwrap()
                .horizontal_offset
        };
        frame(
            &ctx,
            &mut reader,
            wheel(egui::vec2(-24.0, 0.0), Modifiers::NONE),
        );
        ready(&ctx, &mut reader);
        let first = offset(&reader);
        assert!(first > 0);
        frame(
            &ctx,
            &mut reader,
            wheel(egui::vec2(0.0, -32.0), Modifiers::SHIFT),
        );
        ready(&ctx, &mut reader);
        assert!(offset(&reader) > first);
        let after_wheel = offset(&reader);

        let size = ctx.content_rect().size();
        let output = scroll_frame(&ctx, &mut reader, size, vec![]);
        let start = thumb_in_area(&output, painted_thumb_areas(&output)[0].unwrap()).center();
        let right = Pos2::new(780.0, start.y);
        drag_primary(&ctx, &mut reader, start, right);
        ready(&ctx, &mut reader);
        let view = reader.session.as_ref().unwrap().view().unwrap();
        assert!(view.horizontal_offset > after_wheel);
        assert_eq!(view.anchor, 0);
        assert!(view.rows[0].text.is_empty());
        for row in &view.rows[1..] {
            assert!(!row.text.is_empty());
            assert!(long[view.horizontal_offset as usize..].starts_with(&row.text));
        }
        let after_drag = view.horizontal_offset;
        drag_primary(&ctx, &mut reader, right, Pos2::new(360.0, right.y));
        ready(&ctx, &mut reader);
        let prior = offset(&reader);
        assert!((1..after_drag).contains(&prior));
        frame(
            &ctx,
            &mut reader,
            egui::RawInput {
                events: vec![key_event(Key::ArrowLeft, Modifiers::NONE)],
                ..Default::default()
            },
        );
        ready(&ctx, &mut reader);
        assert_eq!(offset(&reader), prior - 1);
    }

    #[test]
    fn dropped_file_keyboard_and_jump_use_the_same_document() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all("A\t中\r\nB\nC".as_bytes()).unwrap();
        let ctx = egui::Context::default();
        let mut reader = Reader::default();
        frame(
            &ctx,
            &mut reader,
            egui::RawInput {
                dropped_files: vec![egui::DroppedFile {
                    path: Some(file.path().to_owned()),
                    ..Default::default()
                }],
                ..Default::default()
            },
        );
        ready(&ctx, &mut reader);
        let first = &reader.session.as_ref().unwrap().view().unwrap().rows[0];
        assert_eq!(first.text, "A   中");
        assert_eq!(target_character(first, Some(7), 3), Some(4));
        assert_eq!(target_character(first, Some(7), 6), Some(5));
        frame(&ctx, &mut reader, wheel_input(-4.0));
        ready(&ctx, &mut reader);
        assert_eq!(reader.displayed_inset, 4.0);
        assert_eq!(reader.session.as_ref().unwrap().view().unwrap().anchor, 0);
        frame(&ctx, &mut reader, wheel_input(6.0));
        ready(&ctx, &mut reader);
        assert_eq!(reader.displayed_inset, 0.0);
        frame(
            &ctx,
            &mut reader,
            egui::RawInput {
                events: vec![key_event(Key::ArrowDown, Modifiers::NONE)],
                ..Default::default()
            },
        );
        ready(&ctx, &mut reader);
        assert_eq!(reader.session.as_ref().unwrap().view().unwrap().anchor, 7);
        frame(
            &ctx,
            &mut reader,
            egui::RawInput {
                events: vec![key_event(Key::G, Modifiers::COMMAND)],
                ..Default::default()
            },
        );
        assert!(ctx.memory(|memory| memory.has_focus(egui::Id::new(JUMP_FIELD_ID))));
        frame(
            &ctx,
            &mut reader,
            egui::RawInput {
                events: vec![
                    egui::Event::Text(":3".to_owned()),
                    key_event(Key::Enter, Modifiers::NONE),
                ],
                ..Default::default()
            },
        );
        ready(&ctx, &mut reader);
        assert_eq!(reader.session.as_ref().unwrap().view().unwrap().anchor, 0);
        assert_eq!(reader.marked_byte(), Some(9), "短文件跳行后应标记目标行");
    }

    /// 用真实滚轮事件驱动正常会话；两个采样阶段分别统计更新后视口的 CPU 帧时间和导航延迟。
    #[test]
    #[ignore = "写入 512 MiB 临时文件，并测量预热缓存下的发布构建"]
    fn measure_scrolling_frames() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        let block = (0..8192)
            .map(|id| format!("{id:08}  索引构建与滚动同时执行。 UTF-8 text mixed with ASCII.\n"))
            .collect::<String>();
        let length: usize = 512 << 20;
        let mut written = 0;
        while written < length {
            let count = (length - written).min(block.len());
            file.write_all(&block.as_bytes()[..count]).unwrap();
            written += count;
        }
        file.as_file().sync_all().unwrap();
        let ctx = egui::Context::default();
        let mut reader = Reader::new(&ctx, Some(file.path().to_path_buf()));
        ready(&ctx, &mut reader);
        for indexing in [true, false] {
            let deadline = Instant::now() + Duration::from_secs(60);
            if !indexing {
                while !reader.session.as_ref().unwrap().progress().complete {
                    assert!(Instant::now() < deadline, "等待索引完成超时");
                    thread::sleep(Duration::from_millis(1));
                }
            }
            let mut frame_times = Vec::new();
            let mut navigation_times = Vec::new();
            for _ in 0..256 {
                let start = Instant::now();
                let session = reader.session.as_ref().unwrap();
                let prior_anchor = session.view().unwrap().anchor;
                if indexing && session.progress().complete {
                    break;
                }
                frame(&ctx, &mut reader, wheel_input(-45.0));
                let session = reader.session.as_mut().unwrap();
                while session.is_loading() {
                    assert!(Instant::now() < deadline, "等待读取视口超时");
                    session.poll();
                    thread::yield_now();
                }
                assert!(session.error().is_none(), "{:?}", session.error());
                assert!(
                    session.view().unwrap().anchor > prior_anchor,
                    "滚轮事件未移动视口"
                );
                if indexing && session.progress().complete {
                    break;
                }
                let render_start = Instant::now();
                frame(&ctx, &mut reader, egui::RawInput::default());
                frame_times.push(render_start.elapsed());
                navigation_times.push(start.elapsed());
            }
            assert!(frame_times.len() >= 32, "有效滚动样本不足");
            frame_times.sort_unstable();
            navigation_times.sort_unstable();
            let count = frame_times.len();
            let p95 = (count * 95).div_ceil(100) - 1;
            println!(
                "{}，{count} 次滚动，排版和网格生成 P95 {:?}，滚轮至新网格 P95 {:?}",
                if indexing {
                    "建索引期间"
                } else {
                    "索引完成后"
                },
                frame_times[p95],
                navigation_times[p95]
            );
        }
    }
}
