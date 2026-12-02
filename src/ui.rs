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
mod terminal;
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
        let Some(view) = self.documents.display().and_then(Session::view) else {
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
            .documents
            .display()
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

        let Some(session) = self.documents.display() else {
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
        if let Some(session) = self.documents.display_mut() {
            session.request_highlight(visible_rows);
        }
        let Some(session) = self.documents.display() else {
            return;
        };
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
            if let Some(session) = self.documents.display_mut() {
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
        if let Some(session) = self.documents.display_mut() {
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
mod tests;
