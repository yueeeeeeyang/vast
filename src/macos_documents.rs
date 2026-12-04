use std::ffi::{CStr, OsStr, c_char, c_void};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::ptr::NonNull;

unsafe extern "C" {
    fn vast_choose_open_path(
        accept: extern "C" fn(*mut c_void, *const c_char),
        destination: *mut c_void,
    ) -> bool;
    fn vast_watch_documents(is_terminal: bool) -> *mut c_void;
    fn vast_initial_document(
        events: *mut c_void,
        accept: extern "C" fn(*mut c_void, *const c_char),
        destination: *mut c_void,
    );
    fn vast_stop_documents(events: *mut c_void);
}

/// 原生打开面板和 Finder 仅在同步回调内提供有效的路径，返回前按文件系统字节复制。
extern "C" fn accept_path(destination: *mut c_void, path: *const c_char) {
    unsafe {
        *destination.cast::<Option<PathBuf>>() =
            Some(OsStr::from_bytes(CStr::from_ptr(path).to_bytes()).into());
    }
}

/// 在窗口主线程选择文件或目录。取消返回空值，面板未能交付所选路径时返回错误。
pub(crate) fn choose_open_path() -> io::Result<Option<PathBuf>> {
    let mut path: Option<PathBuf> = None;
    // 面板关闭前同步交付路径；Rust 拥有目标，AppKit 不保留指针。
    if unsafe { vast_choose_open_path(accept_path, (&raw mut path).cast()) } {
        Ok(path)
    } else {
        Err(io::Error::other("系统打开面板未能返回所选路径"))
    }
}

/// 在主线程持有 AppKit 的文档处理器，直到最后一个窗口退出事件循环。
pub(crate) struct Documents(NonNull<c_void>);

impl Documents {
    /// 在原生事件循环启动前订阅 Finder 通知，终端窗口收到的文档会交给独立窗口。
    pub(crate) fn watch(is_terminal: bool) -> eframe::Result<Self> {
        // 原生函数返回一个已由 ARC 保留的对象，Drop 负责归还所有权。
        NonNull::new(unsafe { vast_watch_documents(is_terminal) })
            .map(Self)
            .ok_or_else(|| eframe::Error::AppCreation("无法注册 macOS 文档处理器".into()))
    }

    /// 初始化窗口时领取首个文档。Finder 冷启动事件和命令行参数都在此时交付。
    pub(crate) fn initial_file(&self) -> Option<PathBuf> {
        let mut path = None;
        // 原生函数只在此调用内使用 destination，处理器由 self 保活。
        unsafe { vast_initial_document(self.0.as_ptr(), accept_path, (&raw mut path).cast()) };
        path
    }
}

impl Drop for Documents {
    fn drop(&mut self) {
        // 与 watch 创建时的一次保留对应；此时事件循环已退出。
        unsafe { vast_stop_documents(self.0.as_ptr()) };
    }
}
