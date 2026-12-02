//! 终端窗格独占本机 Shell 与 PTY；会话退出后保留最后的终端画面。
#[cfg(windows)]
mod powershell;

use std::{
    io,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver},
};

use eframe::egui;
use egui_term::{BackendSettings, PtyEvent, TerminalBackend, TerminalView};

pub(super) struct TerminalPane {
    backend: TerminalBackend,
    events: Receiver<PtyEvent>,
    directory: PathBuf,
    status: String,
    exit_code: Option<i32>,
}

impl TerminalPane {
    /// 在给定目录启动本机交互式 Shell，目录或 PTY 无法打开时由调用方保留原窗格。
    pub(super) fn start(ctx: &egui::Context, directory: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        let shell = std::env::var("SHELL")
            .ok()
            .filter(|shell| !shell.is_empty());
        #[cfg(windows)]
        let (shell, args) = (Some(system_powershell()?), powershell::interactive_args());
        #[cfg(unix)]
        // macOS Terminal 默认启动登录 Shell。已有 SHELL 时后端直接执行程序，
        // 需显式请求登录模式以加载 PATH 等配置；未设置时后端会调用系统 login。
        let args = if cfg!(target_os = "macos") && shell.is_some() {
            vec!["-l".into()]
        } else {
            Vec::new()
        };
        Self::start_shell(ctx, directory, shell, args)
    }

    fn start_shell(
        ctx: &egui::Context,
        directory: &Path,
        shell: Option<String>,
        args: Vec<String>,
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
        let backend = TerminalBackend::new(
            ctx.clone(),
            sender,
            BackendSettings {
                shell,
                args,
                working_directory: Some(directory.clone()),
            },
        )?;
        Ok(Self {
            backend,
            events,
            directory,
            status: "终端 · 运行中".into(),
            exit_code: None,
        })
    }

    /// 绘制当前终端并返回整个正文的响应，让文件菜单仍能由窗格统一提供。
    pub(super) fn show(&mut self, ui: &mut egui::Ui, active: bool) -> egui::Response {
        for event in self.events.try_iter() {
            match event {
                PtyEvent::WorkingDirectory(path) => self.directory = path,
                PtyEvent::ChildExit(code) => self.exit_code = Some(code),
                PtyEvent::Exit => {
                    self.status = self.exit_code.map_or_else(
                        || "终端 · 已退出".into(),
                        |code| format!("终端 · 已退出（退出码 {code}）"),
                    );
                }
                PtyEvent::Error(message) => self.status = message,
            }
        }
        let view = TerminalView::new(ui, &mut self.backend).set_focus(active);
        let mut thumb = None;
        let response = view.show_with_scrollbar(ui, |ui, bounds, scrollback| {
            let (offset, captured, overlay) =
                super::scrollbar::terminal_bar(ui, bounds, scrollback);
            thumb = overlay;
            (offset, captured)
        });
        if let Some(thumb) = thumb {
            thumb.paint(ui);
        }
        response
    }

    /// 返回 Shell 最近的工作目录，供状态栏及从此窗格打开的新终端使用。
    pub(super) fn directory(&self) -> &Path {
        &self.directory
    }

    /// 返回最近收到的进程状态或通信错误，显示在活动窗格的状态栏。
    pub(super) fn status(&self) -> &str {
        &self.status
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

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod locale_test;
