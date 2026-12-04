//! 工作区按窗格隔离文档与终端，统一协调布局、焦点、状态栏和原生窗口操作。
mod departure;
mod divider;
use departure::{TerminalAction, TerminalConfirmation};
mod keyboard;
mod menu;
mod open;
mod tree_actions;
pub(super) use menu::{PaneCommand, scroll_menu, window_menu};

use std::{
    collections::{BTreeMap, VecDeque},
    path::PathBuf,
};

use eframe::egui::{self, Pos2, UiBuilder};
use vast::Session;

use super::{
    Reader, STATUS_BAR_HEIGHT,
    file_actions::{self, OpenTarget},
    folder_tree::FolderTree,
    split::{Direction, PaneId, SplitLayout},
    status,
    terminal::TerminalPane,
};
use crate::window::StartupWindow;

pub(super) enum Pane {
    Document(Box<Reader>),
    Terminal(Box<TerminalPane>),
}

impl Pane {
    /// 草稿创建失败时把错误留在原窗格，避免在布局中留下空分区。
    fn new_untitled(ctx: &egui::Context) -> Result<Self, String> {
        let mut reader = Reader::default();
        reader.start_untitled(ctx);
        match reader.notifications.message.take() {
            Some(error) => Err(error),
            None => Ok(Self::Document(Box::new(reader))),
        }
    }

    /// 在替换原窗格之前完成终端启动，失败时保留所选目录供界面提示。
    fn open_terminal(ctx: &egui::Context, directory: &std::path::Path) -> Result<Self, String> {
        TerminalPane::start(ctx, directory)
            .map(|terminal| Self::Terminal(Box::new(terminal)))
            .map_err(|error| format!("无法在 {} 打开终端：{error}", directory.display()))
    }

    fn reader(&self) -> Option<&Reader> {
        match self {
            Self::Document(reader) => Some(reader),
            Self::Terminal(_) => None,
        }
    }

    fn reader_mut(&mut self) -> Option<&mut Reader> {
        match self {
            Self::Document(reader) => Some(reader),
            Self::Terminal(_) => None,
        }
    }

    fn has_dialog(&self) -> bool {
        self.reader()
            .is_some_and(|reader| reader.files.has_dialog())
    }

    /// 只有活动窗格接收键盘，已展开的终端菜单优先接收按键。
    fn show(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        id: PaneId,
        active: bool,
        is_split: bool,
    ) -> Option<PaneCommand> {
        match self {
            Self::Document(reader) => {
                reader.is_active = active;
                reader.can_close_split = is_split;
                reader.show_pane(ctx, ui, id);
                if active {
                    reader.pane_command.take()
                } else {
                    None
                }
            }
            Self::Terminal(terminal) => {
                let input = active && ui.is_enabled() && !egui::Popup::is_any_open(ui.ctx());
                let response = terminal.show(ui, input);
                let mut command = None;
                response.context_menu(|ui| {
                    scroll_menu(ui, |ui| {
                        command = window_menu(ui, is_split);
                        let keys = ctx.format_shortcut(&TerminalPane::find_shortcut());
                        if ui
                            .add(egui::Button::new("Find…").shortcut_text(keys))
                            .clicked()
                        {
                            terminal.open_find(ctx);
                            ui.close();
                        }
                        Reader::theme_menu(ui);
                    });
                });
                command
            }
        }
    }
}

pub(crate) struct Workspace {
    startup: StartupWindow,
    pub(super) panes: BTreeMap<PaneId, Pane>,
    pub(super) layout: SplitLayout,
    pub(super) active: PaneId,
    folder: Option<FolderTree>,
    tree_task: Option<tree_actions::TreeTask>,
    folder_divider: open::FolderDivider,
    // 原生退出依次询问有在途任务或修改的窗格；取消时所有文档仍在。
    remaining_on_quit: Option<VecDeque<PaneId>>,
    divider_drag: Option<divider::DividerDrag>,
    last_divider_click: Option<divider::DividerClick>,
    quit_confirmed: bool,
    terminal_notice: Option<String>,
    terminal_confirmation: Option<TerminalConfirmation>,
    pending_file: Option<open::PendingFile>,
    displayed_terminal_title: Option<String>,
}

impl Workspace {
    /// 在一个原生窗口中创建首个文档，并为整个窗口安装字体和主题。
    pub(crate) fn new_window(
        ctx: &egui::Context,
        initial_path: Option<PathBuf>,
        startup: StartupWindow,
    ) -> Self {
        Reader::apply_theme(ctx, egui::ThemePreference::Dark);
        Self {
            startup,
            ..Self::new(ctx, initial_path)
        }
    }

    /// 独立窗口启动失败时在可继续使用的草稿中显示错误。
    pub(crate) fn new_terminal_window(
        ctx: &egui::Context,
        directory: PathBuf,
        startup: StartupWindow,
    ) -> Self {
        Reader::apply_theme(ctx, egui::ThemePreference::Dark);
        let mut window = match Pane::open_terminal(ctx, &directory) {
            Ok(pane) => {
                let mut window = Self::with_pane(pane);
                if let Err(error) = super::fonts::install_fonts(ctx) {
                    window.report_error(ctx, error.to_string());
                }
                window
            }
            Err(error) => {
                let mut window = Self::new(ctx, None);
                window.report_error(ctx, error);
                window
            }
        };
        window.startup = startup;
        window
    }

    pub(super) fn new(ctx: &egui::Context, initial_path: Option<PathBuf>) -> Self {
        let (file, folder) = match initial_path {
            Some(path) if path.is_dir() => (None, Some(path)),
            file => (file, None),
        };
        let mut window = Self::with_pane(Pane::Document(Box::new(Reader::new(ctx, file))));
        if let Some(folder) = folder {
            window.open_folder(ctx, folder, None);
        }
        window
    }

    fn with_pane(pane: Pane) -> Self {
        Self {
            startup: StartupWindow::default(),
            panes: BTreeMap::from([(PaneId::ROOT, pane)]),
            layout: SplitLayout::default(),
            active: PaneId::ROOT,
            folder: None,
            tree_task: None,
            folder_divider: Default::default(),
            remaining_on_quit: None,
            divider_drag: None,
            last_divider_click: None,
            quit_confirmed: false,
            terminal_notice: None,
            terminal_confirmation: None,
            pending_file: None,
            displayed_terminal_title: None,
        }
    }

    fn active_pane(&mut self) -> &mut Pane {
        self.panes.get_mut(&self.active).expect("活动窗格必须存在")
    }

    /// 切换输入目标时保留文档光标与选区，撤销旧窗格尚未完成的输入和剪贴板操作。
    fn activate(&mut self, ctx: &egui::Context, id: PaneId) {
        if self.active == id {
            return;
        }
        if let Some(previous) = self.active_pane().reader_mut() {
            previous.close_find(ctx);
            previous.close_jump(ctx);
            previous.editor.suspend_input();
            previous.editor.cancel_clipboard_read();
        }
        if let Pane::Terminal(previous) = self.active_pane() {
            previous.close_find(ctx);
        }
        egui::Popup::close_all(ctx);
        self.active = id;
        if let Some(reader) = self.active_pane().reader_mut() {
            reader.files.invalidate_title();
            reader.focus_editor_on_load = true;
        }
        ctx.request_repaint();
    }

    fn split(&mut self, ctx: &egui::Context, direction: Direction) {
        let pane = match &self.panes[&self.active] {
            Pane::Document(_) => Pane::new_untitled(ctx),
            Pane::Terminal(terminal) => terminal
                .launch_directory()
                .and_then(|directory| TerminalPane::start(ctx, &directory))
                .map(|terminal| Pane::Terminal(Box::new(terminal)))
                .map_err(|error| format!("无法拆分终端：{error}")),
        };
        match pane {
            Ok(pane) => self.insert_split(ctx, direction, pane),
            Err(error) => self.report_error(ctx, error),
        }
    }

    /// 只把就绪的内容插入活动窗格旁边，使取消或失败的打开操作保留原布局。
    fn insert_split(&mut self, ctx: &egui::Context, direction: Direction, pane: Pane) {
        let id = self
            .layout
            .split(self.active, direction)
            .expect("活动窗格必须可拆分");
        self.panes.insert(id, pane);
        self.activate(ctx, id);
    }

    fn report_error(&mut self, ctx: &egui::Context, error: String) {
        match self.active_pane() {
            Pane::Document(reader) => reader.notifications.message = Some(error),
            Pane::Terminal(_) => self.terminal_notice = Some(error),
        }
        ctx.request_repaint();
    }

    /// 先建立新会话，只有成功后才释放原文档或原终端。
    pub(super) fn start_terminal(&mut self, ctx: &egui::Context, directory: PathBuf) {
        self.request_terminal_action(ctx, TerminalAction::OpenTerminal(directory));
    }

    /// 在打开位置分流前确定工作目录，四向分屏和独立窗口沿用同一选择。
    fn terminal_directory(&self) -> std::io::Result<PathBuf> {
        match &self.panes[&self.active] {
            Pane::Document(reader) => {
                reader.terminal_directory(self.folder.as_ref().map(FolderTree::root))
            }
            Pane::Terminal(terminal) => terminal.launch_directory(),
        }
    }

    /// 从活动窗格启动终端，只有在当前位置打开时才需确认离开。
    fn open_terminal(&mut self, ctx: &egui::Context, target: OpenTarget) {
        let directory = match self.terminal_directory() {
            Ok(directory) => directory,
            Err(error) => {
                self.report_error(ctx, format!("无法确定终端目录：{error}"));
                return;
            }
        };
        match target {
            OpenTarget::CurrentWindow => self.start_terminal(ctx, directory),
            OpenTarget::NewWindow => {
                if let Err(error) = crate::window::open_terminal_window(ctx, &directory) {
                    self.report_error(ctx, format!("无法打开独立终端窗口：{error}"));
                }
            }
            OpenTarget::Split(direction) => match Pane::open_terminal(ctx, &directory) {
                Ok(pane) => self.insert_split(ctx, direction, pane),
                Err(error) => self.report_error(ctx, error),
            },
        }
    }

    fn replace_with_terminal(&mut self, ctx: &egui::Context, directory: PathBuf) {
        match Pane::open_terminal(ctx, &directory) {
            Ok(pane) => {
                *self.active_pane() = pane;
                ctx.request_repaint();
            }
            Err(error) => self.report_error(ctx, error),
        }
    }

    fn close_split(&mut self, ctx: &egui::Context) {
        let closed = self.active;
        if let Some(sibling) = self.layout.close(closed) {
            self.activate(ctx, sibling);
            self.panes.remove(&closed);
        }
    }

    fn execute(&mut self, ctx: &egui::Context, command: PaneCommand) {
        match command {
            PaneCommand::Split(direction) => self.split(ctx, direction),
            PaneCommand::Close => {
                if let Some(reader) = self.active_pane().reader_mut() {
                    reader.request_close(ctx);
                } else {
                    self.request_terminal_action(ctx, TerminalAction::CloseSplit);
                }
            }
            PaneCommand::OpenTerminal(target) => self.open_terminal(ctx, target),
            PaneCommand::NewWindow => {
                if let Err(error) = crate::window::open_new_window(ctx, None) {
                    self.report_error(ctx, format!("无法打开新窗口：{error}"));
                }
            }
            PaneCommand::OpenFile(target) => {
                self.accept_picker(ctx, target, file_actions::choose_open_path());
            }
            #[cfg(not(target_os = "macos"))]
            PaneCommand::OpenFolder(target) => {
                self.accept_picker(ctx, target, Ok(file_actions::choose_open_folder()));
            }
            PaneCommand::OpenPath(path) => self.open_current_path(ctx, path),
        }
    }

    /// 最后一次键盘输入先提交给文档，再判断是否需要拦截原生关闭事件。
    fn handle_native_close(&mut self, ctx: &egui::Context) {
        if self.quit_confirmed || !ctx.input(|i| i.viewport().close_requested()) {
            return;
        }
        if self.has_modal() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            return;
        }
        // 先询问活动窗格；一处取消即可保留全部窗格及已经获准关闭的终端任务。
        let pending: VecDeque<_> = std::iter::once(self.active)
            .chain(self.panes.keys().copied().filter(|&id| id != self.active))
            .filter(|id| match &self.panes[id] {
                Pane::Document(reader) => reader.needs_close_confirmation(),
                Pane::Terminal(terminal) => !matches!(terminal.has_running_task(), Ok(false)),
            })
            .collect();
        if !pending.is_empty() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.remaining_on_quit = Some(pending);
            self.confirm_next_pane(ctx);
        }
    }

    fn finish_close(&mut self, ctx: &egui::Context) {
        match self
            .active_pane()
            .reader_mut()
            .and_then(|r| r.files.take_close_decision())
        {
            Some(false) => {
                self.remaining_on_quit = None;
                ctx.request_repaint();
            }
            Some(true) if self.remaining_on_quit.is_some() => self.confirm_next_pane(ctx),
            Some(true) => self.close_split(ctx),
            None => {}
        }
    }

    fn confirm_next_pane(&mut self, ctx: &egui::Context) {
        while let Some(next) = self
            .remaining_on_quit
            .as_mut()
            .and_then(VecDeque::pop_front)
        {
            let warning = match &self.panes[&next] {
                Pane::Terminal(terminal) => match TerminalConfirmation::warning(terminal) {
                    Some(message) => Some(TerminalConfirmation {
                        action: TerminalAction::Quit,
                        message,
                    }),
                    None => continue,
                },
                Pane::Document(_) => None,
            };
            self.activate(ctx, next);
            self.terminal_confirmation = warning;
            if let Some(reader) = self.active_pane().reader_mut() {
                reader.request_close(ctx);
            }
            ctx.request_repaint();
            return;
        }
        self.remaining_on_quit = None;
        self.quit_confirmed = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    /// 弹出菜单可能横跨几个窗格，只有编辑区本层的按压或文件拖放才切换文档。
    fn activation_point(&self, ui: &egui::Ui) -> Option<Pos2> {
        if self.has_modal() {
            return None;
        }
        let point = ui.input(|i| {
            if !i.raw.dropped_files.is_empty() {
                i.pointer.hover_pos()
            } else {
                i.events.iter().rev().find_map(|event| match event {
                    egui::Event::PointerButton {
                        pos, pressed: true, ..
                    } => Some(*pos),
                    _ => None,
                })
            }
        })?;
        (ui.ctx().layer_id_at(point) == Some(ui.layer_id())).then_some(point)
    }

    pub(super) fn show(&mut self, ctx: &egui::Context) {
        self.poll_open_file(ctx);
        for reader in self.panes.values_mut().filter_map(Pane::reader_mut) {
            reader.poll_document(ctx);
        }
        let mut command = None;
        egui::CentralPanel::default()
            .frame(egui::Frame::central_panel(&ctx.style()).inner_margin(0))
            .show(ctx, |ui| {
                let bounds = ui.available_rect_before_wrap();
                let is_split = self.layout.is_split();
                let has_status = is_split
                    || match &self.panes[&self.active] {
                        Pane::Terminal(_) => true,
                        Pane::Document(reader) => {
                            reader.documents.media().is_some()
                                || reader
                                    .documents
                                    .display()
                                    .and_then(Session::length)
                                    .is_some()
                        }
                    };
                let bottom = if has_status {
                    (bounds.bottom() - STATUS_BAR_HEIGHT).max(bounds.top())
                } else {
                    bounds.bottom()
                };
                // 先给公共状态栏留出整行，再划分目录树和窗格的绘制与交互区域。
                let body = bounds.with_max_y(bottom);
                let mut body_ui =
                    ui.new_child(UiBuilder::new().id_salt("工作区内容").max_rect(body));
                body_ui.shrink_clip_rect(body);
                let folder_rect = self.show_folder(&mut body_ui).map(|folder| {
                    command = folder.inner.map(PaneCommand::OpenPath);
                    folder.response.rect
                });
                let content = body_ui.available_rect_before_wrap();
                let (rects, divider_input) = self.resize_panes(ctx, content);
                let keep_focus = if divider_input
                    && self.panes[&self.active]
                        .reader()
                        .is_none_or(|r| r.editor.active)
                {
                    ctx.memory(|memory| memory.focused())
                } else {
                    None
                };
                if let Some(id) = self.activation_point(ui).and_then(|p| rects.pane_at(p)) {
                    self.activate(ctx, id);
                }
                if !self.has_modal() && !egui::Popup::is_any_open(ctx) {
                    match keyboard::shortcut(ctx, is_split) {
                        Some(keyboard::Action::Split(direction)) => {
                            command = Some(PaneCommand::Split(direction));
                        }
                        Some(keyboard::Action::Focus(direction)) => {
                            if let Some(id) = rects.neighbor(self.active, direction) {
                                self.activate(ctx, id);
                            }
                        }
                        None => {}
                    }
                }
                let has_window_modal = self.has_window_modal();
                for (id, rect) in rects.panes {
                    let content = self.panes.get_mut(&id).expect("布局窗格必须存在");
                    let active = id == self.active;
                    let mut pane = ui.new_child(UiBuilder::new().id_salt(id).max_rect(rect));
                    pane.shrink_clip_rect(rect);
                    if has_window_modal {
                        pane.disable();
                    }
                    if let Some(selected) = content.show(ctx, &mut pane, id, active, is_split) {
                        command = Some(selected);
                    }
                }
                for divider in rects.dividers {
                    divider.show_handle(ui, self.divider_drag);
                }
                if let Some(rect) = folder_rect {
                    self.folder_divider
                        .show_handle(&body_ui, rect, !self.has_modal());
                }
                if has_status {
                    let bar = bounds.with_min_y(bottom);
                    if has_window_modal {
                        ui.disable();
                    }
                    match self.active_pane() {
                        Pane::Document(reader) => {
                            if reader.jump.is_open || reader.files.has_dialog() {
                                ui.disable();
                            }
                            reader.show_status_bar(ui, bar);
                        }
                        Pane::Terminal(terminal) => status::terminal_bar(ui, bar, terminal),
                    }
                }
                // egui 默认在点击正文以外的位置时失焦；调整布局后仍在原文档继续输入。
                if let Some(id) = keep_focus {
                    ctx.memory_mut(|memory| memory.request_focus(id));
                }
            });
        if let Some(command) = command {
            self.execute(ctx, command);
        }
        self.update_tree_actions(ctx);
        self.handle_native_close(ctx);
        if let Some(reader) = self.active_pane().reader_mut() {
            reader.confirm_departure(ctx);
            // 放弃修改的决定在模态框关闭的这一帧生效，下一次输入可能已经属于其他窗格。
            if let Some(command) = reader.pane_command.take() {
                self.execute(ctx, command);
            }
        }
        self.finish_close(ctx);
        self.confirm_terminal_action(ctx);
        // 正文与状态栏均已绘制，再切换到本帧就绪的预览。
        for reader in self.panes.values_mut().filter_map(Pane::reader_mut) {
            reader.poll_json(ctx);
        }
        // 目录窗口在切换根目录时设置标题；单独打开的文件和终端才跟随活动窗格。
        if self.folder.is_none() {
            match self.panes.get_mut(&self.active).expect("活动窗格必须存在") {
                Pane::Document(reader) => {
                    self.displayed_terminal_title = None;
                    reader.update_title(ctx);
                }
                Pane::Terminal(terminal) => {
                    let title = terminal.title();
                    if self.displayed_terminal_title.as_deref() != Some(title) {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.into()));
                        self.displayed_terminal_title = Some(title.into());
                    }
                }
            }
        }
        if let Some(message) = &self.terminal_notice {
            let notice = egui::Modal::new(egui::Id::new("终端操作提示")).show(ctx, |ui| {
                ui.label(message);
                ui.button("关闭").clicked()
            });
            if notice.inner || notice.should_close() {
                self.terminal_notice = None;
            }
        }
    }
}

impl eframe::App for Workspace {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.startup.initialize(ctx);
        self.show(ctx);
    }
}

// 单文档回归测试也从完整工作区入口绘制，直接检查活动窗格中的编辑状态。
#[cfg(test)]
impl std::ops::Deref for Workspace {
    type Target = Reader;

    fn deref(&self) -> &Reader {
        self.panes[&self.active].reader().expect("测试需要活动文档")
    }
}

#[cfg(test)]
impl std::ops::DerefMut for Workspace {
    fn deref_mut(&mut self) -> &mut Reader {
        self.active_pane().reader_mut().expect("测试需要活动文档")
    }
}

#[cfg(test)]
impl Default for Workspace {
    fn default() -> Self {
        Self::with_pane(Pane::Document(Box::default()))
    }
}
