use super::{
    Session,
    markdown_context::MarkdownBlockState,
    markdown_source::{markdown_page_count, read_session_page},
};
use std::{
    borrow::Cow,
    io,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
};

/// 用户跳转到跨页锚点时才启动查找。按文档顺序读取并立即释放每页，关闭或编辑预览可取消。
pub struct MarkdownPageSearch<T> {
    revision: u64,
    cancelled: Arc<AtomicBool>,
    result: Receiver<io::Result<Option<(u64, T)>>>,
}

impl<T: Send + 'static> MarkdownPageSearch<T> {
    /// 在固定版本上依次调用 visit，首次返回目标就结束；打开或读取失败时报告错误。
    pub fn start(
        session: &Session,
        mut visit: impl FnMut(String, Option<&Path>) -> io::Result<Option<T>> + Send + 'static,
    ) -> io::Result<Self> {
        let document = session.selection_document()?;
        let path = session.path().map(Path::to_owned);
        let shared = session.shared.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        let (send, result) = mpsc::channel();
        thread::Builder::new()
            .name("vast-markdown-anchor".into())
            .spawn(move || {
                let mut scan = || {
                    let mut blocks = MarkdownBlockState::default();
                    for page in 0..markdown_page_count(document.len()) {
                        if stop.load(Ordering::Relaxed) {
                            return Err(io::Error::new(
                                io::ErrorKind::Interrupted,
                                "已取消 Markdown 锚点查找",
                            ));
                        }
                        let text = read_session_page(&shared, &document, page, || {
                            !stop.load(Ordering::Relaxed)
                        })?;
                        let continued = match blocks.decorate(&text) {
                            Cow::Borrowed(_) => None,
                            Cow::Owned(decorated) => Some(decorated),
                        };
                        blocks.advance(&text);
                        if let Some(found) = visit(continued.unwrap_or(text), path.as_deref())? {
                            return Ok(Some((page, found)));
                        }
                    }
                    Ok(None)
                };
                if send.send(scan()).is_ok() {
                    (shared.notify)();
                }
            })?;
        Ok(Self {
            revision: session.revision(),
            cancelled,
            result,
        })
    }

    /// 返回查找所依据的版本，用于在编辑后丢弃过期的跳转。
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// 未结束时返回空值，结束时交付一次目标页与页内位置或读取错误。
    pub fn poll(&self) -> Option<io::Result<Option<(u64, T)>>> {
        match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                Some(Err(io::Error::other("Markdown 锚点查找意外结束")))
            }
        }
    }
}

impl<T> Drop for MarkdownPageSearch<T> {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}
