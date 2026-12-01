use std::{
    io,
    sync::mpsc::{Receiver, TryRecvError},
};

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
    use std::sync::mpsc;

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
}
