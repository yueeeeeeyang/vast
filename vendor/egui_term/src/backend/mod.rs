#[cfg(any(windows, test))]
mod directory_report;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod locale;
mod progress;
mod reporting_pty;
mod scrollback;
mod search;
pub mod settings;
mod shell_activity;
pub use progress::{TerminalProgress, TERMINAL_PROGRESS_TIMEOUT};
pub use scrollback::Scrollback;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod unix_directory;

use crate::types::Size;
use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::{Dimensions, Indexed, Scroll};
use alacritty_terminal::index::{Column, Direction, Line, Point, Side};
use alacritty_terminal::selection::{
    Selection, SelectionRange, SelectionType as AlacrittySelectionType,
};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::search::{Match, RegexIter, RegexSearch};
use alacritty_terminal::term::{
    self, cell::Cell, test::TermSize, viewport_to_point, Term, TermMode,
};
use alacritty_terminal::tty;
use egui::Modifiers;
use settings::BackendSettings;
use std::borrow::Cow;
use std::cmp::min;
use std::io::Result;
use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

pub type TerminalMode = TermMode;
#[derive(Debug)]
pub enum PtyEvent {
    ChildExit(i32),
    Exit,
    Error(String),
    WorkingDirectory(std::path::PathBuf),
    CommandExecuted(String),
}
pub type SelectionType = AlacrittySelectionType;

#[derive(Debug, Clone)]
pub enum BackendCommand {
    Write(Vec<u8>),
    Scroll(i32),
    Resize(Size, Size),
    SelectStart(SelectionType, f32, f32),
    SelectUpdate(f32, f32),
    ProcessLink(LinkAction, Point),
    MouseReport(MouseButton, Modifiers, Point, bool),
}

#[derive(Debug, Clone)]
pub enum MouseMode {
    Sgr,
    Normal(bool),
}

impl From<TermMode> for MouseMode {
    fn from(term_mode: TermMode) -> Self {
        if term_mode.contains(TermMode::SGR_MOUSE) {
            MouseMode::Sgr
        } else if term_mode.contains(TermMode::UTF8_MOUSE) {
            MouseMode::Normal(true)
        } else {
            MouseMode::Normal(false)
        }
    }
}

#[derive(Debug, Clone)]
pub enum MouseButton {
    LeftButton = 0,
    MiddleButton = 1,
    RightButton = 2,
    LeftMove = 32,
    MiddleMove = 33,
    RightMove = 34,
    NoneMove = 35,
    ScrollUp = 64,
    ScrollDown = 65,
    Other = 99,
}

#[derive(Debug, Clone)]
pub enum LinkAction {
    Clear,
    Hover,
    Open,
}

#[derive(Clone, Copy, Debug)]
pub struct TerminalSize {
    pub cell_width: u16,
    pub cell_height: u16,
    num_cols: u16,
    num_lines: u16,
    layout_size: Size,
}

impl Default for TerminalSize {
    fn default() -> Self {
        Self {
            cell_width: 1,
            cell_height: 1,
            num_cols: 80,
            num_lines: 50,
            layout_size: Size::default(),
        }
    }
}

impl Dimensions for TerminalSize {
    fn total_lines(&self) -> usize {
        self.screen_lines()
    }

    fn screen_lines(&self) -> usize {
        self.num_lines as usize
    }

    fn columns(&self) -> usize {
        self.num_cols as usize
    }

    fn last_column(&self) -> Column {
        Column(self.num_cols as usize - 1)
    }

    fn bottommost_line(&self) -> Line {
        Line(self.num_lines as i32 - 1)
    }
}

impl From<TerminalSize> for WindowSize {
    fn from(size: TerminalSize) -> Self {
        Self {
            num_lines: size.num_lines,
            num_cols: size.num_cols,
            cell_width: size.cell_width,
            cell_height: size.cell_height,
        }
    }
}

pub struct TerminalBackend {
    pty_id: u32,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    default_shell: bool,
    url_regex: RegexSearch,
    search: Option<search::GridSearch>,
    term: Arc<FairMutex<Term<EventProxy>>>,
    size: TerminalSize,
    events: EventProxy,
    #[cfg(unix)]
    controller: std::fs::File,
    last_content: RenderableContent,
}

impl TerminalBackend {
    pub fn new(
        app_context: egui::Context,
        pty_event_proxy_sender: Sender<PtyEvent>,
        settings: BackendSettings,
    ) -> Result<Self> {
        let mut env = settings.env;
        env.insert("TERM".into(), "xterm-256color".into());
        env.insert("COLORTERM".into(), "truecolor".into());
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let env = {
            let mut env = env;
            match locale::utf8_overrides(&env) {
                Ok(overrides) => env.extend(overrides),
                Err(warning) => pty_event_proxy_sender
                    .send(PtyEvent::Error(warning.into()))
                    .map_err(|error| std::io::Error::new(std::io::ErrorKind::BrokenPipe, error))?,
            }
            env
        };
        let pty_config = tty::Options {
            shell: settings.shell.map(|program| {
                // ConPTY 只转义参数，程序名需单独加引号以支持带空格的系统目录。
                #[cfg(windows)]
                let program = format!(r#""{program}""#);
                tty::Shell::new(program, settings.args)
            }),
            #[cfg(windows)]
            escape_args: true,
            env,
            working_directory: settings.working_directory,
            ..tty::Options::default()
        };
        let config = term::Config::default();
        let terminal_size = TerminalSize::default();
        #[cfg(unix)]
        let master_replacement = std::fs::File::open("/dev/null")?;
        let pty = tty::new(&pty_config, terminal_size.into(), std::process::id().into())?;
        #[cfg(unix)]
        let controller = pty.file().try_clone()?;
        #[cfg(not(windows))]
        let pty_id = pty.child().id();
        #[cfg(windows)]
        let pty_id = pty
            .child_watcher()
            .pid()
            .ok_or(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "Failed to get child process ID",
            ))?
            .into();
        let event_proxy = EventProxy {
            progress: Arc::default(),
            modified_return: Arc::default(),
            search_dirty: Arc::default(),
            context: app_context,
            events: pty_event_proxy_sender,
            commands: Arc::default(),
            exited: Arc::default(),
            shell_activity: Arc::default(),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            directory_observer: Arc::default(),
        };
        let term = Term::new(config, &terminal_size, event_proxy.clone());
        let initial_content = RenderableContent::default();
        let term = Arc::new(FairMutex::new(term));
        let pty = reporting_pty::ReportingPty::new(
            pty,
            event_proxy.clone(),
            #[cfg(unix)]
            master_replacement,
        );
        let pty_event_loop = EventLoop::new(term.clone(), event_proxy.clone(), pty, true, false)?;
        event_proxy
            .commands
            .set(pty_event_loop.channel())
            .ok()
            .expect("新终端的命令通道只初始化一次");
        let url_regex = RegexSearch::new(r#"(ipfs:|ipns:|magnet:|mailto:|gemini://|gopher://|https://|http://|news:|file://|git://|ssh:|ftp://)[^\u{0000}-\u{001F}\u{007F}-\u{009F}<>"\s{-}\^⟨⟩`]+"#).unwrap();
        // 让回收线程持有事件循环返回的 PTY，避免等待子进程退出时阻塞界面。
        let observer = event_proxy.clone();
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let default_shell = pty_config.shell.is_none();
        std::thread::Builder::new()
            .name(format!("vast-pty-{pty_id}"))
            .spawn(move || {
                let event_loop = pty_event_loop.spawn();
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                unix_directory::observe(
                    pty_id,
                    pty_config.working_directory,
                    default_shell,
                    &observer,
                    &event_loop,
                );
                let result = event_loop.join();
                if !observer.exited.swap(true, Ordering::AcqRel) {
                    observer.publish(PtyEvent::Error("终端读取进程意外停止".into()));
                }
                drop(result);
            })?;

        Ok(Self {
            pty_id,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            default_shell,
            url_regex,
            search: None,
            term: term.clone(),
            size: terminal_size,
            events: event_proxy,
            #[cfg(unix)]
            controller,
            last_content: initial_content,
        })
    }

    /// 新开窗格时查询 Shell 的实际目录，避免用户刚执行 cd 而目录观察线程尚未刷新。
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn shell_directory(&self) -> std::io::Result<Option<std::path::PathBuf>> {
        if self.events.exited.load(Ordering::Acquire) {
            return Ok(None);
        }
        match unix_directory::shell_directory(self.pty_id, self.default_shell) {
            Err(error) if matches!(error.raw_os_error(), Some(libc::ESRCH | libc::ENOENT)) => {
                Ok(None)
            }
            result => result,
        }
    }

    pub fn process_command(&mut self, cmd: BackendCommand) {
        let term = self.term.clone();
        let mut term = term.lock();
        match cmd {
            BackendCommand::Write(input) => {
                if !input.is_empty() && !self.exited() {
                    self.events.shell_activity.submitted_input(&input);
                    self.write(input);
                    term.scroll_display(Scroll::Bottom);
                }
            }
            BackendCommand::Scroll(delta) => {
                self.scroll(&mut term, delta);
            }
            BackendCommand::Resize(layout_size, font_size) => {
                self.resize(&mut term, layout_size, font_size);
            }
            BackendCommand::SelectStart(selection_type, x, y) => {
                self.start_selection(&mut term, selection_type, x, y);
            }
            BackendCommand::SelectUpdate(x, y) => {
                self.update_selection(&mut term, x, y);
            }
            BackendCommand::ProcessLink(link_action, point) => {
                self.process_link_action(&term, link_action, point);
            }
            BackendCommand::MouseReport(button, modifiers, point, pressed) => {
                self.process_mouse_report(button, modifiers, point, pressed);
            }
        };
    }

    pub fn selection_point(
        x: f32,
        y: f32,
        terminal_size: &TerminalSize,
        display_offset: usize,
    ) -> Point {
        let col = (x as usize) / (terminal_size.cell_width as usize);
        let col = min(Column(col), Column(terminal_size.num_cols as usize - 1));

        let line = (y as usize) / (terminal_size.cell_height as usize);
        let line = min(line, terminal_size.num_lines as usize - 1);

        viewport_to_point(display_offset, Point::new(line, col))
    }

    pub fn selectable_content(&self) -> String {
        self.term.lock().selection_to_string().unwrap_or_default()
    }

    /// 只读当前屏幕的滚动范围，长度与偏移来自同一份网格，无需复制历史或可见字符。
    pub fn scrollback(&self) -> Scrollback {
        Scrollback::read(&self.term.lock())
    }

    /// 以实时底部为零滚动到指定行偏移。越界时停在最早保留的行，仅改变本地视口。
    pub fn scroll_to_offset(&mut self, offset: usize) {
        scrollback::scroll_to_offset(&mut self.term.lock(), offset);
    }

    pub fn sync(&mut self) -> &RenderableContent {
        let term = self.term.clone();
        let mut terminal = term.lock();
        self.last_content.search_current = if let Some(search) = &mut self.search {
            let dirty = self.events.search_dirty.swap(false, Ordering::AcqRel);
            if search.refresh(&mut terminal, dirty) {
                self.events.context.request_repaint();
            }
            search.visible(&terminal, dirty, &mut self.last_content.search_matches)
        } else {
            self.last_content.search_matches.clear();
            None
        };
        let selectable_range = match &terminal.selection {
            Some(s) => s.to_range(&terminal),
            None => None,
        };

        // 历史缓冲区仅由终端持有，每帧快照最多复制可见的行列。
        let grid = terminal.grid();
        self.last_content.cells.clear();
        self.last_content
            .cells
            .extend(grid.display_iter().map(|indexed| Indexed {
                point: indexed.point,
                cell: indexed.cell.clone(),
            }));
        self.last_content.display_offset = grid.display_offset();
        self.last_content.cursor_position = grid.cursor.point;
        self.last_content.selectable_range = selectable_range;
        self.last_content.cursor = terminal.grid_mut().cursor_cell().clone();
        self.last_content.terminal_mode = *terminal.mode();
        self.last_content.terminal_size = self.size;
        self.last_content()
    }

    pub fn last_content(&self) -> &RenderableContent {
        &self.last_content
    }

    pub(crate) fn modified_return(&self) -> bool {
        self.events.modified_return.load(Ordering::Relaxed)
    }

    pub fn exited(&self) -> bool {
        self.events.exited.load(Ordering::Acquire)
    }

    /// 返回本窗格最近一次上报的进度和时间；清除、过期或会话退出后返回空值。
    pub fn progress(&self) -> Option<(TerminalProgress, Instant)> {
        if self.exited() {
            return None;
        }
        self.events
            .progress
            .lock()
            .expect("终端进度锁已损坏")
            .active(Instant::now())
    }

    /// 已接入的 Shell 在执行和返回提示符时显式报告状态，其他 Shell 返回未知。
    pub fn shell_is_busy(&self) -> Option<bool> {
        self.events.shell_activity.is_busy()
    }

    /// 在离开窗格时读取内核的前台组；即使用户移除了提示符钩子，外部作业仍受保护。
    #[cfg(unix)]
    pub fn has_foreground_job(&self) -> Result<bool> {
        use std::os::fd::AsRawFd;
        if self.exited() {
            return Ok(false);
        }
        if self.shell_is_busy() == Some(true) {
            return Ok(true);
        }
        let foreground = unsafe { libc::tcgetpgrp(self.controller.as_raw_fd()) };
        if foreground < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let shell = self.pty_id as libc::pid_t;
        if foreground == 0 || foreground == shell {
            return Ok(false);
        }
        #[cfg(target_os = "macos")]
        let shell = if self.default_shell {
            match unix_directory::login_shell_pid(shell)? {
                Some(child) => child,
                None => return Ok(true),
            }
        } else {
            shell
        };
        let shell_group = unsafe { libc::getpgid(shell) };
        if shell_group < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(foreground != shell_group)
    }

    pub fn id(&self) -> u64 {
        self.pty_id.into()
    }

    pub fn pty_id(&self) -> u32 {
        self.pty_id
    }

    fn process_link_action(
        &mut self,
        terminal: &Term<EventProxy>,
        link_action: LinkAction,
        point: Point,
    ) {
        match link_action {
            LinkAction::Hover => {
                self.last_content.hovered_hyperlink =
                    self.regex_match_at(terminal, point, &mut self.url_regex.clone());
            }
            LinkAction::Clear => {
                self.last_content.hovered_hyperlink = None;
            }
            LinkAction::Open => {
                self.open_link(terminal, point);
            }
        };
    }

    fn open_link(&self, terminal: &Term<EventProxy>, point: Point) {
        if let Some(range) = self.regex_match_at(terminal, point, &mut self.url_regex.clone()) {
            let url = terminal.bounds_to_string(*range.start(), *range.end());
            if let Err(error) = open::that(url) {
                self.events
                    .publish(PtyEvent::Error(format!("无法打开终端链接：{error}")));
            }
        }
    }

    fn process_mouse_report(
        &self,
        button: MouseButton,
        modifiers: Modifiers,
        point: Point,
        pressed: bool,
    ) {
        let mut mods = 0;
        if modifiers.contains(Modifiers::SHIFT) {
            mods += 4;
        }
        if modifiers.contains(Modifiers::ALT) {
            mods += 8;
        }
        if modifiers.ctrl {
            mods += 16;
        }

        match MouseMode::from(self.last_content().terminal_mode) {
            MouseMode::Sgr => self.sgr_mouse_report(point, button as u8 + mods, pressed),
            MouseMode::Normal(is_utf8) => {
                if pressed {
                    self.normal_mouse_report(point, button as u8 + mods, is_utf8)
                } else {
                    self.normal_mouse_report(point, 3 + mods, is_utf8)
                }
            }
        }
    }

    fn sgr_mouse_report(&self, point: Point, button: u8, pressed: bool) {
        let c = if pressed { 'M' } else { 'm' };

        let msg = format!(
            "\x1b[<{};{};{}{}",
            button,
            point.column + 1,
            point.line + 1,
            c
        );

        self.write(msg.as_bytes().to_vec());
    }

    fn normal_mouse_report(&self, point: Point, button: u8, is_utf8: bool) {
        let Point { line, column } = point;
        let max_point = if is_utf8 { 2015 } else { 223 };

        if line >= max_point || column >= max_point {
            return;
        }

        let mut msg = vec![b'\x1b', b'[', b'M', 32 + button];

        let mouse_pos_encode = |pos: usize| -> Vec<u8> {
            let pos = 32 + 1 + pos;
            let first = 0xC0 + pos / 64;
            let second = 0x80 + (pos & 63);
            vec![first as u8, second as u8]
        };

        if is_utf8 && column >= Column(95) {
            msg.append(&mut mouse_pos_encode(column.0));
        } else {
            msg.push(32 + 1 + column.0 as u8);
        }

        if is_utf8 && line >= 95 {
            msg.append(&mut mouse_pos_encode(line.0 as usize));
        } else {
            msg.push(32 + 1 + line.0 as u8);
        }

        self.write(msg);
    }

    fn start_selection(
        &mut self,
        terminal: &mut Term<EventProxy>,
        selection_type: SelectionType,
        x: f32,
        y: f32,
    ) {
        let location = Self::selection_point(x, y, &self.size, terminal.grid().display_offset());
        terminal.selection = Some(Selection::new(
            selection_type,
            location,
            self.selection_side(x),
        ));
    }

    fn update_selection(&mut self, terminal: &mut Term<EventProxy>, x: f32, y: f32) {
        let display_offset = terminal.grid().display_offset();
        if let Some(ref mut selection) = terminal.selection {
            let location = Self::selection_point(x, y, &self.size, display_offset);
            selection.update(location, self.selection_side(x));
        }
    }

    fn selection_side(&self, x: f32) -> Side {
        let cell_x = x as usize % self.size.cell_width as usize;
        let half_cell_width = (self.size.cell_width as f32 / 2.0) as usize;

        if cell_x > half_cell_width {
            Side::Right
        } else {
            Side::Left
        }
    }

    fn resize(&mut self, terminal: &mut Term<EventProxy>, layout_size: Size, font_size: Size) {
        let cell_width = (font_size.width as u16).max(1);
        let cell_height = (font_size.height as u16).max(1);
        if layout_size == self.size.layout_size
            && cell_width == self.size.cell_width
            && cell_height == self.size.cell_height
        {
            return;
        }

        // 双宽字符需要两列；ConPTY 使用有符号 16 位行列数。
        let num_cols =
            ((layout_size.width / f32::from(cell_width)) as u16).clamp(2, i16::MAX as u16);
        let num_lines =
            ((layout_size.height / f32::from(cell_height)) as u16).clamp(1, i16::MAX as u16);
        self.size = TerminalSize {
            layout_size,
            cell_height,
            cell_width,
            num_lines,
            num_cols,
        };
        self.events.send(Msg::Resize(self.size.into()));
        terminal.resize(TermSize::new(num_cols as usize, num_lines as usize));
    }

    fn write<I: Into<Cow<'static, [u8]>>>(&self, input: I) {
        self.events.send(Msg::Input(input.into()));
    }

    fn scroll(&mut self, terminal: &mut Term<EventProxy>, delta_value: i32) {
        if delta_value != 0 {
            let scroll = Scroll::Delta(delta_value);
            if terminal
                .mode()
                .contains(TermMode::ALTERNATE_SCROLL | TermMode::ALT_SCREEN)
            {
                let line_cmd = if delta_value > 0 { b'A' } else { b'B' };
                let mut content = vec![];

                for _ in 0..delta_value.abs() {
                    content.push(0x1b);
                    content.push(b'O');
                    content.push(line_cmd);
                }

                self.write(content);
            } else {
                terminal.grid_mut().scroll_display(scroll);
            }
        }
    }

    /// Based on alacritty/src/display/hint.rs > regex_match_at
    /// Retrieve the match, if the specified point is inside the content matching the regex.
    fn regex_match_at(
        &self,
        terminal: &Term<EventProxy>,
        point: Point,
        regex: &mut RegexSearch,
    ) -> Option<Match> {
        let x = visible_regex_match_iter(terminal, regex).find(|rm| rm.contains(&point));
        x
    }
}

/// Copied from alacritty/src/display/hint.rs:
/// Iterate over all visible regex matches.
fn visible_regex_match_iter<'a>(
    term: &'a Term<EventProxy>,
    regex: &'a mut RegexSearch,
) -> impl Iterator<Item = Match> + 'a {
    let viewport_start = Line(-(term.grid().display_offset() as i32));
    let viewport_end = viewport_start + term.bottommost_line();
    let mut start = term.line_search_left(Point::new(viewport_start, Column(0)));
    let mut end = term.line_search_right(Point::new(viewport_end, Column(0)));
    start.line = start.line.max(viewport_start - 100);
    end.line = end.line.min(viewport_end + 100);

    RegexIter::new(start, end, Direction::Right, term, regex)
        .skip_while(move |rm| rm.end().line < viewport_start)
        .take_while(move |rm| rm.start().line <= viewport_end)
}

pub struct RenderableContent {
    pub cells: Vec<Indexed<Cell>>,
    pub display_offset: usize,
    pub cursor_position: Point,
    pub hovered_hyperlink: Option<RangeInclusive<Point>>,
    pub selectable_range: Option<SelectionRange>,
    pub(crate) search_matches: Vec<Match>,
    pub(crate) search_current: Option<Match>,
    pub cursor: Cell,
    pub terminal_mode: TermMode,
    pub terminal_size: TerminalSize,
}

impl Default for RenderableContent {
    fn default() -> Self {
        Self {
            cells: Vec::new(),
            display_offset: 0,
            cursor_position: Point::default(),
            hovered_hyperlink: None,
            selectable_range: None,
            search_matches: Vec::new(),
            search_current: None,
            cursor: Cell::default(),
            terminal_mode: TermMode::empty(),
            terminal_size: TerminalSize::default(),
        }
    }
}

impl Drop for TerminalBackend {
    fn drop(&mut self) {
        if self.events.exited.swap(true, Ordering::AcqRel) {
            return;
        }
        self.events.wake_directory_observer();
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            // 前台作业可能拥有独立进程组。仅向此 PTY 的前台组发送挂断并唤醒暂停作业。
            let foreground = unsafe { libc::tcgetpgrp(self.controller.as_raw_fd()) };
            if foreground > 0 && foreground != unsafe { libc::getpgrp() } {
                for signal in [libc::SIGHUP, libc::SIGCONT] {
                    if unsafe { libc::kill(-foreground, signal) } == -1 {
                        let error = std::io::Error::last_os_error();
                        // Darwin 对已消失的进程组也可能返回 EPERM。
                        let leader_gone = unsafe { libc::getpgid(foreground) } == -1
                            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
                        if error.raw_os_error() != Some(libc::ESRCH) && !leader_gone {
                            eprintln!("关闭终端前台进程组 {foreground} 失败：{error}");
                        }
                        break;
                    }
                }
            }
        }
        self.events.send(Msg::Shutdown);
    }
}

#[derive(Clone)]
pub struct EventProxy {
    progress: Arc<Mutex<progress::ProgressState>>,
    modified_return: Arc<AtomicBool>,
    search_dirty: Arc<AtomicBool>,
    context: egui::Context,
    events: Sender<PtyEvent>,
    commands: Arc<OnceLock<EventLoopSender>>,
    exited: Arc<AtomicBool>,
    shell_activity: Arc<shell_activity::ShellActivity>,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    directory_observer: Arc<OnceLock<std::thread::Thread>>,
}

impl EventProxy {
    fn wake_directory_observer(&self) {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(observer) = self.directory_observer.get() {
            observer.unpark();
        }
    }

    fn publish(&self, event: PtyEvent) {
        // 接收端先关闭表示窗格已销毁，无需再唤醒已经离开的界面。
        if self.events.send(event).is_ok() {
            self.context.request_repaint();
        }
    }

    fn send(&self, message: Msg) {
        // Alacritty 的写入队列遇到零字节会一直等待；输入法取消或空粘贴无需发送。
        if matches!(&message, Msg::Input(bytes) if bytes.is_empty()) {
            return;
        }
        if !matches!(message, Msg::Shutdown) && self.exited.load(Ordering::Acquire) {
            return;
        }
        if let Some(channel) = self.commands.get() {
            if let Err(error) = channel.send(message) {
                if !self.exited.load(Ordering::Acquire) {
                    self.publish(PtyEvent::Error(format!("终端通信失败：{error}")));
                }
            }
        }
    }
}

impl EventListener for EventProxy {
    fn send_event(&self, event: Event) {
        match event {
            Event::Title(title) => {
                // 提示符及全屏程序也会设置普通标题，只有 Shell 命令通知参与窗口标题更新。
                if let Some(command) = self.shell_activity.report_title(&title) {
                    // OSC 用分号切分参数且有数量上限，Shell 在发送时转义了分号和百分号。
                    let command = command.replace("%3B", ";").replace("%25", "%");
                    let line = command.replace(
                        |c: char| {
                            c.is_control()
                                || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
                        },
                        " ",
                    );
                    if !line.trim().is_empty() {
                        self.publish(PtyEvent::CommandExecuted(line.trim().to_owned()));
                    }
                }
            }
            Event::ChildExit(code) => self.publish(PtyEvent::ChildExit(code)),
            Event::Exit => {
                self.exited.store(true, Ordering::Release);
                self.wake_directory_observer();
                self.publish(PtyEvent::Exit);
            }
            Event::PtyWrite(text) => self.send(Msg::Input(text.into_bytes().into())),
            Event::Wakeup => {
                self.search_dirty.store(true, Ordering::Release);
                self.context.request_repaint();
            }
            _ => {}
        }
    }
}
