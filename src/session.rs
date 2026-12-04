mod caret_position;
#[cfg(test)]
mod class_tests;
mod editing;
mod highlighting;
mod json_preview;
mod markdown_context;
mod markdown_scan;
mod markdown_source;
mod selection;
pub use caret_position::CaretPositionTask;
pub use json_preview::JsonFormatTask;
pub use markdown_context::{
    footnote_anchor as markdown_footnote_anchor, footnote_link as markdown_footnote_link,
    visible_html as markdown_visible_html,
};
pub use markdown_scan::MarkdownPageSearch;
pub use markdown_source::{MARKDOWN_PAGE_BYTES, MarkdownSource, markdown_page_count};
pub use selection::{SelectionTask, SelectionUnit};

use std::{
    fmt, io,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use crate::{
    document::{Document, PageCache},
    edit::{EDIT_LIMIT_BYTES, EditHistory, EditSnapshot},
    encoding::TextEncoding,
    highlight::{LanguageMode, SyntaxLanguage},
    line_index::LineIndex,
    position::{NavigationIssue, SourceOffset},
    search::{SearchCounts, SearchOptions, SearchStatus, SearchWorker},
    storage::Source,
    viewport::{HorizontalLayout, View, WrappedLayout, load_exact_view, load_view, move_rows},
};

const INDEX_WAKE_INTERVAL: Duration = Duration::from_millis(32);
const INDEX_REPAINT_INTERVAL: Duration = Duration::from_millis(150);

/// 字节从零开始，行号从一开始。相对移动的基准是最近一次导航所在的位置。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Navigation {
    Byte(u64),
    Line(u64),
    /// 将指定字节或逻辑行尽量置于可见区域中央。字节目标同时决定应露出的行内位置。
    CenterByte(u64),
    CenterLine(u64),
    /// 只移动纵向视口，按行或按近似字节位置定位，保留当前横向列。
    ScrollToLine(u64),
    ScrollToByte(u64),
    Rows(i32),
    /// 按显示列移动整个视口。
    Horizontal(i32),
    /// 定位到横向滚动条上的显示列。
    HorizontalTo(u64),
    Refresh,
}

/// 已完成索引的连续正文范围，以字节计。
#[derive(Clone, Copy, Debug, Default)]
pub struct IndexProgress {
    pub scanned: u64,
    pub complete: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ColumnOrigin {
    Current,
    Anchor,
    Column(u64),
}

/// 同一批拖动只需要最后一个绝对目标，连续滚轮增量则必须累加。
struct Request {
    serial: u64,
    target: Option<Navigation>,
    row_delta: i32,
    column_origin: ColumnOrigin,
    column_delta: i64,
    rows: usize,
    columns: usize,
    word_wrap: bool,
}

impl Request {
    fn new(serial: u64, rows: usize, columns: usize, word_wrap: bool) -> Self {
        Self {
            serial,
            target: None,
            row_delta: 0,
            column_origin: ColumnOrigin::Current,
            column_delta: 0,
            rows,
            columns,
            word_wrap,
        }
    }

    fn push(&mut self, action: Navigation) {
        match action {
            Navigation::Byte(_)
            | Navigation::Line(_)
            | Navigation::CenterByte(_)
            | Navigation::CenterLine(_) => {
                self.target = Some(action);
                self.row_delta = 0;
                self.column_origin = ColumnOrigin::Anchor;
                self.column_delta = 0;
            }
            Navigation::ScrollToLine(_) | Navigation::ScrollToByte(_) => {
                self.target = Some(action);
                self.row_delta = 0;
                // 先前同批提交的横向移动继续生效，纵条不选择行内字节。
                if self.column_origin == ColumnOrigin::Anchor {
                    self.column_origin = ColumnOrigin::Current;
                }
            }
            Navigation::Rows(delta) => {
                self.row_delta = self.row_delta.saturating_add(delta);
            }
            Navigation::Horizontal(delta) => {
                self.column_delta = self.column_delta.saturating_add(i64::from(delta));
            }
            Navigation::HorizontalTo(column) => {
                self.column_origin = ColumnOrigin::Column(column);
                self.column_delta = 0;
            }
            Navigation::Refresh => {}
        }
    }

    /// 调整尺寸要保留等待中的跳转，尚未执行的滚轮步数也要带入最新请求。
    fn merge_waiting(&mut self, waiting: Self) {
        let refresh = self.row_delta == 0
            && self.column_delta == 0
            && self.column_origin == ColumnOrigin::Current;
        // 横移不撤销正在等待读取的纵条定位，否则滑块和正文会停在不同位置。
        let keeps_scroll_target = self.row_delta == 0
            && matches!(
                waiting.target,
                Some(Navigation::ScrollToByte(_) | Navigation::ScrollToLine(_))
            );
        if self.target.is_some() || (waiting.target.is_some() && !refresh && !keeps_scroll_target) {
            return;
        }
        if self.word_wrap != waiting.word_wrap {
            // 重排仍指向等待索引的逻辑行或字节，但旧布局的横移和行步数不能换算。
            if let Some(target) = waiting.target {
                self.push(target);
            }
            return;
        }
        self.target = waiting.target;
        if self.column_origin == ColumnOrigin::Current {
            self.column_origin = waiting.column_origin;
            self.column_delta = waiting.column_delta.saturating_add(self.column_delta);
        }
        self.row_delta = waiting.row_delta.saturating_add(self.row_delta);
    }
}

#[derive(Default)]
struct Mailbox {
    stop: bool,
    request: Option<Request>,
    reply: Option<(u64, io::Result<View>)>,
    resolved_line: Option<(u64, u64)>,
    edited_document: Option<Arc<Document>>,
    // 读线程休眠时登记最低可用前缀，只在推进等待中的导航或行号时唤醒它。
    wake_at_byte: Option<u64>,
}

struct DocumentMetrics {
    document: Arc<Document>,
    language: Option<SyntaxLanguage>,
    line_number_digits: u32,
    editable: Result<EditSnapshot, &'static str>,
    source: Arc<Source>,
}

/// 同一次纵条拖动允许逐帧预览。反向拖动后，只显示位于已显示位置和新目标之间的结果。
#[derive(Clone, Copy)]
struct DragPreview {
    first_serial: u64,
    target: Navigation,
    dimensions: (usize, usize),
}

impl DragPreview {
    /// 已完成视口须来自本次拖动，且位于当前画面与最新指针目标之间，反向后越过目标的结果失效。
    fn accepts(self, serial: u64, shown: &View, next: &View) -> bool {
        if serial < self.first_serial {
            return false;
        }
        let (from, to, candidate) = match self.target {
            Navigation::ScrollToByte(to) => (shown.anchor, to, next.anchor),
            Navigation::ScrollToLine(to) => match (shown.first_line_number, next.first_line_number)
            {
                (Some(from), Some(candidate)) => (from, to, candidate),
                _ => return false,
            },
            _ => return false,
        };
        (from.min(to)..=from.max(to)).contains(&candidate)
    }
}

/// 保留第一次后台失败。界面借用稳定的文案，后续操作可继续取得同一个底层错误。
#[derive(Debug)]
struct ReadFailure {
    message: String,
    cause: io::Error,
}

impl fmt::Display for ReadFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ReadFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cause)
    }
}

impl ReadFailure {
    fn as_io_error(self: &Arc<Self>) -> io::Error {
        io::Error::new(self.cause.kind(), self.clone())
    }
}

struct Shared {
    mailbox: Mutex<Mailbox>,
    changed: Condvar,
    document_metrics: OnceLock<DocumentMetrics>,
    failure: OnceLock<Arc<ReadFailure>>,
    index: LineIndex,
    viewport_reads: AtomicU64,
    markdown_workers: AtomicUsize,
    editing: AtomicBool,
    notify: Arc<dyn Fn() + Send + Sync>,
}

/// 旧正文只搭配其原有配色显示；新视口先到时，在这里等同一编辑请求的可见页全部完成。
struct EditFrame {
    previous: View,
    colors: Arc<[crate::SyntaxSpan]>,
    serial: u64,
    pending: Option<View>,
}

/// 每次打开独立会话并持有自己的工作线程。切换文件时旧结果只会送回旧会话。
pub struct Session {
    path: Option<PathBuf>,
    shared: Arc<Shared>,
    search: SearchWorker,
    highlight: Option<highlighting::Highlighting>,
    detected_language: Option<SyntaxLanguage>,
    language_mode: LanguageMode,
    highlight_requested: bool,
    serial: u64,
    loading: bool,
    view: Option<View>,
    edit_frame: Option<EditFrame>,
    error: Option<String>,
    drag_preview: Option<DragPreview>,
    vertical_scroll_target: Option<Navigation>,
    history: Option<EditHistory>,
    edited_document: Option<Arc<Document>>,
    saved_source: Option<Arc<Source>>,
    saved_revision: Option<u64>,
    dimensions: (usize, usize),
    edit_anchor: u64,
    word_wrap: bool,
    markdown_index: markdown_source::MarkdownIndexHandle,
    pub(crate) save_in_progress: Arc<AtomicBool>,
}

impl Session {
    /// 启动本地文件会话。视口线程创建错误同步返回，后续打开、读取和索引错误通过 poll 交付。
    /// 视口、索引与搜索线程都可能调用 notify，回调只需唤醒界面。
    pub fn open(path: PathBuf, notify: impl Fn() + Send + Sync + 'static) -> io::Result<Self> {
        Self::open_with_encoding(path, None, notify)
    }

    /// 在读取线程确定编码。无 BOM 且未指定编码时自动识别，所有导航沿用所选编码的正文字节。
    pub fn open_with_encoding(
        path: PathBuf,
        preferred: Option<TextEncoding>,
        notify: impl Fn() + Send + Sync + 'static,
    ) -> io::Result<Self> {
        Self::start(
            Some(std::path::absolute(path)?),
            preferred,
            None,
            Arc::new(notify),
        )
    }

    /// 创建可立即编辑的 UTF-8 空文档。首次保存前没有磁盘路径，视口线程创建失败时返回错误。
    pub fn untitled(notify: impl Fn() + Send + Sync + 'static) -> io::Result<Self> {
        Self::start(None, None, None, Arc::new(notify))
    }

    fn start(
        path: Option<PathBuf>,
        preferred: Option<TextEncoding>,
        saved_source: Option<Arc<Source>>,
        notify: Arc<dyn Fn() + Send + Sync>,
    ) -> io::Result<Self> {
        let search = SearchWorker::new(notify.clone());
        let (history, edited_document) = if path.is_none() {
            let snapshot = EditSnapshot::from_bytes(&[], TextEncoding::Utf8, false)?;
            let document = Arc::new(Document::Edited(snapshot.clone()));
            (Some(EditHistory::new(snapshot)), Some(document))
        } else {
            (None, None)
        };
        let shared = Arc::new(Shared {
            mailbox: Mutex::new(Mailbox {
                request: Some(Request::new(0, 48, 120, false)),
                ..Default::default()
            }),
            changed: Condvar::new(),
            document_metrics: OnceLock::new(),
            failure: OnceLock::new(),
            index: LineIndex::default(),
            viewport_reads: AtomicU64::new(0),
            markdown_workers: AtomicUsize::new(0),
            editing: AtomicBool::new(edited_document.is_some()),
            notify,
        });
        let worker = shared.clone();
        let worker_path = path.clone();
        let initial_document = edited_document.clone();
        thread::Builder::new()
            .name("vast-reader".into())
            .spawn(move || {
                let path = worker_path.as_deref();
                let result = match path {
                    Some(path) => worker.run(path, preferred, saved_source),
                    None => worker.read_views(initial_document.expect("未命名会话已建立空快照")),
                };
                if let Err(error) = result {
                    let mailbox = worker.mailbox.lock().expect("请求邮箱已损坏");
                    let stage = if path.is_some() {
                        "打开文档"
                    } else {
                        "读取视口"
                    };
                    worker.fail(stage, path, error, mailbox);
                }
            })?;
        let detected_language = path.as_deref().and_then(SyntaxLanguage::from_path);
        let mut session = Self {
            path,
            shared,
            search,
            highlight: None,
            detected_language,
            language_mode: LanguageMode::Auto,
            highlight_requested: true,
            serial: 0,
            loading: true,
            view: None,
            edit_frame: None,
            error: None,
            drag_preview: None,
            vertical_scroll_target: None,
            history,
            edited_document,
            saved_source: None,
            saved_revision: Some(0),
            dimensions: (48, 120),
            edit_anchor: 0,
            word_wrap: false,
            save_in_progress: Arc::default(),
            markdown_index: Default::default(),
        };
        session.set_highlight_enabled(true);
        Ok(session)
    }

    /// 返回当前视口是否按窗口宽度软换行。
    pub fn word_wrap(&self) -> bool {
        self.word_wrap
    }

    /// 切换软换行后以当前可见的首字节重新排版，文档内容和编辑历史不参与变化。
    pub fn set_word_wrap(&mut self, enabled: bool) {
        if self.word_wrap != enabled {
            self.word_wrap = enabled;
            self.vertical_scroll_target = None;
            let target = self
                .view
                .as_ref()
                .filter(|_| !self.loading)
                .and_then(|view| view.rows.first())
                .map_or(Navigation::Refresh, |row| Navigation::Byte(row.start));
            self.navigate(target, self.dimensions.0, self.dimensions.1);
        }
    }

    /// 提交导航目标和视口尺寸，合并未执行的请求。调用线程只更新邮箱。
    pub fn navigate(&mut self, action: Navigation, rows: usize, columns: usize) {
        if self.shared.failure.get().is_some() {
            return;
        }
        self.dimensions = (rows, columns);
        let next_serial = self.serial + 1;
        if let Some(frame) = &mut self.edit_frame {
            frame.pending = None;
            // 行号变宽或窗口重排会刷新同一次编辑。真正的导航才优先交付新位置。
            if action == Navigation::Refresh && frame.serial == self.serial {
                frame.serial = next_serial;
            }
        }
        self.serial = next_serial;
        self.drag_preview = match action {
            Navigation::ScrollToByte(_) | Navigation::ScrollToLine(_) => {
                self.vertical_scroll_target = Some(action);
                let first_serial = self
                    .drag_preview
                    .filter(|previous| {
                        std::mem::discriminant(&previous.target) == std::mem::discriminant(&action)
                            && previous.dimensions == (rows, columns)
                    })
                    .map_or(self.serial, |previous| previous.first_serial);
                Some(DragPreview {
                    first_serial,
                    target: action,
                    dimensions: (rows, columns),
                })
            }
            Navigation::Horizontal(_) | Navigation::HorizontalTo(_) | Navigation::Refresh => None,
            _ => {
                self.vertical_scroll_target = None;
                None
            }
        };
        self.loading = true;
        if action != Navigation::Refresh {
            self.error = None;
        }
        let mut mailbox = self.shared.mailbox.lock().expect("请求邮箱已损坏");
        let request = mailbox
            .request
            .get_or_insert_with(|| Request::new(self.serial, rows, columns, self.word_wrap));
        if request.word_wrap != self.word_wrap {
            let previous = std::mem::replace(
                request,
                Request::new(self.serial, rows, columns, self.word_wrap),
            );
            request.merge_waiting(previous);
        }
        request.serial = self.serial;
        request.rows = rows;
        request.columns = columns;
        request.push(action);
        self.shared.changed.notify_one();
    }

    /// 接收最新结果。旧请求即使晚到也不能覆盖当前视口。
    pub fn poll(&mut self) {
        self.drag_preview = None;
        self.receive_reply();
    }

    /// 按住纵向滚动条时接收同一方向的已完成视口，最新目标仍在加载时保持加载状态。
    pub fn poll_drag_preview(&mut self) {
        self.receive_reply();
    }

    /// 返回最近一次纵条定位的原始字节或行号。松开和后台对齐行首后，滑块仍可使用同一坐标。
    pub fn vertical_scroll_target(&self) -> Option<Navigation> {
        self.vertical_scroll_target
    }

    fn receive_reply(&mut self) {
        if self.shared.failure.get().is_some() {
            self.loading = false;
            self.view = None;
            self.edit_frame = None;
            self.vertical_scroll_target = None;
            self.search.cancel();
            self.highlight = None;
            return;
        }
        let (reply, resolved_line) = {
            let mut mailbox = self.shared.mailbox.lock().expect("结果邮箱已损坏");
            (mailbox.reply.take(), mailbox.resolved_line.take())
        };
        if self.detected_language.is_none()
            && let Some(language) = self
                .shared
                .document_metrics
                .get()
                .filter(|metrics| Some(metrics.source.path()) == self.path.as_deref())
                .and_then(|metrics| metrics.language)
        {
            self.set_detected_language(Some(language));
        }
        if let Some((serial, result)) = reply
            && (serial == self.serial
                || self
                    .drag_preview
                    .zip(self.view.as_ref())
                    .is_some_and(|(drag, shown)| {
                        result
                            .as_ref()
                            .is_ok_and(|next| drag.accepts(serial, shown, next))
                    }))
        {
            if let Some(drag) = &mut self.drag_preview {
                drag.first_serial = serial;
            }
            match result {
                Ok(view) => {
                    self.loading = serial != self.serial || view.horizontal_pending;
                    // 远跳可先于顺序索引到达非法字节，状态栏应立即反映已知的解码异常。
                    if view.rows.iter().any(|row| !row.invalid.is_empty()) {
                        self.shared.index.mark_invalid_encoding();
                    }
                    if let Some(highlight) = &mut self.highlight {
                        highlight.requested_rows = None;
                    }
                    if let Some(frame) = &mut self.edit_frame
                        && frame.serial == serial
                        && !frame.colors.is_empty()
                        && let Some(highlight) = &mut self.highlight
                    {
                        let document = self.edited_document.as_ref().expect("编辑视口已有快照");
                        highlight.request(document.clone(), &view.rows);
                        frame.pending = Some(view);
                    } else {
                        self.edit_frame = None;
                        self.view = Some(view);
                    }
                }
                Err(error) => {
                    self.edit_frame = None;
                    self.loading = false;
                    self.error = Some(error.to_string());
                    self.vertical_scroll_target = None;
                }
            }
        }
        self.finish_edit_view();
        // 同一只读会话中，同一字节锚点的行号恒定。切换位置后旧补丁自然失效。
        if self.edited_document.is_none()
            && let Some((anchor, number)) = resolved_line
            && let Some(view) = &mut self.view
            && view.anchor == anchor
        {
            view.first_line_number = Some(number);
            view.estimated_first_line_number = None;
        }
    }

    /// 一次切换正文和配色。无词元、关闭高亮或着色出错时都能继续显示新版正文。
    fn finish_edit_view(&mut self) {
        if let Some(frame) = self.edit_frame.take_if(|frame| {
            frame.pending.is_some()
                && self
                    .highlight
                    .as_ref()
                    .is_none_or(highlighting::Highlighting::is_complete)
        }) {
            self.view = frame.pending;
        }
    }

    /// 返回打开或另存为时使用的绝对路径，保留符号链接名称；未命名文档返回空值。
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// 只有实际从字节码还原的只读快照才按反编译源码显示。
    pub fn is_decompiled(&self) -> bool {
        self.shared
            .document_metrics
            .get()
            .is_some_and(|metrics| metrics.source.is_decompiled())
    }

    /// 只返回当前文档版本的视口，供定位和命中测试使用。
    pub fn view(&self) -> Option<&View> {
        self.view.as_ref()
    }

    /// 编辑结果在途时继续绘制上一版正文及其配色，避免向屏幕提交空白帧。
    pub fn view_for_paint(&self) -> Option<(&View, Arc<[crate::SyntaxSpan]>)> {
        if let Some(view) = &self.view {
            return Some((view, self.highlight_spans()));
        }
        self.edit_frame
            .as_ref()
            .map(|frame| (&frame.previous, frame.colors.clone()))
    }
    /// 返回去除 BOM 的正文长度，打开完成前为空。
    pub fn length(&self) -> Option<u64> {
        self.current_document().map(|document| document.len())
    }

    fn not_ready() -> io::Error {
        io::Error::new(
            io::ErrorKind::WouldBlock,
            "The file is still opening. Try again shortly.",
        )
    }

    pub(crate) fn current_document(&self) -> Option<&Arc<Document>> {
        self.edited_document.as_ref().or_else(|| {
            self.shared
                .document_metrics
                .get()
                .map(|metrics| &metrics.document)
        })
    }

    /// 从正文逻辑字节 start 查找下一处，并在后台统计 query 在整份快照中的命中。
    /// options 控制正则和大小写。打开或参数错误同步返回，后台错误通过 search_status 交付。
    pub fn start_search(
        &mut self,
        query: &str,
        start: u64,
        options: SearchOptions,
    ) -> io::Result<()> {
        if let Some(failure) = self.shared.failure.get() {
            self.search.cancel();
            return Err(failure.as_io_error());
        }
        let document = self
            .current_document()
            .cloned()
            .ok_or_else(Self::not_ready)?;
        self.search.start(document, query, start, options)
    }

    /// 取消本会话的查找并丢弃已有结果。可重复调用。
    pub fn cancel_search(&mut self) {
        self.search.cancel();
    }

    /// 返回当前请求的进度或命中区间。源文件失效时优先返回会话错误。
    pub fn search_status(&self) -> SearchStatus {
        match self.shared.failure.get() {
            Some(failure) => SearchStatus::Failed(failure.message.clone()),
            None => self.search.status(),
        }
    }

    /// 返回当前查询的一基命中序号和全文件总数。尚未确定的值为空。
    pub fn search_counts(&self) -> SearchCounts {
        if self.shared.failure.get().is_some() {
            return SearchCounts::default();
        }
        self.search.counts()
    }
    /// 返回本次打开时为最长行号预留的位数，打开完成前为空。
    pub fn line_number_digits(&self) -> Option<u32> {
        let initial = self
            .shared
            .document_metrics
            .get()
            .map(|metrics| metrics.line_number_digits);
        initial.max(
            self.history
                .as_ref()
                .map(|history| history.current.line_count().ilog10() + 1),
        )
    }
    /// 整份快照的逻辑行数，包含末尾换行产生的空行。索引尚未完成时为空。
    pub fn line_count(&self) -> Option<u64> {
        if let Some(history) = &self.history {
            return Some(history.current.line_count());
        }
        self.shared.index.line_count()
    }
    /// 返回后台索引进度，界面可在索引完成前继续导航。
    pub fn progress(&self) -> IndexProgress {
        if let Some(document) = &self.edited_document {
            return IndexProgress {
                scanned: document.len(),
                complete: true,
            };
        }
        let scanned = self.shared.index.scanned();
        IndexProgress {
            scanned,
            complete: self.length() == Some(scanned),
        }
    }
    /// 返回导航输入错误或文件读取失败原因。
    pub fn error(&self) -> Option<&str> {
        self.shared
            .failure
            .get()
            .map(|failure| failure.message.as_str())
            .or(self.error.as_deref())
    }
    /// 当前最新请求是否仍在处理。
    pub fn is_loading(&self) -> bool {
        self.loading || self.edit_frame.is_some()
    }
    /// 累计视口缺页读取的字节数。行索引维护独立的顺序读取进度。
    pub fn viewport_bytes_read(&self) -> u64 {
        self.shared.viewport_reads.load(Ordering::Relaxed)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.shared.mailbox.lock().expect("请求邮箱已损坏").stop = true;
        self.shared.changed.notify_one();
    }
}

/// 在所有可见逻辑行就绪后统一裁切。超出本批测量预算时返回可取消的续算请求。
fn project_columns(
    layout: &mut HorizontalLayout,
    cache: &mut PageCache,
    view: &mut View,
    request: &Request,
    current: u64,
) -> io::Result<Option<Request>> {
    let mut target = match request.column_origin {
        ColumnOrigin::Column(target) => Some(target),
        ColumnOrigin::Current => Some(current),
        ColumnOrigin::Anchor => match request.target {
            Some(Navigation::CenterByte(byte)) => {
                Some(layout.reveal_byte(cache, view, byte, request.columns)?)
            }
            _ => None,
        },
    };
    if request.column_delta != 0 {
        let origin = match target {
            Some(column) => column,
            None => {
                // 同一批中发生字节跳转和横滚时，先确定目标字节在局部窗口的显示列。
                let mut initial = view.clone();
                layout.project(cache, &mut initial, None, request.columns)?;
                initial.horizontal_offset
            }
        };
        target = Some(origin.saturating_add_signed(request.column_delta));
    }
    layout.project(cache, view, target, request.columns)?;
    Ok(view.horizontal_pending.then(|| {
        let mut retry = Request::new(request.serial, request.rows, request.columns, false);
        retry.column_origin = target.map_or(ColumnOrigin::Anchor, ColumnOrigin::Column);
        retry
    }))
}

/// 只接受导航自己产生的原因；已覆盖的检查点无法通过再次等待取得进展。
fn recover_navigation(error: io::Error, scanned: u64) -> io::Result<NavigationIssue> {
    let issue = error.downcast::<NavigationIssue>()?;
    if matches!(issue, NavigationIssue::PendingGbBoundary(checkpoint) if checkpoint <= scanned) {
        return Err(issue.into());
    }
    Ok(issue)
}

impl Shared {
    /// 任一工作线程发现快照失效时同时停止两端，唤醒等待导航的界面。
    fn fail(
        &self,
        stage: &'static str,
        path: Option<&Path>,
        cause: io::Error,
        mut mailbox: MutexGuard<'_, Mailbox>,
    ) {
        self.failure.get_or_init(|| {
            let message = match path {
                Some(path) => format!("{stage}失败（{}）：{cause}", path.display()),
                None => format!("{stage}失败（未命名文档）：{cause}"),
            };
            Arc::new(ReadFailure { message, cause })
        });
        mailbox.stop = true;
        drop(mailbox);
        self.changed.notify_one();
        (self.notify)();
    }

    /// 只在交付首个视口或首次导航确实需要索引后启动。每份快照至多分配一个扫描线程。
    fn start_index(self: &Arc<Self>, document: Arc<Document>) -> io::Result<()> {
        let worker = self.clone();
        thread::Builder::new()
            .name("vast-index".into())
            .spawn(move || {
                if let Err(error) = worker.scan_document(&document) {
                    let mailbox = worker.mailbox.lock().expect("请求邮箱已损坏");
                    if !worker.editing.load(Ordering::Acquire) {
                        let path = match document.as_ref() {
                            Document::Source { source, .. } => Some(source.path()),
                            Document::Edited(_) => None,
                        };
                        worker.fail("构建行索引", path, error, mailbox);
                    }
                }
            })?;
        Ok(())
    }

    /// 单线程顺序构建摘要，避免快速导航抢占索引。每块检查取消，按时间合并唤醒和重绘。
    fn scan_document(&self, document: &Document) -> io::Result<()> {
        let mut wake_at = Instant::now();
        let mut repaint_at = wake_at;
        loop {
            if self.editing.load(Ordering::Acquire) {
                return Ok(());
            }
            let now = Instant::now();
            let scanned = self.index.scanned();
            let complete = scanned == document.len();
            {
                let mailbox = self.mailbox.lock().expect("请求邮箱已损坏");
                if mailbox.stop {
                    return Ok(());
                }
                if mailbox.wake_at_byte.is_some_and(|needed| scanned >= needed)
                    && (complete || now >= wake_at)
                {
                    // 使用同一互斥锁与导航线程的条件等待配对，避免漏掉最后一次进度。
                    self.changed.notify_one();
                    wake_at = now + INDEX_WAKE_INTERVAL;
                }
            }
            if complete || now >= repaint_at {
                document.validate()?;
                (self.notify)();
                repaint_at = now + INDEX_REPAINT_INTERVAL;
            }
            if complete {
                return Ok(());
            }
            self.index.scan_next(document)?;
        }
    }

    fn run(
        self: &Arc<Self>,
        path: &Path,
        preferred: Option<TextEncoding>,
        saved_source: Option<Arc<Source>>,
    ) -> io::Result<()> {
        let source = match saved_source {
            Some(source) => source,
            None => {
                let input = Source::open(path)?;
                let source = if crate::class_preview::is_class(path) {
                    let text = crate::class_preview::decompile(path, || {
                        self.mailbox.lock().expect("请求邮箱已损坏").stop
                    })?;
                    input.with_decompiled_text(text)?
                } else {
                    input
                };
                Arc::new(source)
            }
        };
        // 只为可编辑文件读取全文；同一份原字节用于编码判定和编辑快照，避免重复读盘。
        let contents = if source.is_decompiled() {
            Err("反编译源码为只读，可另存为 Java 源文件。")
        } else if source.is_preview() {
            Err("JSON 格式化预览为只读")
        } else if source.len() > EDIT_LIMIT_BYTES {
            Err("File exceeds 64 MiB")
        } else if source.is_read_only()? {
            Err("File permissions are read-only")
        } else {
            let mut bytes = vec![0; source.len() as usize];
            source.read_exact(SourceOffset(0), &mut bytes)?;
            Ok(bytes)
        };
        let mut document = Arc::new(Document::from_source(
            source.clone(),
            if source.is_decompiled() {
                Some(TextEncoding::Utf8)
            } else {
                preferred
            },
            contents.as_deref().ok(),
        )?);
        let header = (source.len() - document.len()) as usize;
        let body = contents.as_deref().ok().map(|bytes| &bytes[header..]);
        let language = if source.is_decompiled() {
            Some(SyntaxLanguage::Java)
        } else {
            SyntaxLanguage::detect(path, &document, body)?
        };
        let editable = match contents {
            Err(reason) => Err(reason),
            Ok(bytes) => {
                let encoding = document.encoding();
                match EditSnapshot::from_bytes(&bytes[header..], encoding, header != 0) {
                    Ok(snapshot) => Ok(snapshot),
                    Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                        self.index.mark_invalid_encoding();
                        Err(match encoding {
                            TextEncoding::Utf8 => "File contains invalid UTF-8",
                            TextEncoding::Utf16Le => "File contains invalid UTF-16LE",
                            TextEncoding::Utf16Be => "File contains invalid UTF-16BE",
                            TextEncoding::Gbk => "File contains invalid GBK",
                            TextEncoding::Gb18030 => "File contains invalid GB18030",
                        })
                    }
                    Err(error) => return Err(error),
                }
            }
        };
        document.validate()?;
        let line_number_digits = self.index.initial_line_number_digits(&document)?;
        self.document_metrics.get_or_init(|| DocumentMetrics {
            document: document.clone(),
            language,
            source,
            editable,
            line_number_digits,
        });
        loop {
            let Err(error) = self.read_views(document.clone()) else {
                return Ok(());
            };
            let mailbox = self.mailbox.lock().expect("请求邮箱已损坏");
            if let Some(replacement) = &mailbox.edited_document {
                // 编辑或保存可能先于旧视口的读盘结束，新快照仍能独立处理已排队的导航。
                document = replacement.clone();
            } else {
                self.fail("读取视口", Some(path), error, mailbox);
                return Ok(());
            }
        }
    }

    fn read_views(self: &Arc<Self>, mut document: Arc<Document>) -> io::Result<()> {
        let length = document.len();
        let mut cache = PageCache::new(document.clone());
        let mut anchor = 0;
        let mut horizontal = HorizontalLayout::default();
        let mut wrapped = WrappedLayout::default();
        let mut column = 0;
        let mut pending_request: Option<Request> = None;
        let mut known_line = None;
        let mut opening_line_sample = None;
        let mut pending_line_anchor = None;
        let mut index_to_start = (matches!(&*document, Document::Source { .. })
            && self.index.scanned() < length)
            .then(|| document.clone());
        // 横向渐进测量可立即继续，依赖换行索引的请求等前缀推进后再试。
        let mut retry_after = None;
        loop {
            let mut mailbox = self.mailbox.lock().expect("请求邮箱已损坏");
            let (next, waiting, scanned) = loop {
                if mailbox.stop {
                    return Ok(());
                }
                let scanned = self.index.scanned();
                let retry_ready = pending_request.is_some()
                    && retry_after.is_none_or(|previous| scanned > previous || scanned == length);
                if mailbox.request.is_some() || retry_ready {
                    break (mailbox.request.take(), pending_request.take(), scanned);
                }
                if pending_line_anchor.is_some_and(|anchor| scanned >= anchor) {
                    break (None, None, scanned);
                }
                mailbox.wake_at_byte = match (pending_request.as_ref(), pending_line_anchor) {
                    (Some(_), _) => Some(retry_after.unwrap_or(scanned).saturating_add(1)),
                    (None, anchor) => anchor,
                };
                mailbox = self.changed.wait(mailbox).expect("请求邮箱已损坏");
                mailbox.wake_at_byte = None;
            };
            let replacement = mailbox.edited_document.take();
            drop(mailbox);
            let waiting = if let Some(replacement) = replacement {
                document = replacement;
                cache = PageCache::new(document.clone());
                horizontal = HorizontalLayout::default();
                wrapped = WrappedLayout::default();
                anchor = 0;
                known_line = None;
                opening_line_sample = None;
                pending_line_anchor = None;
                retry_after = None;
                index_to_start = None;
                None
            } else {
                waiting
            };

            // 等待行号的过程中，尺寸变化保留跳转目标，新的用户导航可以取消等待。
            let request = match (next, waiting) {
                (Some(mut next), Some(pending)) => {
                    next.merge_waiting(pending);
                    Some(next)
                }
                (next, pending) => next.or(pending),
            };
            if let Some(mut request) = request {
                // 大幅滚动按屏内行数预算分批，新导航可在两批之间取代旧目标。
                let total_delta = request.row_delta;
                if request.word_wrap {
                    let batch = crate::viewport::visible_row_count(usize::MAX) as i32;
                    request.row_delta = total_delta.clamp(-batch, batch);
                }
                // 输入越界是可恢复错误，源文件或 I/O 错误则使整份快照失效。
                let build = (|| -> io::Result<Option<View>> {
                    let Some(mut view) =
                        self.build_view(&document, &mut cache, &mut wrapped, anchor, &request)?
                    else {
                        return Ok(None);
                    };
                    let anchor = view.anchor;
                    view.first_line_number = match request.target {
                        Some(Navigation::Line(line) | Navigation::ScrollToLine(line))
                            if request.row_delta == 0 =>
                        {
                            Some(line)
                        }
                        _ => self.index.line_number_at(&document, anchor, known_line)?,
                    };
                    pending_line_anchor = match view.first_line_number {
                        Some(number) => {
                            known_line = Some((anchor, number));
                            None
                        }
                        None => Some(anchor),
                    };
                    // 长行的下一行可能超出局部探测范围。已知位置直接补屏，
                    // 前缀尚未扫到时先交付可读部分，继续对同一视口渐进补齐。
                    if !request.word_wrap
                        && self.fill_indexed_rows(&document, &mut cache, &mut view, &request)?
                    {
                        retry_after = Some(scanned);
                        pending_request = Some(Request::new(
                            request.serial,
                            request.rows,
                            request.columns,
                            false,
                        ));
                    }
                    if anchor == 0 {
                        // 首屏通常比文件末尾的残余几行更有代表性，复用它无需额外读盘。
                        opening_line_sample = view.line_sample().or(opening_line_sample);
                    } else if view.first_line_number.is_none() {
                        view.estimated_first_line_number = self.index.estimate_line_number(
                            anchor,
                            opening_line_sample.or_else(|| view.line_sample()),
                        )?;
                    }
                    if !request.word_wrap {
                        view.sampled_row_count = crate::VisualRowCount::from_line_sample(
                            document.len(),
                            opening_line_sample,
                        );
                    }
                    if !request.word_wrap
                        && let Some(retry) = project_columns(
                            &mut horizontal,
                            &mut cache,
                            &mut view,
                            &request,
                            column,
                        )?
                    {
                        pending_request = Some(retry);
                        retry_after = None;
                    }
                    column = view.horizontal_offset;
                    Ok(Some(view))
                })();
                let mut remaining_scroll = None;
                let reply = match build {
                    Ok(Some(view))
                        if total_delta != request.row_delta
                            && (view.anchor != anchor || request.target.is_some()) =>
                    {
                        anchor = view.anchor;
                        let mut rest =
                            Request::new(request.serial, request.rows, request.columns, true);
                        rest.row_delta = total_delta - request.row_delta;
                        remaining_scroll = Some(rest);
                        retry_after = None;
                        None
                    }
                    Ok(Some(view)) => {
                        anchor = view.anchor;
                        Some(Ok(view))
                    }
                    Ok(None) => {
                        retry_after = Some(scanned);
                        None
                    }
                    Err(error) => match recover_navigation(error, scanned)? {
                        // 检查点随本次错误交付，新导航可取代等待中的请求。
                        NavigationIssue::PendingGbBoundary(checkpoint) => {
                            retry_after = Some(checkpoint - 1);
                            None
                        }
                        issue @ (NavigationIssue::InvalidByte(_)
                        | NavigationIssue::InvalidLine(_)) => Some(Err(issue.into())),
                    },
                };
                if let Some(reply) = reply {
                    self.viewport_reads
                        .store(cache.bytes_read(), Ordering::Relaxed);
                    self.mailbox.lock().expect("结果邮箱已损坏").reply =
                        Some((request.serial, reply));
                    (self.notify)();
                } else {
                    request.row_delta = total_delta;
                    pending_request = remaining_scroll.or(Some(request));
                }
            }
            if let Some(snapshot) = index_to_start.take() {
                self.start_index(snapshot)?;
            }
            if let Some(anchor) = pending_line_anchor
                && self.index.scanned() >= anchor
            {
                document.validate()?;
                if let Some(number) = self.index.line_number_at(&document, anchor, known_line)? {
                    known_line = Some((anchor, number));
                    self.mailbox.lock().expect("结果邮箱已损坏").resolved_line = known_line;
                    pending_line_anchor = None;
                    (self.notify)();
                }
            }
        }
    }

    /// 扩展视口到指定行数。返回 true 表示仍有行需要等待稀疏索引。
    fn fill_indexed_rows(
        &self,
        document: &Document,
        cache: &mut PageCache,
        view: &mut View,
        request: &Request,
    ) -> io::Result<bool> {
        let rows = crate::viewport::visible_row_count(request.rows);
        while view.rows.len() < rows {
            let Some(last) = view.rows.last().filter(|row| row.continues_right) else {
                break;
            };
            if self.navigation_waiting() {
                break;
            }
            let Some(next) = self.index.move_lines(document, last.start, 1)? else {
                return Ok(true);
            };
            if next <= last.start {
                break;
            }
            let remaining = rows - view.rows.len();
            let extra = load_exact_view(cache, next, remaining, request.columns)?;
            view.rows.extend(extra.rows);
        }
        Ok(false)
    }

    fn build_view(
        &self,
        document: &Document,
        cache: &mut PageCache,
        wrapped: &mut WrappedLayout,
        current: u64,
        request: &Request,
    ) -> io::Result<Option<View>> {
        let mut anchor = match request.target {
            Some(
                Navigation::Line(line)
                | Navigation::ScrollToLine(line)
                | Navigation::CenterLine(line),
            ) => match self.index.locate(document, line)? {
                Some(offset) => offset,
                None => return Ok(None),
            },
            Some(
                Navigation::Byte(offset)
                | Navigation::ScrollToByte(offset)
                | Navigation::CenterByte(offset),
            ) if offset > document.len() => {
                return Err(NavigationIssue::InvalidByte(offset).into());
            }
            Some(Navigation::Byte(offset) | Navigation::CenterByte(offset)) => offset,
            Some(Navigation::ScrollToByte(offset)) if request.word_wrap => offset,
            Some(Navigation::ScrollToByte(offset)) => {
                crate::viewport::scroll_anchor(cache, offset)?
            }
            _ => current,
        };
        document.validate()?;
        let centered = matches!(
            request.target,
            Some(Navigation::CenterByte(_) | Navigation::CenterLine(_))
        );
        if request.word_wrap {
            return wrapped
                .load(
                    cache,
                    anchor,
                    request.row_delta,
                    request.rows,
                    request.columns,
                    centered,
                )
                .map(Some);
        }
        if centered {
            let target = crate::viewport::aligned(cache, anchor)?;
            let above = crate::viewport::rows_above_target(cache, target, request.rows)?;
            anchor = if above == 0 {
                crate::viewport::scroll_anchor(cache, target)?
            } else {
                let (nearby, needs_index) = move_rows(cache, target, -above)?;
                if needs_index {
                    // 大文件未索引到目标时，也立即呈现已找到的上文和目标字节。
                    self.index
                        .move_lines(document, target, -above)?
                        .unwrap_or(nearby)
                } else {
                    nearby
                }
            };
        }
        if matches!(request.target, Some(Navigation::Byte(_))) {
            let initial = load_view(cache, anchor, request.rows, request.columns)?;
            if request.row_delta == 0 {
                return Ok(Some(initial));
            }
            anchor = initial.anchor;
        }
        if request.row_delta != 0 {
            let (nearby, needs_index) = move_rows(cache, anchor, request.row_delta)?;
            anchor = if needs_index {
                match self.index.move_lines(document, anchor, request.row_delta)? {
                    // 最后一行中的水平片段向下滚动时应停在原处，不能倒退到行首。
                    Some(offset) if request.row_delta > 0 && offset <= anchor => anchor,
                    Some(offset) => offset,
                    None => return Ok(None),
                }
            } else {
                nearby
            };
        }
        load_exact_view(cache, anchor, request.rows, request.columns).map(Some)
    }

    fn navigation_waiting(&self) -> bool {
        let mailbox = self.mailbox.lock().expect("请求邮箱已损坏");
        mailbox.stop || mailbox.request.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn wait_for_scroll(session: &mut Session) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while session.is_loading() || !session.progress().complete {
            session.poll();
            assert!(Instant::now() < deadline, "等待滚动视口超时");
            thread::park_timeout(Duration::from_millis(2));
        }
    }

    #[test]
    fn navigation_never_retries_or_recovers_io_errors_with_the_same_kind_and_message() {
        for issue in [
            NavigationIssue::PendingGbBoundary(4096),
            NavigationIssue::InvalidLine(7),
            NavigationIssue::InvalidByte(99),
        ] {
            let navigation_error: io::Error = issue.into();
            let kind = navigation_error.kind();
            let storage_error = io::Error::new(kind, navigation_error.to_string());
            let propagated = recover_navigation(storage_error, 0).unwrap_err();
            assert_eq!(propagated.kind(), kind);
            assert_eq!(NavigationIssue::cause(&propagated), None);
            assert_eq!(recover_navigation(navigation_error, 0).unwrap(), issue);
        }
        let covered = NavigationIssue::PendingGbBoundary(4096);
        assert!(recover_navigation(covered.into(), 4096).is_err());
    }

    #[test]
    fn invalid_line_and_byte_targets_preserve_the_disk_or_edited_view_for_the_next_jump() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), "一\n二").unwrap();
        let mut session = Session::open(file.path().to_owned(), || {}).unwrap();
        wait_for_scroll(&mut session);
        for edited in [false, true] {
            if edited {
                session.replace(0..0, "首").unwrap();
                wait_for_scroll(&mut session);
            }
            for invalid in [
                Navigation::Line(0),
                Navigation::CenterLine(8),
                Navigation::Byte(99),
            ] {
                session.navigate(invalid, 2, 8);
                wait_for_scroll(&mut session);
                assert!(session.error().is_some());
                assert!(session.view().is_some());
                session.navigate(Navigation::Line(2), 2, 8);
                wait_for_scroll(&mut session);
                assert_eq!(session.error(), None);
                assert_eq!(session.view().unwrap().rows[0].text, "二");
            }
        }
    }

    #[test]
    fn released_scroll_target_survives_index_completion_and_horizontal_navigation() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), "a\nb\n01234567890123456789").unwrap();
        let mut session = Session::open(file.path().to_owned(), || {}).unwrap();
        assert_eq!(session.vertical_scroll_target(), None);
        let target = Navigation::ScrollToByte(20);
        session.navigate(target, 2, 4);
        session.poll_drag_preview();
        session.poll();
        assert_eq!(session.vertical_scroll_target(), Some(target));
        wait_for_scroll(&mut session);
        assert_eq!(session.view().unwrap().anchor, 4);
        assert_eq!(session.vertical_scroll_target(), Some(target));
        for action in [
            Navigation::HorizontalTo(3),
            Navigation::Horizontal(1),
            Navigation::Refresh,
        ] {
            session.navigate(action, 2, 4);
            wait_for_scroll(&mut session);
            assert_eq!(session.vertical_scroll_target(), Some(target));
        }
        let line = Navigation::ScrollToLine(2);
        session.navigate(line, 2, 4);
        wait_for_scroll(&mut session);
        assert_eq!(session.vertical_scroll_target(), Some(line));
        session.navigate(Navigation::Rows(-1), 2, 4);
        assert_eq!(session.vertical_scroll_target(), None);
    }

    #[test]
    fn reflow_edit_and_rejected_scroll_clear_the_previous_target() {
        let mut session = Session::untitled(|| {}).unwrap();
        session.replace(0..0, "first\nsecond").unwrap();
        let target = Navigation::ScrollToByte(7);
        session.navigate(target, 2, 4);
        session.set_word_wrap(true);
        assert_eq!(session.vertical_scroll_target(), None);
        session.navigate(target, 2, 4);
        session.replace(0..1, "B").unwrap();
        assert_eq!(session.vertical_scroll_target(), None);
        session.navigate(Navigation::ScrollToByte(1000), 2, 4);
        wait_for_scroll(&mut session);
        assert!(session.error().is_some());
        assert_eq!(session.vertical_scroll_target(), None);
    }

    #[test]
    fn horizontal_request_keeps_an_outstanding_vertical_scroll_until_it_can_be_read() {
        let mut pending = Request::new(1, 12, 60, false);
        let target = Navigation::ScrollToByte(900);
        pending.push(target);
        let mut horizontal = Request::new(2, 12, 60, false);
        horizontal.push(Navigation::HorizontalTo(20));
        horizontal.merge_waiting(pending);
        assert_eq!(horizontal.target, Some(target));
        assert!(horizontal.column_origin == ColumnOrigin::Column(20));
    }

    #[test]
    fn relative_scroll_keeps_unfinished_steps_and_an_absolute_jump_supersedes_them() {
        let mut first = Request::new(1, 12, 60, false);
        first.push(Navigation::Rows(1));
        let mut next = Request::new(2, 12, 60, false);
        next.push(Navigation::Rows(3));
        next.merge_waiting(first);
        assert_eq!(next.row_delta, 4);
        let mut jump = Request::new(3, 12, 60, false);
        jump.push(Navigation::Byte(400));
        jump.merge_waiting(next);
        assert_eq!(jump.target, Some(Navigation::Byte(400)));
        assert_eq!(jump.row_delta, 0);
    }

    #[test]
    fn switching_wrap_keeps_pending_line_targets_and_discards_old_scroll_units() {
        let mut pending = Request::new(1, 12, 60, false);
        pending.push(Navigation::CenterLine(900));
        pending.push(Navigation::Rows(5));
        let mut reflow = Request::new(2, 12, 60, true);
        reflow.merge_waiting(pending);
        assert_eq!(reflow.target, Some(Navigation::CenterLine(900)));
        assert_eq!(reflow.row_delta, 0);
        assert!(reflow.word_wrap);
    }
}
