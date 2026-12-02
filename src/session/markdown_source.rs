//! Markdown 预览按正文的逻辑字节分页，读取和解析均在固定版本的后台任务中完成。

use super::{
    Session, Shared,
    editing::decode_range,
    markdown_context::{MarkdownCheckpoints, MarkdownContext},
};
use crate::{
    document::Document,
    position::{DocumentOffset, NavigationIssue},
};
use std::{
    io,
    path::Path,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
};

/// 预览页按原编码的字节数定位；正常段落的实际切点可在此网格附近微调。
pub const MARKDOWN_PAGE_BYTES: u64 = 64 * 1024;
const BOUNDARY_LOOKBACK: usize = 4 * 1024;
const VISIBLE_PAGE_WORKERS: usize = 3;

/// 空文档也有一页。直接按页号远跳，无需为文件中所有页面分配对象。
pub fn markdown_page_count(length: u64) -> u64 {
    length.div_ceil(MARKDOWN_PAGE_BYTES).max(1)
}

type SharedIndex = Mutex<MarkdownCheckpoints>;

/// 同一版本的可见页共用检查点，关闭最后一个预览后允许回收索引。
#[derive(Default)]
pub(super) struct MarkdownIndexHandle(Mutex<(u64, Weak<SharedIndex>)>);

impl MarkdownIndexHandle {
    fn for_revision(&self, revision: u64) -> io::Result<Arc<SharedIndex>> {
        let mut entry = self
            .0
            .lock()
            .map_err(|_| io::Error::other("Markdown 检查点不可用"))?;
        if entry.0 == revision
            && let Some(index) = entry.1.upgrade()
        {
            return Ok(index);
        }
        let index = Arc::<SharedIndex>::default();
        *entry = (revision, Arc::downgrade(&index));
        Ok(index)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PageKey {
    page: u64,
    revision: u64,
}

/// 一个缓存槽只保存一个已解析页面和一个后台请求。同页编辑期间可继续展示上个版本。
pub struct MarkdownSource<T> {
    session: Weak<Shared>,
    completed: Option<(PageKey, Result<T, String>)>,
    generation: u64,
    settled: Option<PageKey>,
    pending: Option<PendingRead<T>>,
    checkpoints: Option<Arc<SharedIndex>>,
}

impl<T> Default for MarkdownSource<T> {
    fn default() -> Self {
        Self {
            session: Weak::new(),
            completed: None,
            generation: 0,
            settled: None,
            pending: None,
            checkpoints: None,
        }
    }
}

struct PendingRead<T> {
    key: PageKey,
    cancelled: Arc<AtomicBool>,
    result: Receiver<ReadResult<T>>,
}

enum ReadResult<T> {
    Local(T),
    Finished(io::Result<Option<T>>),
}

impl<T: Send + 'static> MarkdownSource<T> {
    /// 在后台读取并解析指定页，返回本缓存的展示代次及解析结果。跨页引用或围栏就绪后更新同页。
    /// 首次未就绪返回空值，越界和读取失败返回错误；快速翻页时不返回上一个页号的结果。
    pub fn update_page<'a>(
        &'a mut self,
        session: &'a Session,
        page: u64,
        prepare: fn(String, Option<&Path>) -> io::Result<T>,
    ) -> Result<Option<(u64, &'a T)>, &'a str> {
        if self.session.as_ptr() != Arc::as_ptr(&session.shared) {
            *self = Self {
                session: Arc::downgrade(&session.shared),
                ..Self::default()
            };
        }
        if let Some(error) = session.shared.failure.get() {
            self.pending = None;
            self.completed = None;
            self.checkpoints = None;
            self.settled = None;
            return Err(error);
        }
        let key = PageKey {
            page,
            revision: session.revision(),
        };
        if let Some(task) = &self.pending {
            if task.key != key {
                task.cancelled.store(true, Ordering::Relaxed);
            }
            let mut finished = false;
            while !finished {
                let message = match task.result.try_recv() {
                    Ok(message) => message,
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        ReadResult::Finished(Err(io::Error::other("Markdown 预览读取线程意外结束")))
                    }
                };
                finished = matches!(message, ReadResult::Finished(_));
                if !task.cancelled.load(Ordering::Relaxed) {
                    if finished {
                        self.settled = Some(task.key);
                    }
                    let result = match message {
                        ReadResult::Local(document) | ReadResult::Finished(Ok(Some(document))) => {
                            Some(Ok(document))
                        }
                        ReadResult::Finished(Err(error)) => Some(Err(error.to_string())),
                        ReadResult::Finished(Ok(None)) => None,
                    };
                    if let Some(result) = result {
                        self.generation += 1;
                        self.completed = Some((task.key, result));
                    }
                }
            }
            if finished {
                self.pending = None;
            }
        }
        if self.pending.is_none()
            && self.settled != Some(key)
            && session.current_document().is_some()
        {
            let task = session
                .markdown_index
                .for_revision(key.revision)
                .and_then(|index| {
                    self.checkpoints = Some(index.clone());
                    PendingRead::start(session, key, prepare, index)
                });
            self.settled = None;
            match task {
                Ok(task) => self.pending = task,
                Err(error) => {
                    self.settled = Some(key);
                    self.completed = Some((key, Err(error.to_string())));
                }
            }
        }
        match &self.completed {
            Some((done, Ok(source))) if done.page == page => Ok(Some((self.generation, source))),
            Some((done, Err(error))) if *done == key => Err(error),
            _ => Ok(None),
        }
    }
}

/// 已淘汰的页也占用名额直到解析真正退出，防止拖动滚动条时堆积线程。
struct WorkerPermit(Arc<Shared>);

impl WorkerPermit {
    fn acquire(shared: &Arc<Shared>) -> Option<Self> {
        shared
            .markdown_workers
            .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count < VISIBLE_PAGE_WORKERS).then_some(count + 1)
            })
            .ok()
            .map(|_| Self(shared.clone()))
    }
}

impl Drop for WorkerPermit {
    fn drop(&mut self) {
        self.0.markdown_workers.fetch_sub(1, Ordering::Release);
        (self.0.notify)();
    }
}

impl<T: Send + 'static> PendingRead<T> {
    /// 先交付本页，后处理依赖其他页面的语法；各阶段只访问启动时的快照。
    fn start(
        session: &Session,
        key: PageKey,
        prepare: fn(String, Option<&Path>) -> io::Result<T>,
        checkpoints: Arc<SharedIndex>,
    ) -> io::Result<Option<Self>> {
        let Some(permit) = WorkerPermit::acquire(&session.shared) else {
            return Ok(None);
        };
        let document = session.selection_document()?;
        let path = session.path().map(Path::to_owned);
        let shared = session.shared.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        let (sender, result) = mpsc::channel();
        thread::Builder::new()
            .name("vast-markdown-source".into())
            .spawn(move || {
                let mut active = || !stop.load(Ordering::Relaxed);
                let mut prepare_page = || -> io::Result<Option<T>> {
                    let count = markdown_page_count(document.len());
                    let read = |page| {
                        read_session_page(&shared, &document, page, || {
                            !stop.load(Ordering::Relaxed)
                        })
                    };
                    let text = read(key.page)?;
                    let context = (count > 1)
                        .then(|| MarkdownContext::new(key.page, &text))
                        .flatten();
                    if let Some(context) = context {
                        // 页首可能仍在前一页的代码块内。先展示纯文本，避免尚未确认的图片或 HTML 触发资源读取。
                        let provisional =
                            key.page != 0 && (text.contains("![") || text.contains('<'));
                        let local = if provisional {
                            literal_page(&text)
                        } else {
                            text.clone()
                        };
                        let local = prepare(local, path.as_deref())?;
                        if !active() || sender.send(ReadResult::Local(local)).is_err() {
                            return Ok(None);
                        }
                        (shared.notify)();
                        let original = provisional.then(|| text.clone());
                        let text = context
                            .resolve(text, &mut active, read, count, &checkpoints)?
                            .or(original);
                        text.map(|text| prepare(text, path.as_deref())).transpose()
                    } else {
                        prepare(text, path.as_deref()).map(Some)
                    }
                };
                let prepared = prepare_page();
                if sender.send(ReadResult::Finished(prepared)).is_err() {
                    debug_assert!(stop.load(Ordering::Relaxed), "只有淘汰的页才会断开接收端");
                }
                drop(permit);
            })?;
        Ok(Some(Self {
            key,
            cancelled,
            result,
        }))
    }
}

impl<T> Drop for PendingRead<T> {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

/// 未确认的页包在无法被本页原文闭合的围栏中，CommonMark 将整个片段作为代码处理。
fn literal_page(text: &str) -> String {
    let longest = text.split(|c| c != '~').map(str::len).max().unwrap_or(0);
    let fence = "~".repeat((longest + 1).max(3));
    format!("{fence}\n{text}\n{fence}")
}

/// 以有限回看选取共同页界。优先完整空行，其次普通换行，巨行只能按编码标量拆分。
fn page_boundary(
    document: &Document,
    page: u64,
    keep_going: &mut impl FnMut() -> bool,
) -> io::Result<u64> {
    let nominal = page.saturating_mul(MARKDOWN_PAGE_BYTES).min(document.len());
    if nominal == 0 || nominal == document.len() {
        return Ok(nominal);
    }
    let encoding = document.encoding();
    let unit = encoding.unit_bytes();
    let base = nominal - BOUNDARY_LOOKBACK as u64;
    let bytes = document.read(DocumentOffset(base), BOUNDARY_LOOKBACK + unit)?;
    let mut last_break = None;
    let mut last_paragraph = None;
    for at in encoding.breaks(&bytes[..BOUNDARY_LOOKBACK]) {
        if at >= unit
            && encoding.ascii(&bytes, at) == Some(b'\n')
            && encoding.ascii(&bytes, at - unit) == Some(b'\r')
        {
            continue;
        }
        let end = at + encoding.break_width(&bytes, at);
        if end > BOUNDARY_LOOKBACK {
            // 原网格边界落在 CRLF 之间，保留它给下一页。
            return Ok(base + last_paragraph.or(last_break).unwrap_or(at) as u64);
        }
        if let Some(previous) = last_break
            && (previous..at)
                .step_by(unit)
                .all(|at| matches!(encoding.ascii(&bytes, at), Some(b' ' | b'\t')))
        {
            last_paragraph = Some(end);
        }
        last_break = Some(end);
    }
    if let Some(end) = last_paragraph.or(last_break) {
        return Ok(base + end as u64);
    }
    document.preview_scalar_start(nominal, keep_going)
}

/// 仅当目标处的 GB 边界确实有歧义才等待共享行索引，不为预览另外扫描前面的文件。
pub(super) fn read_session_page(
    shared: &Shared,
    document: &Document,
    page: u64,
    mut keep_going: impl FnMut() -> bool,
) -> io::Result<String> {
    match read_page(document, page, &mut keep_going) {
        Err(error)
            if matches!(
                NavigationIssue::cause(&error),
                Some(NavigationIssue::PendingGbBoundary(_))
            ) =>
        {
            let end = ((page + 1).saturating_mul(MARKDOWN_PAGE_BYTES)).min(document.len());
            while shared.index.scanned() < end {
                if !keep_going() {
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "已取消 Markdown 页读取",
                    ));
                }
                if let Some(error) = shared.failure.get() {
                    return Err(io::Error::other(error.clone()));
                }
                thread::sleep(super::INDEX_WAKE_INTERVAL);
            }
            read_page(document, page, keep_going)
        }
        result => result,
    }
}

/// 读取指定页的原始正文；相邻页共用同一边界函数，不重复或丢弃行尾及残缺编码字节。
pub(super) fn read_page(
    document: &Document,
    page: u64,
    mut keep_going: impl FnMut() -> bool,
) -> io::Result<String> {
    if page >= markdown_page_count(document.len()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Markdown 页码超出文档范围",
        ));
    }
    if !keep_going() {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "已取消 Markdown 页读取",
        ));
    }
    document.validate()?;
    let start = page_boundary(document, page, &mut keep_going)?;
    let end = page_boundary(document, page + 1, &mut keep_going)?;
    match document {
        Document::Edited(snapshot) => snapshot.utf8_text(start..end),
        Document::Source { .. } => decode_range(document, start..end, false, keep_going),
    }
}

#[cfg(test)]
mod tests;
