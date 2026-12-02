mod matcher;

use std::{
    cell::RefCell,
    io,
    ops::Range,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use crate::{document::Document, position::DocumentOffset};
use matcher::{BLOCK_BYTES, MatchProgram};

const RESTART_CONTEXT: u64 = 64 * 1024;
/// 单次查询允许的 UTF-8 字节数，输入框和后台匹配器共用此上限。
pub const MAX_QUERY_BYTES: usize = BLOCK_BYTES;
const UPDATE_INTERVAL: Duration = Duration::from_millis(100);
const MAX_CHECKPOINTS: u64 = 8192;

/// 提交查询和编译匹配器都按 UTF-8 字节计量，避免多字节查询在两个入口得到不同结果。
fn validate_query(text: &str) -> io::Result<()> {
    if text.is_empty() || text.len() > MAX_QUERY_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "查找内容的 UTF-8 长度应为 1 字节至 1 MiB",
        ));
    }
    Ok(())
}

/// 查询选项。默认按区分大小写的字面量查找。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchOptions {
    pub regex: bool,
    pub case_sensitive: bool,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            regex: false,
            case_sensitive: true,
        }
    }
}

/// 当前命中在全文非重叠结果中的一基序号，以及扫描完成后的总数。未知时分别为空。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchCounts {
    pub current: Option<u64>,
    pub total: Option<u64>,
}

/// 进度为本次扫描的字节数，命中范围是相对于正文开头的左闭右开区间。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SearchStatus {
    #[default]
    Idle,
    Running {
        scanned: u64,
        total: u64,
    },
    Found(Range<u64>),
    NotFound,
    Failed(String),
}

struct Query {
    document: Arc<Document>,
    text: String,
    options: SearchOptions,
}

#[derive(Clone, Default)]
struct Target {
    start: u64,
    // 紧接已展示结果查找时，可从其末尾恢复标准非重叠迭代，包括空匹配的前进规则。
    after: Option<(Range<u64>, Option<u64>)>,
}

impl Target {
    fn accepts(&self, range: &Range<u64>) -> bool {
        range.start >= self.start
            && !(self.after.is_some() && range.is_empty() && range.start == self.start)
    }
}

#[derive(Default)]
struct State {
    query: Option<Arc<Query>>,
    target: Target,
    status: SearchStatus,
    counts: SearchCounts,
    stopping: bool,
}

struct Shared {
    state: Mutex<State>,
    revision: AtomicU64,
    ready: Condvar,
    notify: Arc<dyn Fn() + Send + Sync>,
}

/// 每个会话使用一个搜索线程；切换当前命中时复用正在生成的稀疏检查点和最终总数。
pub(crate) struct SearchWorker {
    shared: Arc<Shared>,
    started: bool,
}

impl SearchWorker {
    /// 在首次提交非空查询时创建线程，后台发布进度或结果后调用重绘通知。
    pub(crate) fn new(notify: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self {
            shared: Arc::new(Shared {
                state: Mutex::default(),
                revision: AtomicU64::new(1),
                ready: Condvar::new(),
                notify,
            }),
            started: false,
        }
    }

    /// 从指定正文偏移选择下一个全局非重叠命中。无效参数或线程创建失败同步返回错误。
    pub(crate) fn start(
        &mut self,
        document: Arc<Document>,
        text: &str,
        start: u64,
        options: SearchOptions,
    ) -> io::Result<()> {
        if let Err(error) = validate_query(text) {
            self.cancel();
            return Err(error);
        }
        if start > document.len() {
            self.cancel();
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Search start position is outside the document",
            ));
        }
        if !self.started {
            let shared = self.shared.clone();
            thread::Builder::new()
                .name("vast-search".into())
                .spawn(move || shared.run())
                .map_err(|error| {
                    io::Error::new(error.kind(), format!("Could not start the search: {error}"))
                })?;
            self.started = true;
        }
        let length = document.len();
        let mut state = self.shared.state.lock().expect("搜索状态锁已损坏");
        let same = state.query.as_ref().is_some_and(|q| {
            Arc::ptr_eq(&document, &q.document) && q.options == options && q.text == text
        }) && !matches!(state.status, SearchStatus::Failed(_));
        let after = match &state.status {
            SearchStatus::Found(range) if same && range.end == start => {
                Some((range.clone(), state.counts.current))
            }
            _ => None,
        };
        if !same {
            state.query = Some(Arc::new(Query {
                document,
                text: text.to_owned(),
                options,
            }));
            state.counts.total = None;
        }
        state.target = Target { start, after };
        state.counts.current = None;
        state.status = SearchStatus::Running {
            scanned: 0,
            total: length - start,
        };
        self.shared.wake();
        Ok(())
    }

    /// 立即撤回排队查询、结果与统计，正在读取的任务在块边界退出。
    pub(crate) fn cancel(&mut self) {
        let mut state = self.shared.state.lock().expect("搜索状态锁已损坏");
        state.query = None;
        state.counts = SearchCounts::default();
        state.status = SearchStatus::Idle;
        self.shared.wake();
    }

    /// 返回当前请求的导航状态，不触发文件读取。
    pub(crate) fn status(&self) -> SearchStatus {
        self.shared
            .state
            .lock()
            .expect("搜索状态锁已损坏")
            .status
            .clone()
    }

    /// 返回与当前请求对应的序号和全文总数，不阻塞扫描。
    pub(crate) fn counts(&self) -> SearchCounts {
        self.shared.state.lock().expect("搜索状态锁已损坏").counts
    }
}

impl Drop for SearchWorker {
    fn drop(&mut self) {
        self.shared.state.lock().expect("搜索状态锁已损坏").stopping = true;
        self.shared.wake();
    }
}

impl Shared {
    /// 在持有邮箱锁时发布变更，使扫描和等待中的线程都能观察到最新请求。
    fn wake(&self) {
        self.revision.fetch_add(1, Ordering::Release);
        self.ready.notify_one();
    }

    fn run(&self) {
        loop {
            let query = {
                let state = self.state.lock().expect("搜索状态锁已损坏");
                let state = self
                    .ready
                    .wait_while(state, |s| !s.stopping && s.query.is_none())
                    .expect("搜索状态锁已损坏");
                if state.stopping {
                    return;
                }
                state.query.clone().expect("已收到搜索请求")
            };
            let result =
                MatchProgram::compile(query.document.encoding(), &query.text, query.options)
                    .and_then(|program| Catalog::new(self, &query, &program).run());
            if let Err(error) = result {
                let mut state = self.state.lock().expect("搜索状态锁已损坏");
                if state.query.as_ref().is_some_and(|q| Arc::ptr_eq(q, &query)) {
                    state.status = SearchStatus::Failed(error.to_string());
                    state.counts = SearchCounts::default();
                    state.query = None;
                    drop(state);
                    (self.notify)();
                }
            }
        }
    }
}

/// 一份全文顺序扫描保留每个稀疏区间的首个命中及其绝对序号。内存上限与命中密度无关。
struct Catalog<'a> {
    shared: &'a Shared,
    query: &'a Arc<Query>,
    program: &'a MatchProgram,
    revision: u64,
    target: Target,
    seeking: bool,
    // 远跳先找到的命中可在全文扫描到它时补上准确序号。
    awaiting_number: Option<Range<u64>>,
    checkpoints: Vec<(Range<u64>, u64)>,
    stride: u64,
    next_checkpoint: u64,
    count: u64,
    scanned: u64,
    last: Option<Range<u64>>,
    complete: bool,
    can_seek_directly: bool,
    last_notify: Instant,
}

impl<'a> Catalog<'a> {
    fn new(shared: &'a Shared, query: &'a Arc<Query>, program: &'a MatchProgram) -> Self {
        Self {
            shared,
            query,
            program,
            revision: 0,
            target: Target::default(),
            seeking: true,
            awaiting_number: None,
            checkpoints: Vec::new(),
            stride: (query.document.len() / MAX_CHECKPOINTS + 1).max(BLOCK_BYTES as u64),
            next_checkpoint: 0,
            count: 0,
            scanned: 0,
            last: None,
            complete: false,
            can_seek_directly: !query.options.regex
                && query.options.case_sensitive
                && is_unbordered(query.text.as_bytes()),
            last_notify: Instant::now(),
        }
    }

    /// 只从零建立一次统计。导航请求插入块边界处理，之后从原扫描位置继续计数。
    fn run(mut self) -> io::Result<()> {
        if !self.synchronize()? {
            return Ok(());
        }
        let query = self.query;
        let program = self.program;
        {
            let state = RefCell::new(&mut self);
            let failure = RefCell::new(None);
            let check = |result| match result {
                Ok(keep_scanning) => keep_scanning,
                Err(error) => {
                    *failure.borrow_mut() = Some(error);
                    false
                }
            };
            program.scan(
                &query.document,
                0,
                |at| {
                    let mut catalog = state.borrow_mut();
                    check(catalog.progress(at))
                },
                |range| check(state.borrow_mut().record(range)),
            )?;
            if let Some(error) = failure.into_inner() {
                return Err(error);
            }
        }
        self.complete = true;
        loop {
            if !self.synchronize()? {
                return Ok(());
            }
            if self.seeking {
                self.publish(SearchStatus::NotFound, None)?;
            }
            self.update(|state| state.counts.total = Some(self.count), true);
            let state = self.shared.state.lock().expect("搜索状态锁已损坏");
            drop(
                self.shared
                    .ready
                    .wait_while(state, |s| {
                        !s.stopping && self.shared.revision.load(Ordering::Acquire) == self.revision
                    })
                    .expect("搜索状态锁已损坏"),
            );
        }
    }

    /// 只在监听的导航序号仍有效时发布，回调在锁外执行。
    fn update(&self, change: impl FnOnce(&mut State), notify: bool) {
        let mut state = self.shared.state.lock().expect("搜索状态锁已损坏");
        if self.shared.revision.load(Ordering::Acquire) == self.revision && !state.stopping {
            change(&mut state);
            drop(state);
            if notify {
                (self.shared.notify)();
            }
        }
    }

    fn publish(&mut self, status: SearchStatus, ordinal: Option<u64>) -> io::Result<()> {
        self.query.document.validate()?;
        self.awaiting_number = match &status {
            SearchStatus::Found(range) if ordinal.is_none() => Some(range.clone()),
            _ => None,
        };
        self.seeking = false;
        self.update(
            |state| {
                state.status = status;
                state.counts.current = ordinal;
            },
            true,
        );
        Ok(())
    }

    fn progress(&mut self, at: u64) -> io::Result<bool> {
        self.scanned = self.scanned.max(at);
        if !self.synchronize()? {
            return Ok(false);
        }
        if self.seeking {
            self.report_progress(at, 0);
        }
        Ok(true)
    }

    fn report_progress(&mut self, at: u64, origin: u64) {
        let notify = self.last_notify.elapsed() >= UPDATE_INTERVAL;
        self.update(
            |state| {
                state.status = SearchStatus::Running {
                    scanned: at.saturating_sub(origin),
                    total: self.query.document.len() - origin,
                }
            },
            notify,
        );
        if notify {
            self.last_notify = Instant::now();
        }
    }

    /// 高频匹配只更新本地计数，检查点与当前命中都只在需要时发布。
    fn record(&mut self, range: Range<u64>) -> io::Result<bool> {
        self.count += 1;
        if range.start >= self.next_checkpoint {
            self.checkpoints.push((range.clone(), self.count));
            self.next_checkpoint = (range.start / self.stride + 1).saturating_mul(self.stride);
        }
        if (self.seeking && self.target.accepts(&range))
            || self.awaiting_number.as_ref() == Some(&range)
        {
            self.publish(SearchStatus::Found(range.clone()), Some(self.count))?;
        }
        self.last = Some(range);
        Ok(true)
    }

    /// 换查询立即放弃旧统计。同一查询的新起点复用已扫描前缀，未到达的通用正则位置交给顺序扫描。
    fn synchronize(&mut self) -> io::Result<bool> {
        let shared = self.shared;
        if shared.revision.load(Ordering::Acquire) == self.revision {
            return Ok(true);
        }
        {
            let state = shared.state.lock().expect("搜索状态锁已损坏");
            if state.stopping
                || !state
                    .query
                    .as_ref()
                    .is_some_and(|q| Arc::ptr_eq(q, self.query))
            {
                return Ok(false);
            }
            self.revision = shared.revision.load(Ordering::Acquire);
            self.target = state.target.clone();
        }
        self.seeking = true;
        self.awaiting_number = None;
        let target = &self.target;
        let no_candidate_yet = self.last.as_ref().is_none_or(|last| !target.accepts(last));
        // 已扫匹配均在目标之前，且只相差一个读块时让全文扫描顺带定位。
        // 从第二行查找不存在的词、或等待紧邻的下一处，都只扫描一次文件。
        if !self.complete
            && no_candidate_yet
            && target.start <= self.scanned.saturating_add(BLOCK_BYTES as u64)
        {
            return Ok(true);
        }
        if self.complete && no_candidate_yet {
            self.publish(SearchStatus::NotFound, None)?;
        } else if let Some((after, Some(ordinal))) = &target.after {
            self.seek(after.end, Some(*ordinal), true)?;
        } else if let Some((first, ordinal)) = self.checkpoints.first()
            && target.accepts(first)
        {
            self.publish(SearchStatus::Found(first.clone()), Some(*ordinal))?;
        } else if self.complete
            || self
                .last
                .as_ref()
                .is_some_and(|last| last.start >= target.start)
        {
            let index = self
                .checkpoints
                .partition_point(|(range, _)| range.start <= target.start);
            let (from, ordinal) = self
                .checkpoints
                .get(index.saturating_sub(1))
                .map_or((0, 0), |(range, ordinal)| (range.start, ordinal - 1));
            self.seek(from, Some(ordinal), false)?;
        } else if let Some((after, _)) = &target.after {
            self.seek(after.end, None, true)?;
        } else if target.start > 0 {
            if self.can_seek_directly {
                self.seek(target.start, None, false)?;
            } else if self.program.stays_within_line() {
                // 不能消耗换行的模式不受上一行最后一个匹配影响；附近有行首即可先行定位。
                let encoding = self.query.document.encoding();
                let width = encoding.unit_bytes() as u64;
                let stop = target.start / width * width;
                let base = stop.saturating_sub(RESTART_CONTEXT);
                let context = self
                    .query
                    .document
                    .read(DocumentOffset(base), (stop - base) as usize)?;
                if let Some(at) = encoding
                    .breaks(&context)
                    .rfind(|&at| encoding.ascii(&context, at) == Some(b'\n'))
                {
                    self.seek(base + at as u64 + width, None, false)?;
                }
            }
        }
        Ok(true)
    }

    /// 从已确认的全局边界定位，或对绝不会自重叠的字面量先从视口定位。读取期间可取消。
    fn seek(&mut self, from: u64, before: Option<u64>, skip_leading_empty: bool) -> io::Result<()> {
        let target = self.target.clone();
        let revision = self.revision;
        let shared = self.shared;
        let mut ordinal = before;
        let mut found = None;
        self.program.scan(
            &self.query.document,
            from,
            |at| {
                if shared.revision.load(Ordering::Acquire) != revision {
                    return false;
                }
                self.report_progress(at, from);
                true
            },
            |range| {
                // 非空匹配末尾或上一个空匹配所在处的空结果不属于后继迭代。
                if skip_leading_empty && range.is_empty() && range.start == from {
                    return true;
                }
                if let Some(count) = &mut ordinal {
                    *count += 1;
                }
                if target.accepts(&range) {
                    found = Some(range);
                    return false;
                }
                true
            },
        )?;
        if shared.revision.load(Ordering::Acquire) == revision {
            match found {
                Some(range) => self.publish(SearchStatus::Found(range), ordinal)?,
                None => self.publish(SearchStatus::NotFound, None)?,
            }
        }
        Ok(())
    }
}

/// 没有相同非空真前后缀的字面量不会与自身重叠，任意起点的第一个命中都属于全文集合。
fn is_unbordered(pattern: &[u8]) -> bool {
    if !pattern[1..].contains(&pattern[0]) {
        return true;
    }
    prefix_lengths(pattern).last() == Some(&0)
}

/// KMP 失配时可继续使用的最长前缀，分别服务于非重叠检测和仅允许对齐码元的查找。
fn prefix_lengths<T: Eq>(pattern: &[T]) -> Vec<u32> {
    let mut prefixes = vec![0u32; pattern.len()];
    let mut k = 0;
    for i in 1..pattern.len() {
        while k > 0 && pattern[k] != pattern[i] {
            k = prefixes[k - 1] as usize;
        }
        if pattern[k] == pattern[i] {
            k += 1;
        }
        prefixes[i] = k as u32;
    }
    prefixes
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs::OpenOptions, io::Write, sync::mpsc};
    use tempfile::NamedTempFile;

    fn snapshot(bytes: &[u8]) -> (NamedTempFile, Arc<Document>) {
        let mut file = NamedTempFile::new().unwrap();
        file.write_all(bytes).unwrap();
        let document = Arc::new(Document::open(file.path()).unwrap());
        (file, document)
    }

    struct Probe<'a> {
        document: &'a Document,
        query: &'a str,
        start: u64,
    }

    fn request<'a>(document: &'a Arc<Document>, query: &'a str, start: u64) -> Probe<'a> {
        Probe {
            document,
            query,
            start,
        }
    }

    /// 用与后台统计相同的匹配器检验单次查找、取消边界和快照错误。
    fn scan(probe: &Probe<'_>, mut progress: impl FnMut(u64) -> bool) -> io::Result<SearchStatus> {
        let program = MatchProgram::compile(
            probe.document.encoding(),
            probe.query,
            SearchOptions::default(),
        )?;
        let mut result = SearchStatus::NotFound;
        let mut cancelled = false;
        program.scan(
            probe.document,
            probe.start,
            |at| {
                cancelled = !progress(at - probe.start);
                !cancelled
            },
            |range| {
                result = SearchStatus::Found(range);
                false
            },
        )?;
        Ok(if cancelled {
            SearchStatus::Idle
        } else {
            result
        })
    }

    #[test]
    fn matches_split_utf8_at_logical_offsets_without_overlaps() {
        let mut bytes = vec![0xef, 0xbb, 0xbf];
        bytes.resize(bytes.len() + BLOCK_BYTES - 1, b'x');
        bytes.extend_from_slice("海海海".as_bytes());
        let (_file, document) = snapshot(&bytes);
        let search = |query, start| scan(&request(&document, query, start), |_| true).unwrap();
        let first = (BLOCK_BYTES - 1) as u64;
        assert_eq!(search("海海", 0), SearchStatus::Found(first..first + 6));
        assert_eq!(search("海海", first + 6), SearchStatus::NotFound);
        assert_eq!(
            search("海", first + 1),
            SearchStatus::Found(first + 3..first + 6)
        );
        assert_eq!(search("\u{feff}", 0), SearchStatus::NotFound);
    }

    #[test]
    fn preserves_literal_case_and_distinguishes_an_encoded_replacement_character() {
        let (_file, document) = snapshot(b"ab\xffCd.A\xef\xbf\xbd\r\n");
        let search = |query| scan(&request(&document, query, 0), |_| true).unwrap();
        assert_eq!(search("abCd"), SearchStatus::NotFound);
        assert_eq!(search("cd"), SearchStatus::NotFound);
        assert_eq!(search(".A"), SearchStatus::Found(5..7));
        assert_eq!(search("�\r\n"), SearchStatus::Found(7..12));
    }

    #[test]
    fn reads_forward_from_large_offsets_and_reports_exact_match_at_eof() {
        use std::io::{Seek, SeekFrom};

        let mut file = NamedTempFile::new().unwrap();
        crate::test_support::mark_sparse(file.as_file());
        let first = 100 * 1024u64.pow(3);
        file.seek(SeekFrom::Start(first)).unwrap();
        file.write_all("海".as_bytes()).unwrap();
        let document = Arc::new(Document::open(file.path()).unwrap());
        let status = scan(&request(&document, "海", first - 1), |scanned| {
            assert_eq!(scanned, 0);
            true
        })
        .unwrap();
        assert_eq!(status, SearchStatus::Found(first..first + 3));
        assert_eq!(
            scan(&request(&document, "海", document.len()), |_| true).unwrap(),
            SearchStatus::NotFound
        );
    }

    #[test]
    fn accepts_maximum_query_across_a_block_boundary() {
        for query in [
            "q".repeat(MAX_QUERY_BYTES),
            "🌊".repeat(MAX_QUERY_BYTES / "🌊".len()),
        ] {
            assert_eq!(query.len(), MAX_QUERY_BYTES);
            let mut bytes = vec![b'x'; BLOCK_BYTES - 1];
            bytes.extend_from_slice(query.as_bytes());
            let (_file, document) = snapshot(&bytes);
            let start = (BLOCK_BYTES - 1) as u64;
            assert_eq!(
                scan(&request(&document, &query, 0), |_| true).unwrap(),
                SearchStatus::Found(start..start + MAX_QUERY_BYTES as u64)
            );
        }
    }

    #[test]
    fn cancellation_is_observed_at_the_next_block_boundary() {
        let (_file, document) = snapshot(&vec![b'x'; 2 * BLOCK_BYTES]);
        let mut progress = Vec::new();
        let result = scan(&request(&document, "!", 0), |scanned| {
            progress.push(scanned);
            scanned == 0
        })
        .unwrap();
        assert_eq!(progress, [0, BLOCK_BYTES as u64]);
        assert_eq!(result, SearchStatus::Idle);
    }

    #[test]
    fn rejects_snapshot_changed_between_blocks_even_when_the_next_block_matches() {
        let mut bytes = vec![b'x'; BLOCK_BYTES];
        bytes.push(b'!');
        let (file, document) = snapshot(&bytes);
        let result = scan(&request(&document, "!", 0), |scanned| {
            if scanned > 0 {
                OpenOptions::new()
                    .append(true)
                    .open(file.path())
                    .unwrap()
                    .write_all(b"?")
                    .unwrap();
            }
            true
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn rejects_invalid_requests_before_starting_a_worker() {
        let (_file, document) = snapshot(b"");
        let mut worker = SearchWorker::new(Arc::new(|| {}));
        let oversized = "a".repeat(MAX_QUERY_BYTES + 1);
        for (query, start) in [("", 0), ("x", 1), (oversized.as_str(), 0)] {
            let error = worker
                .start(
                    Arc::clone(&document),
                    query,
                    start,
                    SearchOptions::default(),
                )
                .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            assert_eq!(worker.status(), SearchStatus::Idle);
        }
        assert!(!worker.started);
        assert_eq!(
            scan(&request(&document, "x", 0), |_| true).unwrap(),
            SearchStatus::NotFound
        );
    }

    #[test]
    fn worker_replaces_queued_queries_and_propagates_snapshot_failure() {
        let (file, document) = snapshot(b"one two three");
        let (updated, updates) = mpsc::channel();
        let (resume, pause) = mpsc::channel();
        let first_notification = Mutex::new(Some(pause));
        let timeout = Duration::from_secs(5);
        let mut worker = SearchWorker::new(Arc::new(move || {
            if updated.send(()).is_err() {
                return;
            }
            if let Some(pause) = first_notification.lock().unwrap().take() {
                pause.recv_timeout(timeout).unwrap();
            }
        }));
        worker
            .start(Arc::clone(&document), "one", 0, SearchOptions::default())
            .unwrap();
        updates.recv_timeout(timeout).unwrap();
        worker
            .start(Arc::clone(&document), "two", 0, SearchOptions::default())
            .unwrap();
        worker.cancel();
        assert_eq!(worker.status(), SearchStatus::Idle);
        worker
            .start(Arc::clone(&document), "two", 0, SearchOptions::default())
            .unwrap();
        worker
            .start(Arc::clone(&document), "three", 0, SearchOptions::default())
            .unwrap();
        resume.send(()).unwrap();

        let wait = |worker: &SearchWorker| {
            let deadline = Instant::now() + timeout;
            while matches!(worker.status(), SearchStatus::Running { .. }) {
                updates
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .unwrap();
            }
            worker.status()
        };
        assert_eq!(wait(&worker), SearchStatus::Found(8..13));
        file.as_file().set_len(0).unwrap();
        worker
            .start(document, "three", 0, SearchOptions::default())
            .unwrap();
        assert!(matches!(wait(&worker), SearchStatus::Failed(_)));
    }

    #[test]
    fn navigating_before_the_global_scan_reuses_the_result_and_later_fills_its_rank() {
        let mut body = "首个 AA\n".as_bytes().to_vec();
        body.resize(BLOCK_BYTES * 3, b'x');
        body.extend_from_slice(b"\nAA11 AA22");
        let start = (BLOCK_BYTES * 3 + 1) as u64;
        let (_file, document) = snapshot(&body);
        let (notified, notifications) = mpsc::channel();
        let (resume, paused) = mpsc::channel();
        let first = Mutex::new(Some(paused));
        let timeout = Duration::from_secs(5);
        let mut worker = SearchWorker::new(Arc::new(move || {
            if notified.send(()).is_err() {
                return;
            }
            if let Some(paused) = first.lock().unwrap().take() {
                paused.recv_timeout(timeout).unwrap();
            }
        }));
        let options = SearchOptions {
            regex: true,
            case_sensitive: false,
        };
        worker
            .start(document.clone(), "Aa", start, options)
            .unwrap();
        notifications.recv_timeout(timeout).unwrap();
        assert_eq!(worker.status(), SearchStatus::Found(start..start + 2));
        assert_eq!(worker.counts(), SearchCounts::default());
        worker.start(document, "Aa", start + 2, options).unwrap();
        resume.send(()).unwrap();
        let deadline = Instant::now() + timeout;
        while worker.counts().total.is_none() {
            notifications
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap();
        }
        assert_eq!(worker.status(), SearchStatus::Found(start + 5..start + 7));
        assert_eq!(
            worker.counts(),
            SearchCounts {
                current: Some(3),
                total: Some(3)
            }
        );
    }

    #[test]
    fn arbitrary_byte_restarts_are_used_only_for_literals_without_overlapping_borders() {
        for query in ["aa", "aba", "ababa", "人人", "abca"] {
            assert!(!is_unbordered(query.as_bytes()), "{query}");
        }
        for query in ["A", "error", "区段 25599  区内记录 8192", "abac"] {
            assert!(is_unbordered(query.as_bytes()), "{query}");
        }
    }

    #[test]
    fn a_nearby_nonzero_start_gets_its_rank_from_the_same_forward_scan() {
        let (_file, document) = snapshot(b"x\nitem first\nitem second");
        let (notified, notifications) = mpsc::channel();
        let (resume, paused) = mpsc::channel();
        let first = Mutex::new(Some(paused));
        let timeout = Duration::from_secs(5);
        let mut worker = SearchWorker::new(Arc::new(move || {
            if notified.send(()).is_err() {
                return;
            }
            if let Some(receiver) = first.lock().unwrap().take() {
                receiver.recv_timeout(timeout).unwrap();
            }
        }));
        worker
            .start(document, "item", 3, SearchOptions::default())
            .unwrap();
        notifications.recv_timeout(timeout).unwrap();
        assert_eq!(worker.status(), SearchStatus::Found(13..17));
        // 单独从第 3 字节快查只能先交付未知序号，全文单次扫描则在首个通知中已有绝对序号。
        assert_eq!(worker.counts().current, Some(2));
        resume.send(()).unwrap();
    }
}
