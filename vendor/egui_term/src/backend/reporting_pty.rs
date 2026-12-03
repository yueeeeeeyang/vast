//! 在 PTY 读取链中接收按键模式、程序进度和 Windows 目录通知。
#[cfg(windows)]
use super::{directory_report::DirectoryReport, PtyEvent};
use super::{progress::ProgressParser, EventProxy};
use alacritty_terminal::event::{OnResize, WindowSize};
use alacritty_terminal::tty::{ChildEvent, EventedPty, EventedReadWrite, Pty};
use polling::{Event, PollMode, Poller};
#[cfg(target_os = "linux")]
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
#[cfg(windows)]
use std::path::{Path, PathBuf};
use std::{
    io::{self, Read},
    sync::{atomic::Ordering, Arc},
};

pub(super) struct ReportingPty {
    pty: Pty,
    #[cfg(unix)]
    master_replacement: Option<std::fs::File>,
    keys: ModifiedReturn,
    progress: ProgressParser,
    #[cfg(windows)]
    reports: DirectoryReport,
    #[cfg(windows)]
    last_directory: PathBuf,
    events: EventProxy,
}

impl ReportingPty {
    pub(super) fn new(
        pty: Pty,
        events: EventProxy,
        #[cfg(unix)] master_replacement: std::fs::File,
    ) -> Self {
        Self {
            pty,
            #[cfg(unix)]
            master_replacement: Some(master_replacement),
            keys: ModifiedReturn::default(),
            progress: ProgressParser::default(),
            #[cfg(windows)]
            reports: DirectoryReport::default(),
            #[cfg(windows)]
            last_directory: PathBuf::new(),
            events,
        }
    }
}

#[cfg(unix)]
impl Drop for ReportingPty {
    fn drop(&mut self) {
        // 读循环已停止，Shell 在挂断处理里写满 PTY 后会等待主端读取。Darwin 在
        // 退出时还会等待已有输出排空。先释放真正的主端，以便上游 Pty 可以等待 Shell。
        if let Some(replacement) = self.master_replacement.take() {
            drop(std::mem::replace(self.pty.reader(), replacement));
        }
    }
}

impl Read for ReportingPty {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let read = self.pty.reader().read(buffer);
        #[cfg(target_os = "linux")]
        let read = read.or_else(|error| master_read_error(self.pty.file().as_fd(), error));
        let count = read?;
        if let Some(progress) = self.progress.read(&buffer[..count]) {
            *self.events.progress.lock().expect("终端进度锁已损坏") = progress;
            self.events.context.request_repaint();
        }
        if let Some(enabled) = self.keys.read(&buffer[..count]) {
            self.events
                .modified_return
                .store(enabled, Ordering::Relaxed);
        }
        #[cfg(windows)]
        self.read_directory(&buffer[..count]);
        Ok(count)
    }
}

/// Linux 主端在从端挂断后以 EIO 结束读取；转为 EOF 才能让解析器交付已读但尚未取得网格锁的末批字节。
#[cfg(target_os = "linux")]
fn master_read_error(master: BorrowedFd<'_>, error: io::Error) -> io::Result<usize> {
    if error.raw_os_error() == Some(libc::EIO) {
        let mut descriptor = libc::pollfd {
            fd: master.as_raw_fd(),
            events: 0,
            revents: 0,
        };
        // poll 总是报告挂断，不需要订阅读写事件。借用的文件描述符在查询期间保持有效。
        if unsafe { libc::poll(&mut descriptor, 1, 0) } == 1
            && descriptor.revents & libc::POLLHUP != 0
        {
            return Ok(0);
        }
    }
    Err(error)
}

#[cfg(windows)]
impl ReportingPty {
    fn read_directory(&mut self, bytes: &[u8]) {
        let mut changed = false;
        self.reports.read(bytes, |value| {
            let path = Path::new(value);
            if path.is_absolute() && path != self.last_directory {
                self.last_directory = path.to_owned();
                changed = true;
            }
        });
        // 同一次读取可能包含连续几条通知，状态栏只需显示最新目录。
        if changed {
            self.events
                .publish(PtyEvent::WorkingDirectory(self.last_directory.clone()));
        }
    }
}

/// xterm 的 modifyOtherKeys 开关可能跨越读取边界。普通输出直接跳到下一个 ESC，
/// 只跟踪与设置相关的前缀；新的 ESC 会中止当前序列，完整复位也会还原按键。
#[derive(Default)]
enum ModifiedReturn {
    #[default]
    Text,
    Escape,
    Csi,
    Private,
    Setting,
    Parameter,
    Level(bool),
}

impl ModifiedReturn {
    fn read(&mut self, mut bytes: &[u8]) -> Option<bool> {
        let mut result = None;
        while !bytes.is_empty() {
            if matches!(self, Self::Text) {
                let Some(offset) = bytes.iter().position(|&b| b == 0x1b) else {
                    break;
                };
                bytes = &bytes[offset..];
            }
            let byte = bytes[0];
            bytes = &bytes[1..];
            *self = match (&*self, byte) {
                (_, 0x1b) => Self::Escape,
                (Self::Escape, b'[') => Self::Csi,
                (Self::Csi, b'>') => Self::Private,
                (Self::Private, b'4') => Self::Setting,
                (Self::Setting, b';') => Self::Parameter,
                (Self::Parameter, b'0'..=b'2') => Self::Level(byte != b'0'),
                (Self::Level(enabled), b'm') => {
                    result = Some(*enabled);
                    Self::Text
                }
                (Self::Setting | Self::Parameter, b'm') | (Self::Escape, b'c') => {
                    result = Some(false);
                    Self::Text
                }
                _ => Self::Text,
            };
        }
        result
    }
}

impl EventedReadWrite for ReportingPty {
    type Reader = Self;
    type Writer = <Pty as EventedReadWrite>::Writer;

    unsafe fn register(
        &mut self,
        poller: &Arc<Poller>,
        interest: Event,
        mode: PollMode,
    ) -> io::Result<()> {
        // 内层 PTY 随包装器共同存活，其注册与注销仍由同一个 Alacritty 事件循环保证配对。
        unsafe { self.pty.register(poller, interest, mode) }
    }

    fn reregister(
        &mut self,
        poller: &Arc<Poller>,
        interest: Event,
        mode: PollMode,
    ) -> io::Result<()> {
        self.pty.reregister(poller, interest, mode)
    }

    fn deregister(&mut self, poller: &Arc<Poller>) -> io::Result<()> {
        self.pty.deregister(poller)
    }

    fn reader(&mut self) -> &mut Self::Reader {
        self
    }
    fn writer(&mut self) -> &mut Self::Writer {
        self.pty.writer()
    }
}

impl EventedPty for ReportingPty {
    fn next_child_event(&mut self) -> Option<ChildEvent> {
        self.pty.next_child_event()
    }
}

impl OnResize for ReportingPty {
    fn on_resize(&mut self, size: WindowSize) {
        self.pty.on_resize(size);
    }
}

#[cfg(test)]
mod tests {
    use super::ModifiedReturn;

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_master_delivers_its_final_bytes_and_only_maps_hangup_eio_to_eof() {
        use std::{
            fs::File,
            io::{self, Read, Write},
            os::fd::{AsFd, FromRawFd},
            ptr,
        };
        let (mut master_fd, mut slave_fd) = (-1, -1);
        // openpty 成功才取得两个独立的描述符，随后由各自的 File 负责关闭。
        let opened = unsafe {
            libc::openpty(
                &mut master_fd,
                &mut slave_fd,
                ptr::null_mut(),
                ptr::null(),
                ptr::null(),
            )
        };
        assert_eq!(
            opened,
            0,
            "无法创建测试伪终端：{}",
            io::Error::last_os_error()
        );
        let (mut master, mut slave) =
            unsafe { (File::from_raw_fd(master_fd), File::from_raw_fd(slave_fd)) };
        let live_error =
            super::master_read_error(master.as_fd(), io::Error::from_raw_os_error(libc::EIO));
        assert_eq!(live_error.unwrap_err().raw_os_error(), Some(libc::EIO));

        slave.write_all(b"finished").unwrap();
        drop(slave);
        let mut tail = [0; 8];
        master.read_exact(&mut tail).unwrap();
        assert_eq!(&tail, b"finished");
        let hung_up = master.read(&mut tail).unwrap_err();
        assert_eq!(hung_up.raw_os_error(), Some(libc::EIO));
        assert_eq!(
            super::master_read_error(master.as_fd(), hung_up).unwrap(),
            0
        );
        let other =
            super::master_read_error(master.as_fd(), io::Error::from_raw_os_error(libc::EBADF));
        assert_eq!(other.unwrap_err().raw_os_error(), Some(libc::EBADF));
    }

    #[test]
    fn keyboard_mode_changes_only_on_complete_requests_and_reset() {
        let mut parser = ModifiedReturn::default();
        assert_eq!(
            parser.read(b"plain [>4;2m\x1b[31m\x1b[?4;2m\x1b[>4;3m"),
            None
        );
        for command in [b"\x1b[>4;1m".as_slice(), b"\x1b[>4;2m"] {
            for boundary in 0..command.len() {
                assert_eq!(parser.read(&command[..boundary]), None);
                assert_eq!(parser.read(&command[boundary..]), Some(true));
            }
        }
        for command in [b"\x1b[>4m".as_slice(), b"\x1b[>4;0m", b"\x1bc"] {
            assert_eq!(parser.read(command), Some(false));
        }
        assert_eq!(parser.read(b"\x1b[>4;2m\x1b[>4;0m"), Some(false));
    }
}
