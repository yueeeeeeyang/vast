//! 在同一条 PTY 读取链中接收 Alacritty 未公开的按键模式和 Windows 目录通知。
use super::EventProxy;
#[cfg(windows)]
use super::{directory_report::DirectoryReport, PtyEvent};
use alacritty_terminal::event::{OnResize, WindowSize};
use alacritty_terminal::tty::{ChildEvent, EventedPty, EventedReadWrite, Pty};
use polling::{Event, PollMode, Poller};
#[cfg(windows)]
use std::path::{Path, PathBuf};
use std::{
    io::{self, Read},
    sync::{atomic::Ordering, Arc},
};

pub(super) struct ReportingPty {
    pty: Pty,
    keys: ModifiedReturn,
    #[cfg(windows)]
    reports: DirectoryReport,
    #[cfg(windows)]
    last_directory: PathBuf,
    events: EventProxy,
}

impl ReportingPty {
    pub(super) fn new(pty: Pty, events: EventProxy) -> Self {
        Self {
            pty,
            keys: ModifiedReturn::default(),
            #[cfg(windows)]
            reports: DirectoryReport::default(),
            #[cfg(windows)]
            last_directory: PathBuf::new(),
            events,
        }
    }
}

impl Read for ReportingPty {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.pty.reader().read(buffer)?;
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
