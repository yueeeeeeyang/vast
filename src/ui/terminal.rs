//! 终端窗格独占本机 Shell 与 PTY；会话退出后保留最后的终端画面。
#[cfg(unix)]
mod bash;
mod find;
#[cfg(windows)]
mod powershell;
mod progress;
#[cfg(unix)]
mod unix_shell;

use std::{
    io,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver},
};

use eframe::egui;
use egui_term::{BackendSettings, PtyEvent, TerminalBackend, TerminalView};

pub(super) struct TerminalPane {
    backend: TerminalBackend,
    find: Option<find::TerminalFind>,
    // Shell 异步读取启动钩子，临时文件的生命周期需覆盖会话。
    _startup_files: Option<tempfile::TempDir>,
    events: Receiver<PtyEvent>,
    directory: PathBuf,
    title: String,
    status: Option<String>,
    exit_code: Option<i32>,
}

impl TerminalPane {
    /// 在给定目录启动本机交互式 Shell，目录或 PTY 无法打开时由调用方保留原窗格。
    pub(super) fn start(ctx: &egui::Context, directory: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        let (settings, files) = unix_shell::interactive_settings()?;
        #[cfg(windows)]
        let (settings, files) = (
            BackendSettings {
                shell: Some(system_powershell()?),
                args: powershell::interactive_args(),
                ..Default::default()
            },
            None,
        );
        Self::start_configured(ctx, directory, settings, files)
    }

    #[cfg(test)]
    pub(super) fn start_shell(
        ctx: &egui::Context,
        directory: &Path,
        shell: Option<String>,
        args: Vec<String>,
    ) -> io::Result<Self> {
        Self::start_configured(
            ctx,
            directory,
            BackendSettings {
                shell,
                args,
                ..Default::default()
            },
            None,
        )
    }

    fn start_configured(
        ctx: &egui::Context,
        directory: &Path,
        mut settings: BackendSettings,
        files: Option<tempfile::TempDir>,
    ) -> io::Result<Self> {
        let directory = std::path::absolute(directory)?;
        if !directory.metadata()?.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                "指定的终端起始位置不是目录",
            ));
        }
        #[cfg(windows)]
        configure_dll_search()?;
        let (sender, events) = mpsc::channel();
        settings.working_directory = Some(directory.clone());
        let backend = TerminalBackend::new(ctx.clone(), sender, settings)?;
        Ok(Self {
            backend,
            find: None,
            _startup_files: files,
            events,
            directory,
            title: "Terminal".into(),
            status: None,
            exit_code: None,
        })
    }

    /// 绘制当前终端并返回整个正文的响应，让文件菜单仍能由窗格统一提供。
    pub(super) fn show(&mut self, ui: &mut egui::Ui, active: bool) -> egui::Response {
        let bounds = ui.available_rect_before_wrap();
        for event in self.events.try_iter() {
            match event {
                PtyEvent::WorkingDirectory(path) => self.directory = path,
                PtyEvent::CommandExecuted(command) => self.title = command,
                PtyEvent::ChildExit(code) => self.exit_code = Some(code),
                PtyEvent::Exit => {
                    self.status = Some(self.exit_code.map_or_else(
                        || "终端 · 已退出".into(),
                        |code| format!("终端 · 已退出（退出码 {code}）"),
                    ));
                }
                PtyEvent::Error(message) => self.status = Some(message),
            }
        }
        if active && find::take_shortcut(ui) {
            self.open_find(ui.ctx());
        }
        let searching = self.find.is_some();
        if let Some(find) = self.find.as_mut() {
            let close = ui
                .add_enabled_ui(active, |ui| find.show(ui, &mut self.backend))
                .inner;
            if close {
                self.close_find(ui.ctx());
            }
        }
        let view = TerminalView::new(ui, &mut self.backend).set_focus(active && !searching);
        let mut thumb = None;
        let response = view.show_with_scrollbar(ui, |ui, bounds, scrollback| {
            let (offset, captured, overlay) =
                super::scrollbar::terminal_bar(ui, bounds, scrollback);
            thumb = overlay;
            (offset, captured)
        });
        if searching && active && response.clicked_by(egui::PointerButton::Primary) {
            self.close_find(ui.ctx());
        }
        if let Some(thumb) = thumb {
            thumb.paint(ui);
        }
        if let Some((progress, reported_at)) = self.backend.progress() {
            progress::paint(ui, bounds, progress, reported_at);
        }
        response
    }

    /// 返回 Shell 最近的工作目录，供状态栏及从此窗格打开的新终端使用。
    pub(super) fn directory(&self) -> &Path {
        &self.directory
    }

    /// 新 Shell 继承此会话的目录；同一目录保留状态栏上的符号链接拼写。
    pub(super) fn launch_directory(&self) -> io::Result<PathBuf> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(path) = self.backend.shell_directory()?
            && path != self.directory
        {
            match same_file::is_same_file(&path, &self.directory) {
                Ok(true) => {}
                Ok(false) => return Ok(path),
                // 之前显示的路径可能已随目录改名而消失，此时直接使用内核给出的新路径。
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(path),
                Err(error) => return Err(error),
            }
        }
        Ok(self.directory.clone())
    }

    /// 首条命令执行前显示终端名称，之后沿用该会话最近执行的命令。
    pub(super) fn title(&self) -> &str {
        &self.title
    }

    /// 查询该会话正在执行的任务，系统查询失败时让调用方保留终端并请求确认。
    pub(super) fn has_running_task(&self) -> io::Result<bool> {
        #[cfg(unix)]
        {
            self.backend.has_foreground_job()
        }
        #[cfg(windows)]
        {
            if self.backend.exited() {
                return Ok(false);
            }
            match self.backend.shell_is_busy() {
                Some(busy) => Ok(busy),
                None => powershell::has_child_process(self.backend.pty_id()),
            }
        }
    }

    /// 返回状态栏右侧的退出或错误提示，正常运行时目录使用整行宽度。
    pub(super) fn status(&self) -> Option<&str> {
        self.status.as_deref()
    }
}

/// ConPTY 按名称加载 DLL。首次启动终端时为整个 Vast 进程设置安全搜索目录，
/// 保留应用目录、显式注册的目录和 System32，排除当前工作目录与 PATH。
#[cfg(windows)]
fn configure_dll_search() -> io::Result<()> {
    use std::sync::OnceLock;
    use windows_sys::Win32::{
        Foundation::GetLastError,
        System::LibraryLoader::{LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, SetDefaultDllDirectories},
    };
    static RESULT: OnceLock<Result<(), i32>> = OnceLock::new();
    RESULT
        .get_or_init(|| {
            if unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_DEFAULT_DIRS) } == 0 {
                Err(unsafe { GetLastError() } as i32)
            } else {
                Ok(())
            }
        })
        .map_err(io::Error::from_raw_os_error)
}

#[cfg(windows)]
fn system_powershell() -> io::Result<String> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

    // 通过系统 API 定位内置 PowerShell，避免在文档所在目录或 PATH 中搜索程序。
    let mut buffer = vec![0u16; 260];
    loop {
        let written = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) };
        if written == 0 {
            return Err(io::Error::last_os_error());
        }
        if (written as usize) < buffer.len() {
            buffer.truncate(written as usize);
            break;
        }
        buffer.resize(written as usize + 1, 0);
    }
    let system = PathBuf::from(std::ffi::OsString::from_wide(&buffer));
    let program = system.join(r"WindowsPowerShell\v1.0\powershell.exe");
    let metadata = program.metadata().map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("无法访问系统 PowerShell（{}）：{error}", program.display()),
        )
    })?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "系统 PowerShell 路径不是可执行文件",
        ));
    }
    program.into_os_string().into_string().map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "系统 PowerShell 路径包含无效的 Unicode 字符",
        )
    })
}

#[cfg(test)]
mod tests;

#[cfg(all(test, unix))]
mod vim_test;

#[cfg(all(test, unix))]
mod tui_test;

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod locale_test;
