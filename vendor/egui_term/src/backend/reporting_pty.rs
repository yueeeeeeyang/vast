//! Alacritty 解析屏幕内容时会跳过 OSC 9;9，此处在同一条读取链上接收 PowerShell 的目录通知。
use super::{directory_report::DirectoryReport, EventProxy, PtyEvent};
use alacritty_terminal::event::{OnResize, WindowSize};
use alacritty_terminal::tty::{ChildEvent, EventedPty, EventedReadWrite, Pty};
use polling::{Event, PollMode, Poller};
use std::{
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
};

pub(super) struct ReportingPty {
    pty: Pty,
    reports: DirectoryReport,
    last_directory: PathBuf,
    events: EventProxy,
}

impl ReportingPty {
    pub(super) fn new(pty: Pty, events: EventProxy) -> Self {
        Self {
            pty,
            reports: DirectoryReport::default(),
            last_directory: PathBuf::new(),
            events,
        }
    }
}

impl Read for ReportingPty {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.pty.reader().read(buffer)?;
        let mut changed = false;
        self.reports.read(&buffer[..count], |value| {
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
        Ok(count)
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
