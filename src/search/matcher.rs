//! 匹配器始终返回正文的逻辑字节位置。已编译查询可在多个只读扫描之间共享。

mod stream;

use std::{
    io,
    ops::Range,
    time::{Duration, Instant},
};

use memchr::{memmem::Finder, memrchr};
use regex_automata::{
    Input,
    meta::Regex,
    nfa::thompson::{NFA, WhichCaptures},
};
use regex_syntax::hir::{Class, Hir, HirKind};

use super::SearchOptions;
use crate::{document::Document, position::DocumentOffset};

pub(super) const BLOCK_BYTES: usize = 1024 * 1024;
const CONTEXT: u64 = 4;
const MAX_NFA_BYTES: usize = 4 * 1024 * 1024;

pub(super) enum MatchProgram {
    Literal(Finder<'static>),
    Pattern(Box<Pattern>),
}

pub(super) struct Pattern {
    regex: Regex,
    // 只为最大匹配长度超出窗口的模式编译流式状态。
    stream: Option<NFA>,
    max_width: Option<usize>,
    consumes_newline: bool,
}

impl MatchProgram {
    /// 编译指定模式。语法无效或自动机超出内存预算时返回可显示的错误。
    pub(super) fn compile(query: &str, options: SearchOptions) -> io::Result<Self> {
        if query.is_empty() || query.len() > super::MAX_QUERY_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "搜索文字不能为空，且 UTF-8 长度不能超过 1 MiB",
            ));
        }
        if !options.regex && options.case_sensitive {
            return Ok(Self::Literal(Finder::new(query).into_owned()));
        }
        let source = if options.regex {
            query.into()
        } else {
            regex_syntax::escape(query)
        };
        let hir = regex_syntax::ParserBuilder::new()
            .case_insensitive(!options.case_sensitive)
            .multi_line(true)
            .crlf(true)
            .build()
            .parse(&source)
            .map_err(syntax_error)?;
        let max_width = hir.properties().maximum_len().filter(|&n| n <= BLOCK_BYTES);
        let regex = Regex::builder()
            .configure(Regex::config().nfa_size_limit(Some(MAX_NFA_BYTES)))
            .build_from_hir(&hir)
            .map_err(|error| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("无法编译搜索表达式（{error}）"),
                )
            })?;
        let stream = if max_width.is_none() {
            Some(
                NFA::compiler()
                    .configure(
                        NFA::config()
                            .which_captures(WhichCaptures::None)
                            .nfa_size_limit(Some(MAX_NFA_BYTES)),
                    )
                    .build_from_hir(&hir)
                    .map_err(|error| {
                        io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!("无法编译跨块表达式（{error}）"),
                        )
                    })?,
            )
        } else {
            None
        };
        Ok(Self::Pattern(Box::new(Pattern {
            regex,
            stream,
            max_width,
            consumes_newline: consumes_newline(&hir),
        })))
    }

    /// 返回真实 LF 是否足以分隔候选，用于从就近行首重新定位全文序列中的命中。
    pub(super) fn stays_within_line(&self) -> bool {
        match self {
            Self::Literal(finder) => !finder.needle().contains(&b'\n'),
            Self::Pattern(pattern) => !pattern.consumes_newline,
        }
    }

    /// 从 start 开始顺序报告非重叠命中。任一回调返回 false 会停止扫描，进度使用绝对字节。
    pub(super) fn scan(
        &self,
        document: &Document,
        start: u64,
        progress: impl FnMut(u64) -> bool,
        found: impl FnMut(Range<u64>) -> bool,
    ) -> io::Result<()> {
        self.scan_blocks(document, start, BLOCK_BYTES, progress, found)
    }

    fn scan_blocks(
        &self,
        document: &Document,
        start: u64,
        block: usize,
        mut progress: impl FnMut(u64) -> bool,
        mut found: impl FnMut(Range<u64>) -> bool,
    ) -> io::Result<()> {
        if start > document.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "搜索起点超出正文",
            ));
        }
        document.validate()?;
        let ahead = match self {
            Self::Literal(finder) => finder.needle().len().saturating_sub(1),
            Self::Pattern(pattern) => pattern.max_width.unwrap_or(0),
        };
        let line_batches =
            matches!(self, Self::Pattern(p) if p.max_width.is_none() && !p.consumes_newline);
        let mut window = Window::new(document, block, ahead, line_batches);
        let mut at = start;
        let mut previous_end = None;
        let mut machine = match self {
            Self::Pattern(pattern) => pattern.stream.as_ref().map(stream::Machine::new),
            _ => None,
        };
        while at <= document.len() {
            if !window.ensure(at, &mut progress)? {
                break;
            }
            let eof = window.core_end == document.len();
            let stable_end = match self {
                Self::Literal(_) => Some(window.core_end),
                Self::Pattern(pattern) if eof || pattern.max_width.is_some() => {
                    Some(window.core_end)
                }
                Self::Pattern(pattern) if !pattern.consumes_newline => {
                    window.after_newline.filter(|&end| end > at)
                }
                _ => None,
            };
            let mut emit = |hit: Range<u64>| {
                if hit.is_empty() && previous_end == Some(hit.start) {
                    return true;
                }
                previous_end = Some(hit.end);
                found(hit)
            };
            if let Some(end) = stable_end {
                let offset = window.base;
                let local = (at - offset) as usize;
                let mut keep = true;
                let mut accept = |range: Range<usize>| {
                    let hit = offset + range.start as u64..offset + range.end as u64;
                    if !eof && hit.start >= end {
                        return false;
                    }
                    at = at.max(hit.end);
                    keep = emit(hit);
                    keep
                };
                match self {
                    Self::Literal(finder) => {
                        for i in finder.find_iter(&window.bytes[local..]) {
                            if !accept(local + i..local + i + finder.needle().len()) {
                                break;
                            }
                        }
                    }
                    Self::Pattern(pattern) => {
                        let input = Input::new(&window.bytes).range(local..);
                        for hit in pattern.regex.find_iter(input) {
                            if !accept(hit.range()) {
                                break;
                            }
                        }
                    }
                }
                if !keep || eof {
                    break;
                }
                at = at.max(end);
                // 最后一个完整行之后的窄尾部与下一块一起交给快速引擎。
                window.core_start = u64::MAX;
            } else {
                // 没有可证明安全的切点，贪婪分支可能一直延伸到任意远的块。
                let machine = machine.as_mut().expect("无界模式已编译流式自动机");
                let hit = match machine.next(&mut window, at, &mut progress)? {
                    stream::Step::Found(hit) => hit,
                    stream::Step::NextLine(start) => {
                        at = start;
                        window.core_start = u64::MAX;
                        continue;
                    }
                    stream::Step::Done => break,
                };
                at = if hit.is_empty() {
                    hit.end.saturating_add(1)
                } else {
                    hit.end
                };
                let final_empty = hit.is_empty() && hit.end == document.len();
                if !emit(hit) || final_empty {
                    break;
                }
            }
        }
        document.validate()
    }
}

/// 仅返回表达式中的错误位置和原因，避免把整段用户输入复制进界面提示。
fn syntax_error(error: regex_syntax::Error) -> io::Error {
    use regex_syntax::{ast::ErrorKind as Parse, hir::ErrorKind as Translate};
    let (position, reason) = match error {
        regex_syntax::Error::Parse(error) => {
            let reason = match error.kind() {
                Parse::ClassUnclosed => "字符组缺少 ]",
                Parse::GroupUnclosed => "分组缺少 )",
                Parse::GroupUnopened => "多余的 )",
                Parse::ClassRangeInvalid | Parse::ClassRangeLiteral => "字符范围无效",
                Parse::RepetitionMissing => "重复符号前缺少表达式",
                Parse::RepetitionCountUnclosed => "重复次数缺少 }",
                Parse::RepetitionCountInvalid | Parse::RepetitionCountDecimalEmpty => {
                    "重复次数无效"
                }
                Parse::EscapeUnrecognized
                | Parse::EscapeUnexpectedEof
                | Parse::ClassEscapeInvalid => "转义符无效",
                Parse::UnsupportedBackreference => "不支持反向引用",
                Parse::UnsupportedLookAround => "不支持前瞻或后顾断言",
                Parse::FlagUnrecognized => "未知的模式标记",
                Parse::NestLimitExceeded(_) => "表达式嵌套过深",
                _ => "语法无效",
            };
            (error.span().start, reason)
        }
        regex_syntax::Error::Translate(error) => {
            let reason = match error.kind() {
                Translate::InvalidUtf8 => "模式可能匹配非法 UTF-8 字节",
                Translate::UnicodePropertyNotFound | Translate::UnicodePropertyValueNotFound => {
                    "未知的 Unicode 属性"
                }
                _ => "表达式无效",
            };
            (error.span().start, reason)
        }
        _ => return io::Error::new(io::ErrorKind::InvalidInput, "正则表达式无效"),
    };
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!(
            "正则表达式第 {} 行第 {} 列有误（{reason}）",
            position.line, position.column
        ),
    )
}

/// 任一消费节点可读 LF 时不能按换行分割。零宽断言仍从窗口的两端取得真实上下文。
fn consumes_newline(hir: &Hir) -> bool {
    match hir.kind() {
        HirKind::Literal(literal) => literal.0.contains(&b'\n'),
        HirKind::Class(Class::Unicode(class)) => {
            class.iter().any(|r| (r.start()..=r.end()).contains(&'\n'))
        }
        HirKind::Class(Class::Bytes(class)) => {
            class.iter().any(|r| (r.start()..=r.end()).contains(&b'\n'))
        }
        kind => kind.subs().iter().any(consumes_newline),
    }
}

struct Window<'a> {
    document: &'a Document,
    bytes: Vec<u8>,
    base: u64,
    core_start: u64,
    core_end: u64,
    after_newline: Option<u64>,
    block: usize,
    ahead: usize,
    line_batches: bool,
    high_water: u64,
    last_check: Instant,
}

impl<'a> Window<'a> {
    fn new(document: &'a Document, block: usize, ahead: usize, line_batches: bool) -> Self {
        Self {
            document,
            bytes: Vec::new(),
            base: 0,
            core_start: u64::MAX,
            core_end: 0,
            after_newline: None,
            block,
            ahead,
            line_batches,
            high_water: 0,
            last_check: Instant::now(),
        }
    }

    /// 块两端各留一个完整码点的前后文，避免局部窗口边界冒充文档起止或单词边界。
    fn ensure(&mut self, at: u64, progress: &mut impl FnMut(u64) -> bool) -> io::Result<bool> {
        if self.core_start <= at
            && (at < self.core_end || self.core_end == self.document.len() && at == self.core_end)
        {
            return Ok(true);
        }
        if !self.report(at, progress)? {
            return Ok(false);
        }
        let next_base = at.saturating_sub(CONTEXT);
        self.core_start = at;
        self.core_end = self
            .document
            .len()
            .min(at.saturating_add(self.block as u64));
        let end = self
            .document
            .len()
            .min(self.core_end.saturating_add(self.ahead as u64 + CONTEXT));
        // 保留窗口重叠处的断言上下文和预读字节，使顺序全扫的磁盘读取首尾相接。
        let previous_end = self.base + self.bytes.len() as u64;
        let retained = if (self.base..previous_end).contains(&next_base) {
            let from = (next_base - self.base) as usize;
            let count = (previous_end.min(end) - next_base) as usize;
            self.bytes.copy_within(from..from + count, 0);
            count
        } else {
            0
        };
        self.base = next_base;
        self.bytes.resize((end - self.base) as usize, 0);
        self.document.read_exact(
            DocumentOffset(self.base + retained as u64),
            &mut self.bytes[retained..],
        )?;
        let left = (at - self.base) as usize;
        let right = (self.core_end - self.base) as usize;
        if self.line_batches {
            self.after_newline =
                memrchr(b'\n', &self.bytes[left..right]).map(|pos| at + pos as u64 + 1);
        }
        Ok(true)
    }

    /// 回读用于消除贪婪歧义时进度仍单调，检查文件状态的频率独立于命中密度。
    fn report(&mut self, at: u64, progress: &mut impl FnMut(u64) -> bool) -> io::Result<bool> {
        self.high_water = self.high_water.max(at);
        if !progress(self.high_water) {
            return Ok(false);
        }
        if self.last_check.elapsed() >= Duration::from_millis(100) {
            self.document.validate()?;
            self.last_check = Instant::now();
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    fn document(bytes: &[u8]) -> (NamedTempFile, Document) {
        let mut file = NamedTempFile::new().unwrap();
        file.write_all(bytes).unwrap();
        let doc = Document::open(file.path()).unwrap();
        (file, doc)
    }

    #[test]
    fn windows_preserve_source_bytes_across_forward_overlap_backward_seek_and_eof() {
        let source: Vec<u8> = (0..97).collect();
        let (_file, document) = document(&source);
        let mut window = Window::new(&document, 13, 11, false);
        for position in [0, 13, 26, 32, 49, 90, 12, 48, 96, 97] {
            assert!(window.ensure(position, &mut |_| true).unwrap());
            let start = window.base as usize;
            assert_eq!(window.bytes, source[start..start + window.bytes.len()]);
        }
    }

    #[test]
    fn windows_agree_with_contiguous_regex_for_anchors_context_greed_and_utf8() {
        let patterns = [
            r"^|$",
            r"(?-m)^|(?-m:$)",
            r"(?m)^",
            r"(?mR)$",
            r"\A|\z",
            r"\b",
            r"\B",
            r"(?mR)^.*$",
            r"(?i)ä|Σ|K",
            r".{0,5}",
            r"(?s)x?\s*.*?Z|Q",
            r"(?s)a.*b|a",
            r"(?s)ab|a.*b",
            r"(?s)a.*?|x",
            r"(?s).*Z",
            r"(?s).*?Z",
            r"(?:a|aa)*",
            r"(?:aa|a)*",
            r"\b\w+\b",
            r"(?:(?-u:\b)|\b)\w+",
            r"(?:a*?b+|.)+",
            r"(?m)^[^Z]*$",
            r"(?:X|\r\n)+",
            r"\A.*Z|\z",
            r"(?s)(?:.\s+)*Z",
        ];
        let mut bytes = "ä\nAAKabZabb\r\nΣ\u{301}Z😀aX\n\nZ".as_bytes().to_vec();
        bytes.extend_from_slice(b"\xff\x80abZ\r\n");
        let (_file, doc) = document(&bytes);
        for pattern in patterns {
            let options = SearchOptions {
                regex: true,
                case_sensitive: true,
            };
            let program = MatchProgram::compile(pattern, options).unwrap();
            let reference = Regex::builder()
                .syntax(
                    regex_automata::util::syntax::Config::new()
                        .multi_line(true)
                        .crlf(true),
                )
                .build(pattern)
                .unwrap();
            for block in [2, 7, 15] {
                for start in 0..=bytes.len() {
                    let expected = reference
                        .find_iter(Input::new(&bytes).range(start..))
                        .map(|m| m.start() as u64..m.end() as u64)
                        .collect::<Vec<_>>();
                    let mut actual = Vec::new();
                    program
                        .scan_blocks(
                            &doc,
                            start as u64,
                            block,
                            |_| true,
                            |hit| {
                                actual.push(hit);
                                true
                            },
                        )
                        .unwrap();
                    assert_eq!(
                        actual, expected,
                        "表达式 {pattern}，块 {block}，起点 {start}"
                    );
                }
            }
        }
    }

    #[test]
    fn literal_case_folding_and_regex_errors_are_explicit() {
        let (_file, doc) = document("Ä.x ä.X aXx".as_bytes());
        let search = MatchProgram::compile(
            "ä.x",
            SearchOptions {
                regex: false,
                case_sensitive: false,
            },
        )
        .unwrap();
        let mut hits = Vec::new();
        search
            .scan_blocks(
                &doc,
                0,
                3,
                |_| true,
                |hit| {
                    hits.push(hit);
                    true
                },
            )
            .unwrap();
        assert_eq!(hits, [0..4, 5..9]);
        assert!(
            MatchProgram::compile(
                "[",
                SearchOptions {
                    regex: true,
                    case_sensitive: true
                }
            )
            .is_err()
        );
    }

    #[test]
    fn large_invalid_query_reports_location_without_echoing_the_pattern() {
        let pattern = format!("({}][", "甲".repeat(2048));
        let error = MatchProgram::compile(
            &pattern,
            SearchOptions {
                regex: true,
                case_sensitive: true,
            },
        )
        .err()
        .unwrap()
        .to_string();
        assert!(error.contains("第 2051 列"));
        assert!(error.contains("字符组缺少 ]"));
        assert!(!error.contains('甲'));
    }

    #[test]
    fn forward_scan_resumes_line_batches_after_a_long_line() {
        let text = format!("{}\n{}", "x".repeat(81), "aa\n".repeat(80));
        let (_file, doc) = document(text.as_bytes());
        let program = MatchProgram::compile(
            "a+",
            SearchOptions {
                regex: true,
                case_sensitive: true,
            },
        )
        .unwrap();
        let mut offsets = Vec::new();
        let mut count = 0;
        program
            .scan_blocks(
                &doc,
                0,
                32,
                |at| {
                    offsets.push(at);
                    true
                },
                |_| {
                    count += 1;
                    true
                },
            )
            .unwrap();
        assert_eq!(count, 80);
        assert!(
            offsets.contains(&82),
            "长行之后应从下一条完整行继续批量搜索"
        );
        assert!(offsets.contains(&112), "普通日志记录应继续按块处理");
    }

    #[test]
    fn complex_unbounded_pattern_can_be_cancelled_inside_its_first_block() {
        let (_file, doc) = document(&vec![b'a'; BLOCK_BYTES + 1]);
        let program = MatchProgram::compile(
            "(?s).*Z",
            SearchOptions {
                regex: true,
                case_sensitive: true,
            },
        )
        .unwrap();
        let mut offsets = Vec::new();
        program
            .scan(
                &doc,
                0,
                |at| {
                    offsets.push(at);
                    at == 0
                },
                |_| panic!("取消后不应发布结果"),
            )
            .unwrap();
        assert_eq!(offsets.len(), 2);
        assert!((1..BLOCK_BYTES as u64).contains(&offsets[1]));
    }
}
