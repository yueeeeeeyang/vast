use std::{
    io,
    panic::{self, AssertUnwindSafe},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender, TryRecvError},
    },
    thread,
};

/// 写入期间保存起始文档与实际输出的位置，用于协调回收文件或其上级目录。
pub(crate) struct WritePaths {
    pub(crate) source: Option<PathBuf>,
    destination: PathBuf,
}

impl WritePaths {
    pub(crate) fn new(source: Option<&Path>, destination: &Path) -> Self {
        Self {
            source: source.map(Path::to_owned),
            destination: destination.to_owned(),
        }
    }

    pub(crate) fn uses(&self, path: &Path) -> bool {
        self.destination.starts_with(path)
            || self
                .source
                .as_ref()
                .is_some_and(|source| source.starts_with(path))
    }
}

/// 一次性读取不阻塞界面，接收端释放时撤回后台工作。
pub struct ReadTask<T> {
    cancelled: Arc<AtomicBool>,
    result: Receiver<io::Result<T>>,
    disconnected: &'static str,
}

impl<T> ReadTask<T> {
    fn channel(disconnected: &'static str) -> (Self, Sender<io::Result<T>>) {
        let (sender, result) = mpsc::channel();
        (
            Self {
                cancelled: Arc::default(),
                result,
                disconnected,
            },
            sender,
        )
    }

    /// 已知结果直接交付，避免为可见行的本地选区启动线程或触发额外重绘。
    pub(crate) fn ready(value: T, disconnected: &'static str) -> Self {
        let (task, sender) = Self::channel(disconnected);
        sender.send(Ok(value)).expect("任务持有结果接收端");
        task
    }

    /// 在线程中运行只读计算。启动失败同步返回，结果和意外退出均在通知后可领取。
    pub fn spawn(
        name: &'static str,
        disconnected: &'static str,
        notify: Arc<dyn Fn() + Send + Sync>,
        read: impl FnOnce(&AtomicBool) -> io::Result<T> + Send + 'static,
    ) -> io::Result<Self>
    where
        T: Send + 'static,
    {
        let (task, sender) = Self::channel(disconnected);
        let cancelled = task.cancelled.clone();
        thread::Builder::new().name(name.into()).spawn(move || {
            // 只读计算意外退出也必须唤醒界面，否则最后一次轮询可能一直停在等待状态。
            let result = panic::catch_unwind(AssertUnwindSafe(|| read(&cancelled)))
                .unwrap_or_else(|_| Err(io::Error::other(disconnected)));
            if sender.send(result).is_ok() {
                notify();
            }
        })?;
        Ok(task)
    }

    /// 未完成时返回空值；领取一次后调用者应释放任务。
    pub fn poll(&self) -> Option<io::Result<T>> {
        poll_result(&self.result, self.disconnected)
    }

    /// 等待当前结果；调用者须先确认计算只读取可编辑的内存快照。
    pub(crate) fn wait(&self) -> io::Result<T> {
        self.result
            .recv()
            .map_err(|_| io::Error::other(self.disconnected))?
    }
}

impl<T> Drop for ReadTask<T> {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

/// 非阻塞领取后台任务的结果。任务尚未完成时返回空值，发送端提前退出时返回该任务的错误提示。
pub(crate) fn poll_result<T>(
    receiver: &Receiver<io::Result<T>>,
    disconnected: &'static str,
) -> Option<io::Result<T>> {
    match receiver.try_recv() {
        Ok(result) => Some(result),
        Err(TryRecvError::Empty) => None,
        Err(TryRecvError::Disconnected) => Some(Err(io::Error::other(disconnected))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const TIMEOUT: Duration = Duration::from_secs(5);

    #[test]
    fn polling_preserves_results_and_distinguishes_pending_from_disconnected() {
        let (sender, receiver) = mpsc::channel();
        let poll = || poll_result(&receiver, "工作线程已退出");
        assert!(poll().is_none());
        sender.send(Ok(42)).unwrap();
        sender
            .send(Err(io::Error::from(io::ErrorKind::Interrupted)))
            .unwrap();
        drop(sender);
        assert_eq!(poll().unwrap().unwrap(), 42);
        assert_eq!(
            poll().unwrap().unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
        let error = poll().unwrap().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert_eq!(error.to_string(), "工作线程已退出");
    }

    #[test]
    fn a_panicking_read_wakes_the_ui_with_its_failure() {
        let (notified, wake) = mpsc::channel();
        let task = ReadTask::<()>::spawn(
            "test-read",
            "测试读取意外退出",
            Arc::new(move || notified.send(()).unwrap()),
            |_| panic!("测试读取失败"),
        )
        .unwrap();
        wake.recv_timeout(TIMEOUT).unwrap();
        let failure = task.poll().unwrap().unwrap_err();
        assert_eq!(failure.to_string(), "测试读取意外退出");
    }

    #[test]
    fn dropping_a_pending_read_cancels_without_waiting_or_notifying() {
        let (resume, work) = mpsc::channel();
        let (observed, cancellation) = mpsc::channel();
        let (notified, wake) = mpsc::channel();
        let task = ReadTask::spawn(
            "test-read",
            "测试读取意外退出",
            Arc::new(move || notified.send(()).unwrap()),
            move |stop| {
                work.recv_timeout(TIMEOUT).unwrap();
                observed.send(stop.load(Ordering::Relaxed)).unwrap();
                Ok(())
            },
        )
        .unwrap();
        assert!(task.poll().is_none());
        drop(task);
        resume.send(()).unwrap();
        assert!(cancellation.recv_timeout(TIMEOUT).unwrap());
        assert_eq!(
            wake.recv_timeout(TIMEOUT),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
    }
}
