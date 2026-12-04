//! 语法高亮独立于视口读取。冷跳转在后台从当前语言的词法检查点续扫，界面只读取已就绪的颜色。

mod c_family;
mod css;
mod detect;
mod ecmascript;
mod go;
mod java;
mod json;
mod lexical;
mod log;
mod markdown;
mod markup;
mod properties;
mod python;
mod rust;
mod shell;
mod sql;
mod thread_dump;
mod toml;
mod word;

use c_family::CFamilyLexer;
use css::CssLexer;
use ecmascript::EcmaLexer;
use go::GoLexer;
use java::JavaLexer;
use json::JsonLexer;
use markdown::MarkdownLexer;
use markup::MarkupLexer;
use properties::PropertiesLexer;
use python::PythonLexer;
use rust::RustLexer;
use shell::ShellLexer;
use sql::SqlLexer;
use std::{
    collections::{BTreeMap, VecDeque},
    io,
    ops::Range,
    path::Path,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use crate::{document::Document, encoding::TextEncoding, position::DocumentOffset};
use thread_dump::ThreadDumpLexer;
use toml::TomlLexer;

/// 与主题无关的词法类别，颜色由桌面端决定。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyntaxKind {
    Keyword,
    Function,
    Type,
    Property,
    String,
    Number,
    Comment,
    Literal,
}

/// 扫描从 start 开始的行注释片段，返回本块消费的字节数。换行留给各语言处理。
fn scan_line_comment(
    bytes: &[u8],
    start: u64,
    emit: &mut impl FnMut(Range<u64>, SyntaxKind),
) -> usize {
    let len = memchr::memchr2(b'\r', b'\n', bytes).unwrap_or(bytes.len());
    if len > 0 {
        emit(start..start + len as u64, SyntaxKind::Comment);
    }
    len
}

/// 手动选择只覆盖当前文档的着色，保留自动识别结果以便随时恢复。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LanguageMode {
    #[default]
    Auto,
    PlainText,
    Manual(SyntaxLanguage),
}

/// 编辑器支持的词法规则，源码与排版预览共用。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyntaxLanguage {
    C,
    CHeader,
    Cpp,
    Css,
    Go,
    Html,
    Java,
    JavaScript,
    Json,
    Jsonc,
    Log,
    Markdown,
    ObjectiveC,
    Properties,
    Python,
    Rust,
    Shell,
    Sql,
    ThreadDump,
    Toml,
    Tsx,
    TypeScript,
    Xml,
}

impl SyntaxLanguage {
    const EXTENSIONS: &[(SyntaxLanguage, &[&str])] = &[
        (SyntaxLanguage::C, &["c"]),
        (SyntaxLanguage::CHeader, &["h"]),
        (SyntaxLanguage::Cpp, &["cpp"]),
        (SyntaxLanguage::Css, &["css"]),
        (SyntaxLanguage::Go, &["go"]),
        (SyntaxLanguage::Html, &["html"]),
        (SyntaxLanguage::Java, &["java"]),
        (SyntaxLanguage::JavaScript, &["js"]),
        (
            SyntaxLanguage::Json,
            &["json", "jsonl", "ndjson", "geojson", "ipynb"],
        ),
        (SyntaxLanguage::Jsonc, &["jsonc"]),
        (SyntaxLanguage::Log, &["log"]),
        (SyntaxLanguage::Markdown, &["md"]),
        (SyntaxLanguage::ObjectiveC, &["m"]),
        (SyntaxLanguage::Properties, &["properties"]),
        (SyntaxLanguage::Python, &["py", "pyi", "pyw"]),
        (SyntaxLanguage::Rust, &["rs"]),
        (SyntaxLanguage::Shell, &["sh"]),
        (SyntaxLanguage::Sql, &["sql"]),
        (
            SyntaxLanguage::ThreadDump,
            &["jstack", "tdump", "threaddump"],
        ),
        (SyntaxLanguage::Toml, &["toml"]),
        (SyntaxLanguage::Tsx, &["tsx"]),
        (SyntaxLanguage::TypeScript, &["ts"]),
        (SyntaxLanguage::Xml, &["xml", "svg"]),
    ];

    /// 返回状态栏可选的全部语言，与文件名识别使用同一份清单。
    pub fn all() -> impl Iterator<Item = Self> {
        Self::EXTENSIONS.iter().map(|&(language, _)| language)
    }

    /// 返回编辑器展示的语言名称，独立于用于识别文件的扩展名。
    pub fn name(self) -> &'static str {
        match self {
            Self::C => "C",
            Self::CHeader => "C Header",
            Self::Cpp => "C++",
            Self::Css => "CSS",
            Self::Go => "Go",
            Self::Html => "HTML",
            Self::Java => "Java",
            Self::JavaScript => "JavaScript",
            Self::Json => "JSON",
            Self::Jsonc => "JSONC",
            Self::Log => "Log",
            Self::Markdown => "Markdown",
            Self::ObjectiveC => "Objective-C",
            Self::Properties => "Properties",
            Self::Python => "Python",
            Self::Rust => "Rust",
            Self::Shell => "Shell",
            Self::Sql => "SQL",
            Self::ThreadDump => "JVM Thread Dump",
            Self::Toml => "TOML",
            Self::Tsx => "TSX",
            Self::TypeScript => "TypeScript",
            Self::Xml => "XML",
        }
    }

    /// 根据扩展名选择词法规则，忽略大小写。
    pub(crate) fn from_path(path: &Path) -> Option<Self> {
        let extension = path.extension()?;
        Self::EXTENSIONS.iter().find_map(|(language, names)| {
            names
                .iter()
                .any(|name| extension.eq_ignore_ascii_case(name))
                .then_some(*language)
        })
    }

    /// 前看仅供确认页尾词元，长度按最宽的 UTF-16 编码计。Java 名称可能等候调用括号，Rust 原始字符串最多含 255 个井号。
    fn lookahead(self) -> u64 {
        match self {
            Self::C | Self::CHeader | Self::Cpp | Self::ObjectiveC => 2 * c_family::NAME_LOOKAHEAD,
            Self::Java => 2 * java::NAME_LOOKAHEAD,
            Self::Log | Self::ThreadDump => 2 * thread_dump::LINE_PREFIX_LIMIT,
            Self::Markdown => 2 * markdown::EMPHASIS_LOOKAHEAD,
            Self::Rust => 2 * (2 + 255 + 1),
            _ => 128,
        }
    }

    /// 日志词法状态在完整换行后归零，其他语言需保留跨行的字符串、注释等上下文。
    fn restarts_at_line_break(self) -> bool {
        matches!(self, Self::Log | Self::ThreadDump)
    }
}

/// 当前文档快照中的着色区间。按字节排序、左闭右开，相同类别的相邻区间合并。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyntaxSpan {
    pub range: Range<u64>,
    pub kind: SyntaxKind,
}

// 只为请求覆盖的页收集词元；即使相邻两行的横向片段相隔数 GiB，也不会缓存它们之间的着色结果。
const PAGE: u64 = 4096;
const REQUEST_PAGES: usize = 128;
const CACHED_PAGES: usize = REQUEST_PAGES * 2;
const SCAN_BLOCK: usize = 64 * 1024;
const FIRST_STRIDE: u64 = 256 * 1024;
const MAX_CHECKPOINTS: usize = 4096;
const HOT_CHECKPOINTS: usize = 64;
const CPU_SLICE: Duration = Duration::from_millis(4);
const IDLE_SLICE: Duration = Duration::from_millis(1);
const PUBLISH_INTERVAL: Duration = Duration::from_millis(16);

// GB18030 最长一个标量占四个字节，确定块尾首字节的含义最多再看三个字节。
const GB_LOOKAHEAD: usize = 3;

#[derive(Clone)]
struct LexerState {
    lexer: Lexer,
    // 页缝可以切在多字节标量内部；已在前一块确认的尾字节须屏蔽，不能解释成语法标点。
    gb_tail: usize,
}

#[derive(Clone)]
enum Lexer {
    CFamily(CFamilyLexer),
    Css(CssLexer),
    EcmaScript(EcmaLexer),
    Go(GoLexer),
    Java(JavaLexer),
    Json(JsonLexer),
    Log(ThreadDumpLexer),
    Markdown(MarkdownLexer),
    Markup(MarkupLexer),
    Properties(PropertiesLexer),
    Python(PythonLexer),
    Rust(RustLexer),
    Shell(ShellLexer),
    Sql(SqlLexer),
    Toml(TomlLexer),
}

impl LexerState {
    fn new(language: SyntaxLanguage) -> Self {
        let lexer = match language {
            SyntaxLanguage::C
            | SyntaxLanguage::CHeader
            | SyntaxLanguage::Cpp
            | SyntaxLanguage::ObjectiveC => Lexer::CFamily(CFamilyLexer::new(language)),
            SyntaxLanguage::Css => Lexer::Css(CssLexer::default()),
            SyntaxLanguage::Go => Lexer::Go(GoLexer::default()),
            SyntaxLanguage::Html | SyntaxLanguage::Xml => {
                Lexer::Markup(MarkupLexer::new(language == SyntaxLanguage::Html))
            }
            SyntaxLanguage::Java => Lexer::Java(JavaLexer::default()),
            SyntaxLanguage::JavaScript | SyntaxLanguage::TypeScript | SyntaxLanguage::Tsx => {
                Lexer::EcmaScript(EcmaLexer::new(language))
            }
            SyntaxLanguage::Json | SyntaxLanguage::Jsonc => {
                Lexer::Json(JsonLexer::new(language == SyntaxLanguage::Jsonc))
            }
            SyntaxLanguage::Log | SyntaxLanguage::ThreadDump => {
                Lexer::Log(ThreadDumpLexer::default())
            }
            SyntaxLanguage::Markdown => Lexer::Markdown(MarkdownLexer::default()),
            SyntaxLanguage::Properties => Lexer::Properties(PropertiesLexer::default()),
            SyntaxLanguage::Python => Lexer::Python(PythonLexer::default()),
            SyntaxLanguage::Rust => Lexer::Rust(RustLexer::default()),
            SyntaxLanguage::Shell => Lexer::Shell(ShellLexer::default()),
            SyntaxLanguage::Sql => Lexer::Sql(SqlLexer::default()),
            SyntaxLanguage::Toml => Lexer::Toml(TomlLexer::default()),
        };
        Self { lexer, gb_tail: 0 }
    }
}

impl Lexer {
    /// 从已保存的状态扫描连续的词法字节，按源顺序交付可确认类别的区间。
    fn scan(
        &mut self,
        bytes: &[u8],
        start: u64,
        eof: bool,
        emit: impl FnMut(Range<u64>, SyntaxKind),
    ) {
        match self {
            Self::CFamily(lexer) => lexer.scan(bytes, start, eof, emit),
            Self::Css(lexer) => lexer.scan(bytes, start, eof, emit),
            Self::EcmaScript(lexer) => lexer.scan(bytes, start, eof, emit),
            Self::Go(lexer) => lexer.scan(bytes, start, eof, emit),
            Self::Java(lexer) => lexer.scan(bytes, start, eof, emit),
            Self::Json(lexer) => lexer.scan(bytes, start, eof, emit),
            Self::Log(lexer) => lexer.scan(bytes, start, eof, emit),
            Self::Markdown(lexer) => lexer.scan(bytes, start, eof, emit),
            Self::Markup(lexer) => lexer.scan(bytes, start, eof, emit),
            Self::Properties(lexer) => lexer.scan(bytes, start, eof, emit),
            Self::Python(lexer) => lexer.scan(bytes, start, eof, emit),
            Self::Rust(lexer) => lexer.scan(bytes, start, eof, emit),
            Self::Shell(lexer) => lexer.scan(bytes, start, eof, emit),
            Self::Sql(lexer) => lexer.scan(bytes, start, eof, emit),
            Self::Toml(lexer) => lexer.scan(bytes, start, eof, emit),
        }
    }
}

/// 词法器只区分 ASCII 词法字节与非 ASCII 字节。投影保留 GB 源字节宽度与
/// UTF-16 的码元数，使词元和检查点都能按固定比例映回原文。
struct LexerInput {
    encoding: TextEncoding,
    units: Vec<u8>,
}

impl LexerInput {
    fn scan(
        &mut self,
        state: &mut LexerState,
        source: &[u8],
        count: usize,
        start: u64,
        eof: bool,
        mut emit: impl FnMut(Range<u64>, SyntaxKind),
    ) {
        if self.encoding == TextEncoding::Utf8 {
            state.lexer.scan(&source[..count], start, eof, emit);
            return;
        }
        self.units.clear();
        if self.encoding.is_gb() {
            self.units.extend_from_slice(&source[..count]);
            let mut at = state.gb_tail.min(count);
            self.units[..at].fill(0x80);
            state.gb_tail -= at;
            while at < count {
                if source[at].is_ascii() {
                    at += 1;
                } else {
                    let next = at + self.encoding.gb_unit_len(&source[at..]);
                    self.units[at..next.min(count)].fill(0x80);
                    state.gb_tail = next.saturating_sub(count);
                    at = next;
                }
            }
            state.lexer.scan(&self.units, start, eof, emit);
            return;
        }
        let source = &source[..count];
        self.units.extend(
            source
                .chunks(2)
                .map(|unit| self.encoding.ascii(unit, 0).unwrap_or(0x80)),
        );
        let end = start + source.len() as u64;
        state
            .lexer
            .scan(&self.units, start.div_ceil(2), eof, |range, kind| {
                emit(range.start * 2..range.end.saturating_mul(2).min(end), kind);
            });
    }
}

struct Job {
    document: Arc<Document>,
    pages: Vec<RequestedPage>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RequestedPage {
    number: u64,
    first_visible: u64,
}

#[derive(Default)]
struct Mailbox {
    request: Option<Arc<Job>>,
    spans: Arc<[SyntaxSpan]>,
    complete: bool,
    error: Option<String>,
    unchanged_prefix: Option<u64>,
    stop: bool,
}

struct Shared {
    language: SyntaxLanguage,
    mailbox: Mutex<Mailbox>,
    serial: AtomicU64,
    ready: Condvar,
    notify: Arc<dyn Fn() + Send + Sync>,
}

pub(crate) struct HighlightWorker {
    shared: Arc<Shared>,
    started: bool,
}

impl HighlightWorker {
    /// 首个非空视口到来才创建线程；就绪通知在邮箱解锁后调用。
    pub(crate) fn new(language: SyntaxLanguage, notify: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self {
            shared: Arc::new(Shared {
                language,
                mailbox: Mutex::default(),
                serial: AtomicU64::new(0),
                ready: Condvar::new(),
                notify,
            }),
            started: false,
        }
    }

    /// 返回此工作线程使用的语言，切换显示设置时据此判断是否需要更换词法缓存。
    pub(crate) fn language(&self) -> SyntaxLanguage {
        self.shared.language
    }

    /// 将可见正文片段合并为有界的页请求。重复请求复用相同快照已有的结果。
    pub(crate) fn request(
        &mut self,
        document: Arc<Document>,
        ranges: Vec<Range<u64>>,
    ) -> io::Result<()> {
        let pages = requested_pages(document.len(), ranges, self.shared.language)?;
        if !self.started && !pages.is_empty() {
            let shared = self.shared.clone();
            thread::Builder::new()
                .name("vast-highlight".into())
                .spawn(move || shared.run())?;
            self.started = true;
        }
        let mut mailbox = self.shared.mailbox.lock().expect("高亮邮箱锁已损坏");
        if let Some(previous) = &mailbox.request
            && Arc::ptr_eq(&document, &previous.document)
        {
            if previous.pages == pages {
                return Ok(());
            }
            if !previous.pages.iter().any(|p| {
                pages
                    .binary_search_by_key(&p.number, |page| page.number)
                    .is_ok()
            }) {
                mailbox.spans = Arc::default();
            }
        } else if mailbox.request.is_some() {
            // 直接换文档时旧色全部失效。编辑已撤回请求，只留下经前看边界验证的前缀。
            mailbox.spans = Arc::default();
        }
        mailbox.complete = pages.is_empty();
        if mailbox.complete {
            mailbox.spans = Arc::default();
        }
        mailbox.error = None;
        mailbox.request = Some(Arc::new(Job { document, pages }));
        self.shared.wake();
        Ok(())
    }

    /// 撤回旧结果。新视口等待着色时，只有编辑行之前、已经过词法前看的词元可继续绘制。
    pub(crate) fn invalidate(&mut self, unchanged_prefix: u64, unchanged_lines_end: u64) {
        let mut mailbox = self.shared.mailbox.lock().expect("高亮邮箱锁已损坏");
        let certain_end = unchanged_prefix
            .saturating_sub(self.shared.language.lookahead() + GB_LOOKAHEAD as u64)
            .min(unchanged_lines_end);
        let keep = mailbox
            .spans
            .partition_point(|span| span.range.end <= certain_end);
        if keep < mailbox.spans.len() {
            mailbox.spans = Arc::from(&mailbox.spans[..keep]);
        }
        mailbox.request = None;
        mailbox.complete = false;
        mailbox.error = None;
        mailbox.unchanged_prefix = Some(
            mailbox
                .unchanged_prefix
                .map_or(unchanged_prefix, |old| old.min(unchanged_prefix)),
        );
        self.shared.wake();
    }

    /// 返回已确认的有序区间；持有返回值不会占用后台邮箱锁。
    pub(crate) fn spans(&self) -> Arc<[SyntaxSpan]> {
        self.shared
            .mailbox
            .lock()
            .expect("高亮邮箱锁已损坏")
            .spans
            .clone()
    }

    /// 已交付全部请求页或扫描已失败。完整结果可能没有任何需要着色的词元。
    pub(crate) fn is_complete(&self) -> bool {
        self.shared
            .mailbox
            .lock()
            .expect("高亮邮箱锁已损坏")
            .complete
    }

    /// 读取最新请求的扫描错误。取消或修改目标后旧错误同时清除。
    pub(crate) fn error(&self) -> Option<String> {
        self.shared
            .mailbox
            .lock()
            .expect("高亮邮箱锁已损坏")
            .error
            .clone()
    }
}

impl Drop for HighlightWorker {
    fn drop(&mut self) {
        self.shared.mailbox.lock().expect("高亮邮箱锁已损坏").stop = true;
        self.shared.wake();
    }
}

/// 窗口中的行按文件顺序返回。同一页只请求一次，极端多行或超长区间只着色预算内的部分。
fn requested_pages(
    length: u64,
    ranges: Vec<Range<u64>>,
    language: SyntaxLanguage,
) -> io::Result<Vec<RequestedPage>> {
    let mut pages = Vec::new();
    let mut prior_start = 0;
    for range in ranges {
        if range.start < prior_start || range.start > range.end || range.end > length {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Invalid syntax highlighting range",
            ));
        }
        prior_start = range.start;
        if !range.is_empty() && pages.len() < REQUEST_PAGES {
            let first = (range.start / PAGE).max(
                pages
                    .last()
                    .map_or(0, |last: &RequestedPage| last.number + 1),
            );
            let last = (range.end - 1) / PAGE;
            pages.extend(
                (first..=last)
                    .take(REQUEST_PAGES - pages.len())
                    .map(|number| RequestedPage {
                        number,
                        first_visible: if language.restarts_at_line_break() {
                            (number * PAGE).max(range.start)
                        } else {
                            number * PAGE
                        },
                    }),
            );
        }
    }
    Ok(pages)
}

impl Shared {
    /// 邮箱锁内递增请求序号；后台每次读块之前都能无锁观察到新请求。
    fn wake(&self) {
        self.serial.fetch_add(1, Ordering::Release);
        self.ready.notify_one();
    }

    fn run(&self) {
        let mut handled = 0;
        let mut cache = Cache::default();
        let mut buffer = vec![0; SCAN_BLOCK + GB_LOOKAHEAD];
        loop {
            let (serial, job, prefix) = {
                let mailbox = self.mailbox.lock().expect("高亮邮箱锁已损坏");
                let mut mailbox = self
                    .ready
                    .wait_while(mailbox, |m| {
                        !m.stop
                            && (self.serial.load(Ordering::Acquire) == handled
                                || m.request.is_none())
                    })
                    .expect("高亮邮箱锁已损坏");
                if mailbox.stop {
                    return;
                }
                (
                    self.serial.load(Ordering::Acquire),
                    mailbox.request.as_ref().expect("已有高亮请求").clone(),
                    mailbox.unchanged_prefix.take(),
                )
            };
            handled = serial;
            cache.use_snapshot(&job.document, prefix, self.language.lookahead());
            let result = self.color_pages(serial, &job, &mut cache, &mut buffer);
            if let Err(error) = result {
                self.publish(serial, Arc::default(), true, Some(error.to_string()));
            }
        }
    }

    fn current(&self, serial: u64) -> bool {
        self.serial.load(Ordering::Acquire) == serial
    }

    fn publish(
        &self,
        serial: u64,
        spans: Arc<[SyntaxSpan]>,
        complete: bool,
        error: Option<String>,
    ) {
        let mut mailbox = self.mailbox.lock().expect("高亮邮箱锁已损坏");
        if self.current(serial) && !mailbox.stop {
            mailbox.spans = spans;
            mailbox.complete = complete;
            mailbox.error = error;
            drop(mailbox);
            (self.notify)();
        }
    }

    fn color_pages(
        &self,
        serial: u64,
        job: &Job,
        cache: &mut Cache,
        buffer: &mut [u8],
    ) -> io::Result<()> {
        job.document.validate()?;
        let mut ready: Vec<_> = job
            .pages
            .iter()
            .map(|page| cache.pages.get(&page.number).cloned())
            .collect();
        let mut next_publish = Instant::now();
        let mut busy_since = Instant::now();
        let mut input = LexerInput {
            encoding: job.document.encoding(),
            units: Vec::new(),
        };
        let extra = if input.encoding.is_gb() {
            GB_LOOKAHEAD as u64
        } else {
            0
        };
        let mut pending: VecDeque<_> = (0..job.pages.len())
            .filter(|&index| ready[index].is_none())
            .map(|index| (index, false))
            .collect();
        while let Some((index, recover_long_line)) = pending.pop_front() {
            if !self.current(serial) {
                return Ok(());
            }
            let page = job.pages[index];
            let page_start = page.number * PAGE;
            let end = page_start.saturating_add(PAGE).min(job.document.len());
            let (mut position, mut lexer) = cache.nearest(page_start, self.language);
            // 下一处可见内容可能远在巨行另一端，先交付已就绪的可见片段。
            if page_start - position > SCAN_BLOCK as u64 {
                if (recover_long_line || Instant::now() >= next_publish)
                    && ready.iter().any(Option::is_some)
                {
                    self.publish(serial, merge_pages(&ready), false, None);
                    next_publish = Instant::now() + PUBLISH_INTERVAL;
                }
                if self.language.restarts_at_line_break() {
                    // 日志状态在 CR 或 LF 后完全复位。优先交付附近完整行，巨行的未确认前缀最后再恢复。
                    let restart = if recover_long_line {
                        self.previous_log_line(serial, &job.document, position..page_start, buffer)?
                    } else {
                        let line = nearby_log_line(&job.document, page_start..end, buffer)?;
                        if line.is_none_or(|at| at > page.first_visible) {
                            pending.push_back((index, true));
                        }
                        if line.is_none() {
                            continue;
                        }
                        line
                    };
                    if let Some(at) = restart {
                        position = at;
                        lexer = LexerState::new(self.language);
                    }
                }
            }
            let start = page_start.max(position);
            while position < start {
                if !self.current(serial) {
                    return Ok(());
                }
                // 对齐读块保证连续扫描一定经过稀疏检查点。存入的状态只依赖该位置之前的字节。
                let bytes = (SCAN_BLOCK as u64 - position % SCAN_BLOCK as u64).min(start - position)
                    as usize;
                let count = (job.document.len() - position).min(bytes as u64 + extra) as usize;
                job.document
                    .read_exact(DocumentOffset(position), &mut buffer[..count])?;
                input.scan(
                    &mut lexer,
                    &buffer[..count],
                    bytes,
                    position,
                    false,
                    |_, _| {},
                );
                position += bytes as u64;
                cache.remember(position, &lexer);
                if busy_since.elapsed() >= CPU_SLICE {
                    thread::sleep(IDLE_SLICE);
                    job.document.validate()?;
                    busy_since = Instant::now();
                }
            }
            let extended = end
                .saturating_add(self.language.lookahead())
                .min(job.document.len());
            let read_end = extended.saturating_add(extra).min(job.document.len());
            let count = (read_end - start) as usize;
            job.document
                .read_exact(DocumentOffset(start), &mut buffer[..count])?;
            let mut spans = Vec::new();
            let mut emit = |range: Range<u64>, kind| {
                let clipped = range.start.max(start)..range.end.min(end);
                if !clipped.is_empty() {
                    append_span(&mut spans, clipped, kind);
                }
            };
            let body = (end - start) as usize;
            input.scan(&mut lexer, &buffer[..count], body, start, false, &mut emit);
            cache.remember(end, &lexer);
            input.scan(
                &mut lexer,
                &buffer[body..count],
                (extended - end) as usize,
                end,
                extended == job.document.len(),
                emit,
            );
            let spans: Arc<[SyntaxSpan]> = spans.into();
            // 页中换行后的状态可信，但仍有未知前缀的页面不能作为整页缓存复用。
            if start == page_start {
                cache.store_page(page.number, spans.clone());
            }
            ready[index] = Some(spans);
            if Instant::now() >= next_publish && !pending.is_empty() {
                job.document.validate()?;
                self.publish(serial, merge_pages(&ready), false, None);
                next_publish = Instant::now() + PUBLISH_INTERVAL;
            }
        }
        job.document.validate()?;
        self.publish(serial, merge_pages(&ready), true, None);
        Ok(())
    }

    /// 超长日志行须从真实行首或已有检查点还原引号与多字节状态，每个读块都可取消。
    fn previous_log_line(
        &self,
        serial: u64,
        document: &Document,
        range: Range<u64>,
        buffer: &mut [u8],
    ) -> io::Result<Option<u64>> {
        let encoding = document.encoding();
        let mut end = range.end;
        while end > range.start && self.current(serial) {
            let base = end.saturating_sub(SCAN_BLOCK as u64).max(range.start);
            let bytes = &mut buffer[..(end - base) as usize];
            document.read_exact(DocumentOffset(base), bytes)?;
            if let Some(at) = encoding.rfind_break(bytes) {
                return Ok(Some(base + (at + encoding.unit_bytes()) as u64));
            }
            end = base;
        }
        Ok(None)
    }
}

/// 冷跳转只探测目标页及其前方一个读块。编码的换行查找保证返回位置是完整字符的边界。
fn nearby_log_line(
    document: &Document,
    page: Range<u64>,
    buffer: &mut [u8],
) -> io::Result<Option<u64>> {
    let base = page.start.saturating_sub(SCAN_BLOCK as u64 - PAGE);
    let bytes = &mut buffer[..(page.end - base) as usize];
    document.read_exact(DocumentOffset(base), bytes)?;
    let (before, body) = bytes.split_at((page.start - base) as usize);
    let encoding = document.encoding();
    let width = encoding.unit_bytes();
    Ok(encoding
        .rfind_break(before)
        .map(|at| base + (at + width) as u64)
        .or_else(|| {
            encoding
                .find_break(body)
                .map(|at| page.start + (at + width) as u64)
        }))
}

fn append_span(spans: &mut Vec<SyntaxSpan>, range: Range<u64>, kind: SyntaxKind) {
    if let Some(last) = spans.last_mut()
        && last.kind == kind
        && last.range.end == range.start
    {
        last.range.end = range.end;
    } else {
        spans.push(SyntaxSpan { range, kind });
    }
}

fn merge_pages(pages: &[Option<Arc<[SyntaxSpan]>>]) -> Arc<[SyntaxSpan]> {
    let mut spans = Vec::new();
    for page in pages.iter().flatten() {
        for span in page.iter() {
            append_span(&mut spans, span.range.clone(), span.kind);
        }
    }
    spans.into()
}

#[derive(Default)]
struct Cache {
    document: Option<Arc<Document>>,
    stride: u64,
    sparse: BTreeMap<u64, LexerState>,
    recent: VecDeque<(u64, LexerState)>,
    pages: BTreeMap<u64, Arc<[SyntaxSpan]>>,
    page_order: VecDeque<u64>,
}

impl Cache {
    /// 新快照只继承修改点之前的状态。页尾前看可能依赖修改点之后的文本，因此同时淘汰跨界页。
    fn use_snapshot(&mut self, document: &Arc<Document>, prefix: Option<u64>, lookahead: u64) {
        if prefix.is_none()
            && self
                .document
                .as_ref()
                .is_some_and(|old| Arc::ptr_eq(old, document))
        {
            return;
        }
        let mut keep = prefix.unwrap_or(0).min(document.len());
        if document.encoding().is_gb() {
            // 编辑点之前的码元可能因后三个字节变化而变为不同长度，淘汰依赖该前看的检查点。
            keep = keep.saturating_sub(GB_LOOKAHEAD as u64);
        }
        self.sparse.retain(|offset, _| *offset <= keep);
        self.recent.retain(|(offset, _)| *offset <= keep);
        self.pages
            .retain(|page, _| (page + 1).saturating_mul(PAGE).saturating_add(lookahead) <= keep);
        self.page_order.retain(|page| self.pages.contains_key(page));
        if self.document.is_none() || keep == 0 {
            self.stride = FIRST_STRIDE;
        }
        self.document = Some(document.clone());
    }

    /// 热点保留每个近期读块的末状态，远端每达到上限就将检查点间距加倍，内存与文件大小无关。
    fn remember(&mut self, offset: u64, lexer: &LexerState) {
        if offset.is_multiple_of(self.stride) {
            self.sparse.insert(offset, lexer.clone());
            if self.sparse.len() > MAX_CHECKPOINTS {
                self.stride = self.stride.saturating_mul(2);
                self.sparse
                    .retain(|offset, _| offset.is_multiple_of(self.stride));
            }
        }
        if self.recent.len() == HOT_CHECKPOINTS {
            self.recent.pop_front();
        }
        self.recent.push_back((offset, lexer.clone()));
    }

    fn nearest(&self, limit: u64, language: SyntaxLanguage) -> (u64, LexerState) {
        let sparse = self
            .sparse
            .range(..=limit)
            .next_back()
            .map(|(&offset, lexer)| (offset, lexer));
        let recent = self
            .recent
            .iter()
            .filter(|(offset, _)| *offset <= limit)
            .map(|(offset, lexer)| (*offset, lexer))
            .max_by_key(|(offset, _)| *offset);
        sparse
            .into_iter()
            .chain(recent)
            .max_by_key(|(offset, _)| *offset)
            .map_or_else(
                || (0, LexerState::new(language)),
                |(offset, lexer)| (offset, lexer.clone()),
            )
    }

    fn store_page(&mut self, page: u64, spans: Arc<[SyntaxSpan]>) {
        if self.pages.len() == CACHED_PAGES {
            let oldest = self.page_order.pop_front().expect("高亮页缓存已满");
            self.pages.remove(&oldest);
        }
        self.pages.insert(page, spans);
        self.page_order.push_back(page);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::EditSnapshot;
    use std::{fs, io::Write, sync::mpsc};

    /// 在不同位置切开词元，并从复制的检查点续扫，核对每个原始字节的类别和交付顺序。
    pub(super) fn assert_chunk_colors(
        language: SyntaxLanguage,
        pieces: &[(&str, Option<SyntaxKind>)],
    ) {
        let input = pieces.iter().map(|(s, _)| *s).collect::<String>();
        let expected: Vec<_> = pieces
            .iter()
            .flat_map(|(s, kind)| std::iter::repeat_n(*kind, s.len()))
            .collect();
        let base = 5_000_000_000;
        for size in 1..=input.len() {
            let mut lexer = LexerState::new(language).lexer;
            let mut colored = vec![None; input.len()];
            let mut last = base;
            let mut emit = |span: Range<u64>, kind| {
                assert!(span.start >= last && span.start < span.end);
                last = span.end;
                colored[(span.start - base) as usize..(span.end - base) as usize].fill(Some(kind));
            };
            for (i, chunk) in input.as_bytes().chunks(size).enumerate() {
                let mut checkpoint = lexer.clone();
                checkpoint.scan(chunk, base + (i * size) as u64, false, &mut emit);
                lexer = checkpoint;
            }
            lexer.scan(&[], base + input.len() as u64, true, emit);
            assert_eq!(colored, expected, "分块长度 {size}");
        }
    }

    fn window(range: Range<u64>) -> Vec<Range<u64>> {
        std::iter::once(range).collect()
    }

    fn snapshot(text: &str) -> Arc<Document> {
        Arc::new(Document::Edited(EditSnapshot::new(
            text,
            TextEncoding::Utf8,
            false,
        )))
    }

    fn worker() -> HighlightWorker {
        let consumer = thread::current();
        HighlightWorker::new(SyntaxLanguage::Java, Arc::new(move || consumer.unpark()))
    }

    fn await_result(worker: &HighlightWorker, check: impl Fn(&[SyntaxSpan]) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !check(&worker.spans()) {
            assert!(worker.error().is_none(), "{:?}", worker.error());
            assert!(Instant::now() < deadline, "等候高亮结果超时");
            thread::park_timeout(deadline.saturating_duration_since(Instant::now()));
        }
    }

    #[test]
    fn markdown_emphasis_across_utf16_pages_tracks_its_closing_marker() {
        let consumer = thread::current();
        let mut worker = HighlightWorker::new(
            SyntaxLanguage::Markdown,
            Arc::new(move || consumer.unpark()),
        );
        let prefix = "x".repeat(PAGE as usize / 2 - 3);
        let phrase = "路线".repeat(60);
        let opening = PAGE - 4;
        let closing = PAGE + 2 * phrase.encode_utf16().count() as u64;
        for end_marks in ["**", "  "] {
            let source = format!("{prefix} **{phrase}{end_marks}\n# next");
            let doc = Arc::new(Document::Edited(EditSnapshot::new(
                &source,
                TextEncoding::Utf16Le,
                false,
            )));
            let end = doc.len();
            if end_marks != "**" {
                worker.invalidate(closing, 0);
            }
            worker.request(doc, window(opening..end)).unwrap();
            await_result(&worker, |spans| {
                spans
                    .iter()
                    .any(|s| s.kind == SyntaxKind::Keyword && s.range.end == end)
            });
            let spans = worker.spans();
            if end_marks == "**" {
                assert!(
                    spans.iter().any(
                        |s| s.kind == SyntaxKind::Property && s.range == (opening..closing + 4)
                    )
                );
            } else {
                assert!(spans.iter().all(|s| s.kind != SyntaxKind::Property));
            }
        }
    }

    #[test]
    fn utf16_thread_header_recolors_when_its_id_changes_on_the_next_page() {
        let consumer = thread::current();
        let mut worker =
            HighlightWorker::new(SyntaxLanguage::Log, Arc::new(move || consumer.unpark()));
        let prefix = " ".repeat(PAGE as usize / 2 - 3);
        let name = "\"线程\"";
        let name_start = 2 * prefix.len() as u64;
        let name_end = name_start + 2 * name.encode_utf16().count() as u64;
        for thread_id in ["#7", "说明"] {
            let source = format!("{prefix}{name} {thread_id}\nINFO");
            let doc = Arc::new(Document::Edited(EditSnapshot::new(
                &source,
                TextEncoding::Utf16Le,
                false,
            )));
            if thread_id != "#7" {
                worker.invalidate(name_end + 2, 0);
            }
            let end = doc.len();
            worker.request(doc, window(name_start..end)).unwrap();
            await_result(&worker, |spans| {
                spans
                    .iter()
                    .any(|span| span.kind == SyntaxKind::Type && span.range.end == end)
            });
            let spans = worker.spans();
            if thread_id == "#7" {
                assert!(
                    spans.iter().any(|span| span.kind == SyntaxKind::String
                        && span.range == (name_start..name_end))
                );
            } else {
                assert!(spans.iter().all(|span| span.kind != SyntaxKind::String));
            }
        }
    }

    #[test]
    fn page_boundaries_preserve_multiline_context_keywords_and_utf8() {
        let mut text = " ".repeat(PAGE as usize - 2);
        text.push_str("class A { /*");
        text.push_str(&"字\n".repeat(SCAN_BLOCK));
        text.push_str("*/ return true;");
        let end = text.len() as u64;
        let mut worker = worker();
        worker
            .request(snapshot(&text), vec![PAGE - 2..PAGE + 3, end - 16..end])
            .unwrap();
        await_result(&worker, |spans| {
            spans.iter().any(|s| s.kind == SyntaxKind::Literal)
        });
        let spans = worker.spans();
        assert!(
            spans
                .iter()
                .any(|s| s.kind == SyntaxKind::Keyword && s.range == (PAGE - 2..PAGE + 3))
        );
        assert!(
            spans
                .iter()
                .any(|s| s.kind == SyntaxKind::Comment && s.range.end == end - 13)
        );
        assert!(
            spans
                .iter()
                .any(|s| s.kind == SyntaxKind::Keyword && s.range == (end - 12..end - 6))
        );
        assert!(
            spans
                .windows(2)
                .all(|pair| pair[0].range.end <= pair[1].range.start)
        );
        assert!(
            spans
                .iter()
                .map(|s| s.range.end - s.range.start)
                .sum::<u64>()
                < PAGE * 4
        );
    }

    #[test]
    fn java_member_recolors_before_the_page_boundary_when_call_parentheses_change() {
        // 保留字段名前两个 UTF-16 码元在第一页，让后页中的括号决定这两个码元是否属于方法。
        let mut text = " ".repeat(PAGE as usize / 2 - "this.se".len());
        text.push_str("this.setMinEvictableIdleTimeMillis");
        let member_end = (text.len() * 2) as u64;
        // 括号落在旧的 128 字节前看范围外，移除它会改变上一页的着色。
        text.push_str(&" ".repeat(72));
        let paren = text.len();
        text.push_str("(); return 0;");
        let member = PAGE - 4..member_end;
        let mut worker = worker();
        let paint = |worker: &mut HighlightWorker, source: &str| {
            let doc = Arc::new(Document::Edited(EditSnapshot::new(
                source,
                TextEncoding::Utf16Le,
                true,
            )));
            worker.request(doc, window(member.clone())).unwrap();
            await_result(worker, |spans| {
                spans.iter().any(|s| s.kind == SyntaxKind::Number)
            });
            worker.spans()
        };
        let before = paint(&mut worker, &text);
        assert!(
            before
                .iter()
                .any(|s| s.range == member && s.kind == SyntaxKind::Function)
        );
        worker.invalidate((paren * 2) as u64, 0);
        text.replace_range(paren..paren + 2, "");
        let after = paint(&mut worker, &text);
        assert!(
            after
                .iter()
                .any(|s| s.range == member && s.kind == SyntaxKind::Property)
        );
    }

    #[test]
    fn utf16_java_pages_return_original_keyword_comment_and_string_ranges() {
        for encoding in [TextEncoding::Utf16Le, TextEncoding::Utf16Be] {
            // 字符串中的代理对跨过第一页，类名旁的汉字有一个字节形似 ASCII 斜杠。
            let mut text = " ".repeat(PAGE as usize / 2 - 2);
            text.push_str("\"😀\"; /*中*/ class 伯 {}");
            let end = encoding.try_encoded_len(&text).unwrap();
            let quote = PAGE - 4;
            let comment = text.find("/*").unwrap();
            let class = text.find("class").unwrap();
            let class = encoding.try_encoded_len(&text[..class]).unwrap();
            let comment = encoding.try_encoded_len(&text[..comment]).unwrap();
            let mut worker = worker();
            let doc = Arc::new(Document::Edited(EditSnapshot::new(&text, encoding, true)));
            worker.request(doc, window(quote..end)).unwrap();
            await_result(&worker, |spans| {
                spans.iter().any(|span| span.kind == SyntaxKind::Keyword)
            });
            let spans = worker.spans();
            for (kind, range) in [
                (SyntaxKind::Comment, comment..comment + 10),
                (SyntaxKind::Keyword, class..class + 10),
                (SyntaxKind::String, quote..quote + 8),
            ] {
                assert!(
                    spans.iter().any(|s| s.kind == kind && s.range == range),
                    "{encoding:?} {range:?} {spans:?}"
                );
            }
        }
    }

    #[test]
    fn utf16_rust_page_recolors_after_editing_a_distant_raw_string_delimiter() {
        let mut text = String::from("fn f() { let _ = ");
        text.push_str(&" ".repeat(PAGE as usize / 2 - text.len() - 1));
        text.push_str("br");
        text.push_str(&"#".repeat(255));
        let quote = text.len();
        text.push_str("\"body\"");
        text.push_str(&"#".repeat(255));
        text.push_str("; }");
        let doc = |text: &str| {
            Arc::new(Document::Edited(EditSnapshot::new(
                text,
                TextEncoding::Utf16Be,
                false,
            )))
        };
        let consumer = thread::current();
        let mut worker =
            HighlightWorker::new(SyntaxLanguage::Rust, Arc::new(move || consumer.unpark()));
        let paint_first_page = |worker: &mut HighlightWorker, text: &str| {
            worker.request(doc(text), window(0..PAGE)).unwrap();
            await_result(worker, |spans| {
                spans.iter().any(|s| s.kind == SyntaxKind::Keyword)
            });
            worker.spans()
        };
        let before = paint_first_page(&mut worker, &text);
        assert!(
            before
                .iter()
                .any(|s| s.kind == SyntaxKind::String && s.range == (PAGE - 2..PAGE))
        );

        // 引号距第一页末超过普通语言的前看预算，修改它也应撤回上一页中前缀的颜色。
        worker.invalidate((quote * 2) as u64, 0);
        text.replace_range(quote..quote + 1, " ");
        let after = paint_first_page(&mut worker, &text);
        assert!(after.iter().all(|s| s.kind != SyntaxKind::String));
    }

    #[test]
    fn gb_multibyte_trail_at_page_and_checkpoint_never_escapes_a_java_quote() {
        for encoding in [TextEncoding::Gbk, TextEncoding::Gb18030] {
            let mut file = tempfile::NamedTempFile::new().unwrap();
            let start = SCAN_BLOCK as u64 - 2;
            let mut raw = vec![b' '; start as usize];
            raw.extend_from_slice(b"\"\x81\x5c\"; class Name");
            let end = raw.len() as u64;
            file.write_all(&raw).unwrap();
            let doc = Arc::new(Document::open_with_encoding(file.path(), Some(encoding)).unwrap());
            let mut initial = worker();
            initial.request(doc.clone(), window(start..end)).unwrap();
            await_result(&initial, |spans| {
                spans.iter().any(|s| s.kind == SyntaxKind::Keyword)
            });
            let spans = initial.spans();
            assert!(
                spans
                    .iter()
                    .any(|s| s.kind == SyntaxKind::String && s.range == (start..start + 4))
            );
            assert!(
                spans
                    .iter()
                    .any(|s| s.kind == SyntaxKind::Keyword && s.range == (start + 6..start + 11))
            );
            // 另起线程冷读后页，使首次回复真正依赖已扫描的 64 KiB 块尾。
            let mut cold = worker();
            cold.request(doc, window(start + 2..end)).unwrap();
            await_result(&cold, |spans| {
                spans.iter().any(|s| s.kind == SyntaxKind::Keyword)
            });
            assert!(
                cold.spans()
                    .iter()
                    .any(|s| s.kind == SyntaxKind::String && s.range == (start + 2..start + 4))
            );
        }
    }

    #[test]
    fn edition_invalidates_lookahead_and_changed_comment_state() {
        // 首个版本以独立关键字结尾，接着插入标识符后缀，旧文件结束处的颜色也要重算。
        let mut worker = worker();
        let mut text = " ".repeat(PAGE as usize - 5);
        text.push_str("class");
        worker.request(snapshot(&text), window(0..PAGE)).unwrap();
        await_result(&worker, |spans| {
            spans
                .iter()
                .any(|s| s.range.end == PAGE && s.kind == SyntaxKind::Keyword)
        });
        worker.invalidate(PAGE, 0);
        assert!(worker.spans().is_empty());
        text.push_str("User return");
        let end = text.len() as u64;
        worker.request(snapshot(&text), window(0..end)).unwrap();
        await_result(&worker, |spans| {
            spans
                .iter()
                .any(|s| s.range.end == end && s.kind == SyntaxKind::Keyword)
        });
        assert_eq!(worker.spans().len(), 1);
        worker.invalidate(0, 0);
        text.replace_range(0..2, "/*");
        worker
            .request(snapshot(&text), window(end - 6..end))
            .unwrap();
        await_result(&worker, |spans| {
            spans
                .iter()
                .any(|s| s.kind == SyntaxKind::Comment && s.range.end == end)
        });
        assert!(worker.spans().iter().all(|s| s.kind == SyntaxKind::Comment));
    }

    #[test]
    fn cold_jump_can_be_superseded_before_scanning_a_huge_prefix() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(b"class M { /*").unwrap();
        file.as_file().set_len(16 << 20).unwrap();
        let doc = Arc::new(Document::open(file.path()).unwrap());
        let (send, events) = mpsc::channel();
        let (resume, waiting) = mpsc::channel();
        let gate = Mutex::new(Some(waiting));
        let mut worker = HighlightWorker::new(
            SyntaxLanguage::Java,
            Arc::new(move || {
                send.send(()).expect("测试线程应在完成通知前保持接收");
                if let Some(waiting) = gate.lock().unwrap().take() {
                    waiting
                        .recv_timeout(Duration::from_secs(5))
                        .expect("等候测试切换视口超时");
                }
            }),
        );
        let far = 14_u64 << 20;
        worker
            .request(doc.clone(), vec![0..12, far..far + 120])
            .unwrap();
        events.recv_timeout(Duration::from_secs(5)).unwrap();
        // 在巨行另一侧仍待扫描时先交付首行，并允许前台在通知回调尚未退出时切换视口。
        assert!(
            worker
                .spans()
                .iter()
                .any(|s| s.kind == SyntaxKind::Keyword && s.range == (0..5))
        );
        assert!(worker.spans().iter().all(|s| s.range.end <= PAGE));
        worker.request(doc, window(0..12)).unwrap();
        resume.send(()).unwrap();
        events.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(worker.spans().iter().all(|s| s.range.end <= PAGE));
    }

    #[test]
    fn source_change_is_reported_instead_of_publishing_cached_colors() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(b"class Old").unwrap();
        let doc = Arc::new(Document::open(file.path()).unwrap());
        fs::write(file.path(), b"short").unwrap();
        let (send, events) = mpsc::channel();
        let mut worker = HighlightWorker::new(
            SyntaxLanguage::Java,
            Arc::new(move || {
                send.send(()).expect("测试线程应等待源文件错误通知");
            }),
        );
        worker.request(doc, window(0..5)).unwrap();
        events.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(
            worker
                .error()
                .is_some_and(|e| e.contains("changed on disk"))
        );
        assert!(worker.spans().is_empty());
    }

    #[test]
    fn remote_log_fragment_recovers_the_quote_before_a_long_field_in_every_encoding() {
        // “上”的 UTF-16 码元含 0A，“乗”的 GB 尾字节为反斜杠，均不能改变当前引号状态。
        let prefix = format!(
            "{}\rmsg=\"{}上乗 ",
            "x".repeat(SCAN_BLOCK * 2),
            "x".repeat(SCAN_BLOCK * 2)
        );
        let source = format!("{prefix}[WARN]\" level=ERROR\nINFO");
        for encoding in [
            TextEncoding::Utf8,
            TextEncoding::Utf16Le,
            TextEncoding::Utf16Be,
            TextEncoding::Gbk,
            TextEncoding::Gb18030,
        ] {
            let doc = Arc::new(Document::Edited(EditSnapshot::new(
                &source, encoding, false,
            )));
            let visible = encoding.try_encoded_len(&prefix).unwrap();
            let width = encoding.unit_bytes() as u64;
            let last = doc.len();
            let consumer = thread::current();
            let mut worker =
                HighlightWorker::new(SyntaxLanguage::Log, Arc::new(move || consumer.unpark()));
            // 先只显示页尾的独立日志行，再向左揭示同页中依赖巨行上下文的字段。
            worker
                .request(doc.clone(), window(last - 4 * width..last))
                .unwrap();
            await_result(&worker, |spans| {
                spans.iter().any(|s| s.kind == SyntaxKind::Type)
            });
            assert!(worker.spans().iter().all(|s| s.kind != SyntaxKind::Literal));
            worker.request(doc, window(visible..last)).unwrap();
            await_result(&worker, |spans| {
                spans.iter().any(|s| s.kind == SyntaxKind::Literal)
            });
            assert_eq!(
                &*worker.spans(),
                &[
                    SyntaxSpan {
                        range: last - 10 * width..last - 5 * width,
                        kind: SyntaxKind::Literal
                    },
                    SyntaxSpan {
                        range: last - 4 * width..last,
                        kind: SyntaxKind::Type
                    },
                ],
                "{encoding:?}"
            );
        }
    }

    #[test]
    fn sparse_requests_and_checkpoints_stay_bounded() {
        let pages = requested_pages(u64::MAX, window(0..u64::MAX), SyntaxLanguage::Log).unwrap();
        assert_eq!(pages.len(), REQUEST_PAGES);
        let end = u64::MAX;
        assert_eq!(
            requested_pages(end, vec![0..1, end - 2..end], SyntaxLanguage::Log).unwrap(),
            [
                RequestedPage {
                    number: 0,
                    first_visible: 0
                },
                RequestedPage {
                    number: (end - 1) / PAGE,
                    first_visible: end - 2
                }
            ]
        );
        assert!(requested_pages(7, window(6..8), SyntaxLanguage::Log).is_err());
        assert!(requested_pages(7, vec![5..6, 0..2], SyntaxLanguage::Log).is_err());
        let mut cache = Cache::default();
        cache.use_snapshot(&snapshot(""), None, SyntaxLanguage::Java.lookahead());
        for i in 1..=MAX_CHECKPOINTS as u64 * 3 {
            cache.remember(i * FIRST_STRIDE, &LexerState::new(SyntaxLanguage::Java));
        }
        assert!(cache.sparse.len() <= MAX_CHECKPOINTS);
        assert!(cache.recent.len() <= HOT_CHECKPOINTS);
        assert!(cache.stride > FIRST_STRIDE);
    }
}
