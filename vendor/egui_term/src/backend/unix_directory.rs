use super::{EventProxy, PtyEvent};
use std::{io, path::PathBuf, sync::atomic::Ordering, thread, time::Duration};

const DIRECTORY_INTERVAL: Duration = Duration::from_millis(200);

/// 在回收线程等待 PTY 的期间观察目录，只在显示值改变时唤醒界面。
pub(super) fn observe<T>(
    pid: u32,
    initial: Option<PathBuf>,
    default_shell: bool,
    events: &EventProxy,
    event_loop: &thread::JoinHandle<T>,
) {
    events
        .directory_observer
        .set(thread::current())
        .expect("每个终端只启动一次目录观察");
    // 内核给出物理路径；启动于符号链接时，保留用户传入的拼写，包括 macOS 的 /var。
    let initial_paths = initial.map(|display| {
        let physical = match display.canonicalize() {
            Ok(path) => path,
            Err(error) => {
                eprintln!("无法解析终端进程 {pid} 的初始目录：{error}");
                display.clone()
            }
        };
        (display, physical)
    });
    let mut previous = initial_paths.as_ref().map(|(_, physical)| physical.clone());
    let mut reported_error = false;
    while !events.exited.load(Ordering::Acquire) && !event_loop.is_finished() {
        match shell_directory(pid, default_shell) {
            Ok(Some(path)) => {
                reported_error = false;
                if previous.as_ref() != Some(&path) {
                    let display = initial_paths
                        .as_ref()
                        .filter(|(_, physical)| physical == &path)
                        .map_or(&path, |(display, _)| display);
                    if !events.exited.load(Ordering::Acquire) {
                        events.publish(PtyEvent::WorkingDirectory(display.clone()));
                    }
                    previous = Some(path);
                }
            }
            Ok(None) => {}
            // Shell 刚退出时，进程目录可能先于 PTY 退出事件消失。
            Err(error) if matches!(error.raw_os_error(), Some(libc::ESRCH | libc::ENOENT)) => break,
            Err(error) => {
                if !reported_error {
                    eprintln!("查询终端进程 {pid} 的工作目录失败：{error}");
                    reported_error = true;
                }
            }
        }
        // 退出或关闭立即唤醒观察线程，让它及时回收 PTY 和 Shell 子进程。
        thread::park_timeout(DIRECTORY_INTERVAL);
    }
}

/// 查询 Shell 在内核中的当前目录，保留原始文件名；进程已退出或权限不足时返回系统错误。
#[cfg(target_os = "macos")]
pub(super) fn shell_directory(pid: u32, default_shell: bool) -> io::Result<Option<PathBuf>> {
    use std::{
        ffi::OsString,
        mem::{size_of, MaybeUninit},
        os::unix::ffi::OsStringExt,
    };

    let mut pid = libc::pid_t::try_from(pid)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "Shell 进程号无效"))?;
    if default_shell {
        let Some(shell) = login_shell_pid(pid)? else {
            return Ok(None);
        };
        pid = shell;
    }
    let mut info = MaybeUninit::<libc::proc_vnodepathinfo>::zeroed();
    let size = size_of::<libc::proc_vnodepathinfo>() as libc::c_int;
    // proc_pidinfo 按传入的结构体容量写入，只有返回完整结构体时才读取其中的路径。
    let count = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if count <= 0 {
        let error = io::Error::last_os_error();
        if default_shell && matches!(error.raw_os_error(), Some(libc::ESRCH | libc::ENOENT)) {
            // 枚举与查询之间子进程可能已结束；只由 PTY 自身的退出事件终止整段观察。
            return Ok(None);
        }
        return Err(error);
    }
    if count != size {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "系统返回的 Shell 目录信息不完整",
        ));
    }
    let info = unsafe { info.assume_init() };
    let path = info.pvi_cdir.vip_path.as_flattened();
    let end = path
        .iter()
        .position(|&byte| byte == 0)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Shell 目录缺少终止符"))?;
    if end == 0 {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "无法取得 Shell 当前目录",
        ));
    }
    Ok(Some(
        OsString::from_vec(path[..end].iter().map(|&byte| byte as u8).collect()).into(),
    ))
}

/// login 的直接子进程才是交互 Shell；启动或退出期间可能暂时没有唯一子进程。
#[cfg(target_os = "macos")]
pub(super) fn login_shell_pid(pid: libc::pid_t) -> io::Result<Option<libc::pid_t>> {
    let mut children: [libc::pid_t; 2] = [0; 2];
    let count = unsafe {
        libc::proc_listchildpids(
            pid,
            children.as_mut_ptr().cast(),
            size_of_val(&children) as i32,
        )
    };
    if count < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((count == 1).then_some(children[0]))
}

/// procfs 的 cwd 链接随 Shell 的 chdir 更新，进程退出后读取会返回系统错误。
#[cfg(target_os = "linux")]
pub(super) fn shell_directory(pid: u32, _default_shell: bool) -> io::Result<Option<PathBuf>> {
    std::fs::read_link(format!("/proc/{pid}/cwd")).map(Some)
}
