//! 匹配器始终返回正文的逻辑字节位置。已编译查询可在多个只读扫描之间共享。

mod stream;
mod window;

use window::Window;

use std::{io, ops::Range, sync::OnceLock};

use memchr::memmem::Finder;
use regex_automata::{
    Input,
    meta::Regex,
    nfa::thompson::{NFA, WhichCaptures},
};
use regex_syntax::hir::{Class, Hir, HirKind};

use super::SearchOptions;
use crate::{document::Document, encoding::TextEncoding};

pub(super) const BLOCK_BYTES: usize = 1024 * 1024;
const MAX_NFA_BYTES: usize = 4 * 1024 * 1024;

pub(super) enum MatchProgram {
    Literal {
        finder: Box<Finder<'static>>,
        gb_filter: Option<Box<Finder<'static>>>,
        contains_lf: bool,
        aligned_prefixes: OnceLock<Vec<u32>>,
    },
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
    pub(super) fn compile(
        encoding: TextEncoding,
        query: &str,
        options: SearchOptions,
    ) -> io::Result<Self> {
        if query.is_empty() || query.len() > super::MAX_QUERY_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Enter a search query between 1 byte and 1 MiB in UTF-8",
            ));
        }
        if !options.regex && options.case_sensitive {
            // GB 的尾字节可能是 ASCII，同一标量也可能有多种写法。用解码后的 UTF-8
            // 做字面量匹配，找不到源编码形式的查询自然得到零个命中。
            let mut needle = Vec::new();
            let gb_filter = if encoding.is_gb() {
                let filter = if encoding.try_encode_into(query, &mut needle).is_ok()
                    && query.chars().all(|ch| encoding.gb_unique_scalar(ch))
                {
                    Some(Box::new(Finder::new(&needle).into_owned()))
                } else {
                    // 别名和没有规范编码的查询仍按解码文本查找。
                    None
                };
                needle.clear();
                needle.extend_from_slice(query.as_bytes());
                filter
            } else {
                encoding.try_encode_into(query, &mut needle)?;
                None
            };
            return Ok(Self::Literal {
                finder: Box::new(Finder::new(&needle).into_owned()),
                gb_filter,
                contains_lf: query.contains('\n'),
                aligned_prefixes: OnceLock::new(),
            });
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
                    format!("Could not compile the search pattern: {error}"),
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
                            format!("Could not compile the streaming search pattern: {error}"),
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
            Self::Literal { contains_lf, .. } => !contains_lf,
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
                "Search start position is outside the document",
            ));
        }
        document.validate()?;
        let ahead = match self {
            Self::Literal { finder, .. } => finder.needle().len().saturating_sub(1),
            Self::Pattern(pattern) => pattern.max_width.unwrap_or(0),
        };
        let line_batches =
            matches!(self, Self::Pattern(p) if p.max_width.is_none() && !p.consumes_newline);
        let encoding = document.encoding();
        let decode =
            encoding.is_gb() || matches!(self, Self::Pattern(_)) && encoding != TextEncoding::Utf8;
        let mut window = Window::new(document, block, ahead, line_batches, decode);
        if let Self::Literal { gb_filter, .. } = self {
            window.gb_filter = gb_filter.as_deref();
        }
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
            if window.skipped {
                if eof {
                    break;
                }
                at = window.core_end;
                continue;
            }
            let stable_end = match self {
                Self::Literal { .. } => Some(window.core_end),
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
                let local = window.local_offset(at);
                let mut keep = true;
                let mut accept = |range: Range<usize>| {
                    let hit = window.source_offset(range.start)..window.source_offset(range.end);
                    if !eof && hit.start >= end {
                        return false;
                    }
                    at = at.max(hit.end);
                    keep = emit(hit);
                    keep
                };
                match self {
                    Self::Literal {
                        finder,
                        aligned_prefixes,
                        ..
                    } => {
                        for pos in finder.find_iter(&window.bytes[local..]) {
                            let begin = local + pos;
                            if encoding.unit_bytes() == 2
                                && !window.source_offset(begin).is_multiple_of(2)
                            {
                                // 长查询在另一字节相位可有大量重叠假候选。自下一个对齐
                                // 码元起改用线性匹配，同一块内不会重复验证长前缀。
                                visit_aligned_literals(
                                    finder.needle().as_chunks::<2>().0,
                                    aligned_prefixes,
                                    &window.bytes,
                                    begin + 1,
                                    &mut accept,
                                );
                                break;
                            }
                            if !accept(begin..begin + finder.needle().len()) {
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

/// 遇到首个未对齐假候选后在原码元上继续 KMP，支持与假候选重叠的真实匹配。
fn visit_aligned_literals(
    needle: &[[u8; 2]],
    table: &OnceLock<Vec<u32>>,
    bytes: &[u8],
    start: usize,
    mut visit: impl FnMut(Range<usize>) -> bool,
) {
    let prefixes = table.get_or_init(|| super::prefix_lengths(needle));
    let mut matched = 0;
    for (i, unit) in bytes[start..].as_chunks::<2>().0.iter().enumerate() {
        while matched > 0 && needle[matched] != *unit {
            matched = prefixes[matched - 1] as usize;
        }
        if needle[matched] == *unit {
            matched += 1;
        }
        if matched == needle.len() {
            let end = start + (i + 1) * 2;
            if !visit(end - needle.len() * 2..end) {
                return;
            }
            matched = 0;
        }
    }
}

/// 仅返回表达式中的错误位置和原因，避免把整段用户输入复制进界面提示。
fn syntax_error(error: regex_syntax::Error) -> io::Error {
    let (position, reason) = match &error {
        regex_syntax::Error::Parse(error) => (error.span().start, error.kind().to_string()),
        regex_syntax::Error::Translate(error) => (error.span().start, error.kind().to_string()),
        _ => return io::Error::new(io::ErrorKind::InvalidInput, "Invalid regex"),
    };
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!(
            "Invalid regex at line {}, column {}: {reason}",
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
        let mut window = Window::new(&document, 13, 11, false, false);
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
            let program = MatchProgram::compile(TextEncoding::Utf8, pattern, options).unwrap();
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
    fn encoded_patterns_match_contiguous_utf8_at_every_source_position() {
        for encoding in [
            TextEncoding::Utf16Le,
            TextEncoding::Utf16Be,
            TextEncoding::Gbk,
            TextEncoding::Gb18030,
        ] {
            let mut file = NamedTempFile::new().unwrap();
            let mut body = Vec::new();
            let sample = if encoding == TextEncoding::Gbk {
                "甲A €Aa\r\nab长aZ\nZ\n甲单"
            } else {
                "甲😀 AÄſ\r\nab长aZ\nZ\n甲单"
            };
            encoding.try_encode_into(sample, &mut body).unwrap();
            if encoding.is_gb() {
                // “A” 和反斜杠均可藏在双字节尾部，欧元既可单字节也可双字节表示。
                body.extend_from_slice(b"\x81\x41\x81\x5c\x80\xa2\xe3");
            }
            let text = encoding.decode_strict(&body).unwrap();
            let mut boundary = vec![(0usize, 0u64)];
            for unit in encoding.units(&body) {
                let &(utf8, source) = boundary.last().unwrap();
                boundary.push((utf8 + unit.glyph.len_utf8(), source + unit.bytes as u64));
            }
            file.write_all(&body).unwrap();
            let doc = Document::open_with_encoding(file.path(), Some(encoding)).unwrap();
            for (query, regex, case_sensitive) in [
                ("A", false, true),
                ("\\", false, true),
                ("€", false, true),
                ("甲", false, true),
                ("s", false, false),
                ("😀 A", false, true),
                (r"^|$|\b", true, true),
                (r"\A|\z", true, true),
                ("(?s)a.*Z|a", true, true),
                ("(?:a*?b+|.)+", true, true),
                ("(?s)甲.*单", true, true),
                (r"\w+|😀", true, true),
                ("(?:Z|a)*", true, true),
                (r"(?mR)^.*$", true, true),
            ] {
                let program = MatchProgram::compile(
                    encoding,
                    query,
                    SearchOptions {
                        regex,
                        case_sensitive,
                    },
                )
                .unwrap();
                let pattern = if regex {
                    query.into()
                } else {
                    regex_syntax::escape(query)
                };
                let reference = Regex::builder()
                    .syntax(
                        regex_automata::util::syntax::Config::new()
                            .multi_line(true)
                            .crlf(true)
                            .case_insensitive(!case_sensitive),
                    )
                    .build(&pattern)
                    .unwrap();
                for block in [1, 5, 16] {
                    for start in 0..=doc.len() {
                        let utf8 = boundary.iter().find(|(_, raw)| *raw >= start).unwrap().0;
                        let convert =
                            |offset| boundary.iter().find(|(pos, _)| *pos == offset).unwrap().1;
                        let expected: Vec<_> = reference
                            .find_iter(Input::new(text.as_bytes()).range(utf8..))
                            .map(|hit| convert(hit.start())..convert(hit.end()))
                            .collect();
                        let mut actual = Vec::new();
                        program
                            .scan_blocks(
                                &doc,
                                start,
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
                            "编码 {encoding:?} 表达式 {query} 块 {block} 起点 {start}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn utf16_unaligned_literal_candidate_does_not_hide_next_hit() {
        // U+4141 在连续三个 A 字节中也有未对齐的候选。先命中未对齐候选时必须能继续找到正确码元。
        for encoding in [TextEncoding::Utf16Le, TextEncoding::Utf16Be] {
            let (_file, doc) = document(&[encoding.bom(), &[0x41, 0x41, 0x41, 0x41]].concat());
            let program = MatchProgram::compile(encoding, "䅁", SearchOptions::default()).unwrap();
            let mut hits = Vec::new();
            program
                .scan_blocks(
                    &doc,
                    1,
                    1,
                    |_| true,
                    |hit| {
                        hits.push(hit);
                        true
                    },
                )
                .unwrap();
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0], 2..4);
        }
    }

    #[test]
    fn utf16_regex_does_not_match_malformed_units_as_an_encoded_replacement() {
        for encoding in [TextEncoding::Utf16Le, TextEncoding::Utf16Be] {
            let unit = |word: u16| {
                if encoding == TextEncoding::Utf16Le {
                    word.to_le_bytes()
                } else {
                    word.to_be_bytes()
                }
            };
            let mut bytes = encoding.bom().to_vec();
            bytes.extend([65, 0xd801, 0xfffd, 0xdc00].into_iter().flat_map(unit));
            bytes.push(0x0a);
            let (_file, doc) = document(&bytes);
            for (query, expected) in [("�|A", vec![0..2, 4..6]), (r"^|\z", vec![0..0, 9..9])] {
                let program = MatchProgram::compile(
                    encoding,
                    query,
                    SearchOptions {
                        regex: true,
                        case_sensitive: true,
                    },
                )
                .unwrap();
                let mut hits = Vec::new();
                program
                    .scan_blocks(
                        &doc,
                        0,
                        2,
                        |_| true,
                        |hit| {
                            hits.push(hit);
                            true
                        },
                    )
                    .unwrap();
                assert_eq!(hits, expected);
            }
        }
    }

    #[test]
    fn gb18030_regex_distinguishes_damaged_source_from_an_encoded_replacement() {
        let mut raw = Vec::new();
        TextEncoding::Gb18030
            .try_encode_into("�", &mut raw)
            .unwrap();
        let valid_end = raw.len() as u64;
        // 非法四字节前缀允许后续数字回到输入流，末尾截断则作为单个非法序列。
        raw.extend_from_slice(b"\x812\x81!\n\x813");
        let mut file = NamedTempFile::new().unwrap();
        file.write_all(&raw).unwrap();
        let doc = Document::open_with_encoding(file.path(), Some(TextEncoding::Gb18030)).unwrap();
        let pattern = MatchProgram::compile(
            TextEncoding::Gb18030,
            "�|[0-9]|!",
            SearchOptions {
                regex: true,
                case_sensitive: true,
            },
        )
        .unwrap();
        let expected = [
            0..valid_end,
            valid_end + 1..valid_end + 2,
            valid_end + 3..valid_end + 4,
        ];
        for block in 1..=5 {
            let mut hits = Vec::new();
            pattern
                .scan_blocks(
                    &doc,
                    0,
                    block,
                    |_| true,
                    |hit| {
                        hits.push(hit);
                        true
                    },
                )
                .unwrap();
            assert_eq!(hits, expected);
        }
    }

    #[test]
    fn literal_case_folding_and_regex_errors_are_explicit() {
        let (_file, doc) = document("Ä.x ä.X aXx".as_bytes());
        let search = MatchProgram::compile(
            TextEncoding::Utf8,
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
                TextEncoding::Utf8,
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
            TextEncoding::Utf8,
            &pattern,
            SearchOptions {
                regex: true,
                case_sensitive: true,
            },
        )
        .err()
        .unwrap()
        .to_string();
        assert!(error.contains("line 1, column 2051"));
        assert!(error.contains("unclosed character class"));
        assert!(!error.contains('甲'));
    }

    #[test]
    fn forward_scan_resumes_line_batches_after_a_long_line() {
        let text = format!("{}\n{}", "x".repeat(81), "aa\n".repeat(80));
        let (_file, doc) = document(text.as_bytes());
        let program = MatchProgram::compile(
            TextEncoding::Utf8,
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
            TextEncoding::Utf8,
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
