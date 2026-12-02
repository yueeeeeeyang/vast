//! 反编译器单独运行，临时文件直接承接源码，慢方法和异常退出都不会阻塞编辑窗口。
mod engine;

use std::{
    ffi::OsString,
    fs::File,
    io::{self, Read, Seek, Write},
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

const WORKER_FLAG: &str = "--vast-decompile-class";
const PARENT_PIPE: &str = "--watch-parent";
const TIME_LIMIT: Duration = Duration::from_secs(30);
const POLL_INTERVAL: Duration = Duration::from_millis(20);
const DIAGNOSTIC_LIMIT: u64 = 4096;
const MAX_DIAGNOSTIC_BYTES: u64 = 256 * 1024;

pub(crate) fn is_class(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("class"))
}

/// 在初始化图形环境前分派内部命令。普通启动返回 None，反编译诊断通过标准错误交给调用方。
pub fn run_class_worker(mut args: impl Iterator<Item = OsString>) -> Option<io::Result<()>> {
    if args.next().as_deref() != Some(WORKER_FLAG.as_ref()) {
        return None;
    }
    Some(write_class(args))
}

fn write_class(mut args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let path = args
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "缺少 class 文件路径"))?;
    if let Some(flag) = args.next() {
        if flag != PARENT_PIPE || args.next().is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "反编译参数无效",
            ));
        }
        // 即使主程序直接退出，操作系统也会关闭写端，让正在计算的子进程立即结束。
        thread::Builder::new()
            .name("vast-class-parent".into())
            .spawn(|| {
                if let Err(error) = io::stdin().lock().read(&mut [0]) {
                    eprintln!("反编译控制管道读取失败：{error}");
                }
                std::process::exit(1);
            })?;
    }
    let mut out = io::stdout().lock();
    engine::render(Path::new(&path), &mut out)?;
    out.flush()
}

/// 在读取线程运行同一份 Vast 可执行文件。成功返回已定位到起点的匿名源码文件。
pub(crate) fn decompile(path: &Path, cancelled: impl Fn() -> bool) -> io::Result<File> {
    let mut command = Command::new(std::env::current_exe()?);
    command.arg(WORKER_FLAG).arg(path).arg(PARENT_PIPE);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    // 上游的调试开关会输出逐指令跟踪，用户的 shell 环境不应改变内置引擎的行为。
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("JCDC_") {
            command.env_remove(name);
        }
    }
    supervise(command, cancelled, TIME_LIMIT)
}

fn supervise(
    mut command: Command,
    cancelled: impl Fn() -> bool,
    timeout: Duration,
) -> io::Result<File> {
    let check_current = || {
        if cancelled() {
            Err(io::Error::new(io::ErrorKind::Interrupted, "已取消反编译"))
        } else {
            Ok(())
        }
    };
    check_current()?;
    let mut output = tempfile::tempfile()?;
    let mut diagnostics = tempfile::tempfile()?;
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(output.try_clone()?)
        .stderr(diagnostics.try_clone()?)
        .spawn()?;
    let status = match wait_for_worker(&mut child, &diagnostics, check_current, timeout) {
        Ok(status) => status,
        Err(error) => {
            stop_worker(&mut child)?;
            return Err(error);
        }
    };
    if !status.success() {
        diagnostics.rewind()?;
        let mut bytes = Vec::new();
        diagnostics.take(DIAGNOSTIC_LIMIT).read_to_end(&mut bytes)?;
        let detail = String::from_utf8_lossy(&bytes);
        let detail = detail.trim();
        let message = if detail.is_empty() {
            format!("反编译进程异常退出（{status}）")
        } else {
            format!("class 反编译失败：{detail}")
        };
        return Err(io::Error::new(io::ErrorKind::InvalidData, message));
    }
    if !(1..=engine::MAX_SOURCE_BYTES as u64).contains(&output.metadata()?.len()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "反编译器返回的源码长度无效",
        ));
    }
    output.rewind()?;
    Ok(output)
}

/// 工作进程可能在还原单个方法期间长时间不返回，取消和超时由父进程负责。
fn wait_for_worker(
    child: &mut Child,
    diagnostics: &File,
    check_current: impl Fn() -> io::Result<()>,
    timeout: Duration,
) -> io::Result<ExitStatus> {
    let started = Instant::now();
    loop {
        check_current()?;
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if started.elapsed() >= timeout {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "class 反编译超时"));
        }
        if diagnostics.metadata()?.len() > MAX_DIAGNOSTIC_BYTES {
            return Err(io::Error::other("反编译器产生了过多诊断信息"));
        }
        thread::sleep(POLL_INTERVAL);
    }
}

/// 关闭控制管道并回收子进程，同时处理取消和正常退出刚好重合的情况。
fn stop_worker(child: &mut Child) -> io::Result<()> {
    drop(child.stdin.take());
    if let Err(error) = child.kill()
        && child.try_wait()?.is_none()
    {
        return Err(error);
    }
    child.wait()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispatch_preserves_file_arguments_and_rejects_incomplete_worker_commands() {
        assert!(run_class_worker([OsString::from("example.class")].into_iter()).is_none());
        for args in [vec![WORKER_FLAG], vec![WORKER_FLAG, "a.class", "bad-flag"]] {
            let error = run_class_worker(args.into_iter().map(OsString::from))
                .unwrap()
                .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        }
    }

    #[cfg(unix)]
    #[test]
    fn stalled_worker_is_reaped_on_timeout_or_session_change() {
        use std::cell::Cell;
        // cat 阻塞等待父进程的写端关闭，能够确定地测试反编译迟迟没有输出的状态。
        let command = || Command::new("/bin/cat");
        let error = supervise(command(), || false, Duration::ZERO).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        let checks = Cell::new(0);
        let stale = || {
            checks.set(checks.get() + 1);
            checks.get() > 2
        };
        let error = supervise(command(), stale, Duration::from_secs(2)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    }
}
