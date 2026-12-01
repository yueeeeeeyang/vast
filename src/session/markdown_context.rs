//! 分页预览只保留块语法检查点、已排除定义的区间和当前页需要的引用。

mod hidden_html;
pub use hidden_html::visible_html;
use hidden_html::{HiddenHtml, HiddenRanges};

use pulldown_cmark::{BrokenLink, CodeBlockKind, Event, Options, Parser, Tag};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, VecDeque},
    io,
    ops::Range,
    sync::{Arc, Mutex},
};

const CHECKPOINT_LIMIT: usize = 128;
const RECENT_LIMIT: usize = 8;
const DEFINITION_BUDGET: usize = 512 * 1024;

/// 页首沿用未闭合的代码围栏或表头，保留代码语言、容器前缀和表格列对齐。
#[derive(Clone, Default)]
pub(super) struct MarkdownBlockState {
    opening: Option<Arc<str>>,
    table: Option<Arc<str>>,
    possible_header: Option<Arc<str>>,
    hidden: Option<HiddenHtml>,
    mid_line: bool,
}

impl MarkdownBlockState {
    /// 仅在独立解析此页会丢失原行或代码块语义时构造带上下文的输入。
    pub(super) fn decorate<'a>(&self, page: &'a str) -> Cow<'a, str> {
        if let Some(mut hidden) = self.hidden {
            let rest = hidden.consume(page).map_or("", |end| &page[end..]);
            return Cow::Owned(visible_html(rest).into_owned());
        }
        let blocks = self.with_previous_block(page);
        match visible_html(&blocks) {
            Cow::Borrowed(_) => blocks,
            Cow::Owned(visible) => Cow::Owned(visible),
        }
    }

    fn with_previous_block<'a>(&self, page: &'a str) -> Cow<'a, str> {
        let first = page.trim_start_matches([' ', '\t']);
        let protect =
            self.mid_line && first.starts_with(['#', '>', '`', '~', '[', '-', '*', '+', '=']);
        let table = self.table_prefix(page);
        if self.opening.is_none() && table.is_none() && !protect {
            return Cow::Borrowed(page);
        }
        let mut result = String::new();
        if let Some(opening) = &self.opening {
            result.push_str(opening);
            result.push('\n');
        } else if let Some(header) = table {
            result.push_str(header);
            result.push('\n');
        }
        // 跨页拆开的超长物理行，其后半段开头的标点不能成为新的块标记。
        if protect {
            result.push('\u{200b}');
        }
        result.push_str(page);
        Cow::Owned(result)
    }

    /// GFM 允许普通单元格不带竖线。用真实解析器确认首行仍是表格正文，避免在下一节重复表头。
    fn table_prefix(&self, page: &str) -> Option<&str> {
        if self.table.is_none() && self.possible_header.is_none() {
            return None;
        }
        let first = page.split(['\r', '\n']).next()?;
        if first.trim().is_empty() {
            return None;
        }
        if let Some(header) = &self.table {
            let probe = format!("{header}\n{first}\n");
            return Parser::new_ext(&probe, Options::ENABLE_TABLES)
                .any(|event| matches!(event, Event::Start(Tag::TableRow)))
                .then_some(header);
        }
        let header = self.possible_header.as_deref()?;
        if first.contains('-')
            && first
                .bytes()
                .all(|b| matches!(b, b'|' | b':' | b'-' | b' ' | b'\t' | b'>'))
        {
            let probe = format!("{header}\n{first}\n");
            return Parser::new_ext(&probe, Options::ENABLE_TABLES)
                .any(|event| matches!(event, Event::Start(Tag::Table(_))))
                .then_some(header);
        }
        None
    }

    /// 用 CommonMark 识别延伸至页尾的围栏和表格，保持后续页与原文的块类型一致。
    pub(super) fn advance(&mut self, page: &str) {
        if page.is_empty() {
            return;
        }
        let page = if let Some(hidden) = &mut self.hidden {
            let Some(end) = hidden.consume(page) else {
                return;
            };
            self.hidden = None;
            self.mid_line = false;
            &page[end..]
        } else {
            page
        };
        let blocks = self.with_previous_block(page);
        let regions = HiddenRanges::scan(&blocks);
        self.hidden = regions.pending;
        if self.hidden.is_some() {
            self.opening = None;
            self.table = None;
            self.possible_header = None;
            self.mid_line = false;
            return;
        }
        let contained = self
            .opening
            .as_ref()
            .is_some_and(|line| !line.trim_start().starts_with(['`', '~']));
        if contained
            || self.table.is_some()
            || self.possible_header.is_some()
            || page.contains("```")
            || page.contains("~~~")
            || page.contains('|') && page.contains('-')
        {
            let decorated = regions.visible(&blocks);
            (self.opening, self.table) = trailing_blocks(&decorated);
        }
        let line_end = page
            .strip_suffix("\r\n")
            .or_else(|| page.strip_suffix(['\r', '\n']));
        self.possible_header = line_end
            .filter(|_| self.opening.is_none() && self.table.is_none())
            .and_then(|part| part.rsplit(['\r', '\n']).next())
            .filter(|line| line.contains('|'))
            .map(Arc::from);
        self.mid_line = !page.ends_with(['\r', '\n']);
    }
}

fn trailing_blocks(text: &str) -> (Option<Arc<str>>, Option<Arc<str>>) {
    // pulldown 将真实闭合行的换行留在代码块范围外，隐式文件尾才会占到末字节。
    let terminated = if text.ends_with(['\r', '\n']) {
        Cow::Borrowed(text)
    } else {
        Cow::Owned(format!("{text}\n"))
    };
    let options = Options::ENABLE_FOOTNOTES | Options::ENABLE_TABLES;
    for (event, span) in Parser::new_ext(&terminated, options).into_offset_iter() {
        if span.end != terminated.len() {
            continue;
        }
        let Event::Start(tag) = event else { continue };
        if !matches!(
            tag,
            Tag::CodeBlock(CodeBlockKind::Fenced(_)) | Tag::Table(_)
        ) {
            continue;
        }
        let line_start = terminated[..span.start]
            .rfind(['\r', '\n'])
            .map_or(0, |n| n + 1);
        let block = &terminated[line_start..];
        let first_end = block.find(['\r', '\n']).unwrap_or(block.len());
        if matches!(tag, Tag::Table(_)) {
            let rest = block[first_end..]
                .strip_prefix("\r\n")
                .or_else(|| block[first_end..].strip_prefix(['\r', '\n']))
                .unwrap_or_default();
            let delimiter = rest.split(['\r', '\n']).next().unwrap_or_default();
            return (
                None,
                Some(Arc::from(format!("{}\n{delimiter}", &block[..first_end]))),
            );
        }
        return (Some(Arc::from(&block[..first_end])), None);
    }
    (None, None)
}

/// 检查点按页号指数稀疏，另存最近数页使正常翻页无需重新遍历前缀。
pub(super) struct MarkdownCheckpoints {
    stride: u64,
    sparse: BTreeMap<u64, MarkdownBlockState>,
    recent: VecDeque<(u64, MarkdownBlockState)>,
    no_definitions: VecDeque<(Range<u64>, MarkdownBlockState)>,
}

impl Default for MarkdownCheckpoints {
    fn default() -> Self {
        Self {
            stride: 1,
            sparse: BTreeMap::new(),
            recent: VecDeque::new(),
            no_definitions: VecDeque::new(),
        }
    }
}

impl MarkdownCheckpoints {
    fn before(&self, page: u64) -> (u64, MarkdownBlockState) {
        let sparse = self.sparse.range(..=page).next_back().map(|(&n, s)| (n, s));
        self.recent
            .iter()
            .filter(|(n, _)| *n <= page)
            .map(|(n, s)| (*n, s))
            .chain(sparse)
            .max_by_key(|(n, _)| *n)
            .map(|(n, s)| (n, s.clone()))
            .unwrap_or_default()
    }

    /// 连续不含定义标记的页可以整体跳过，避免下一屏的引用再从磁盘重读同一段原文。
    fn skip_non_definitions(&self, page: u64) -> Option<(u64, MarkdownBlockState)> {
        self.no_definitions
            .iter()
            .rev()
            .find(|(range, _)| range.contains(&page))
            .map(|(range, state)| (range.end, state.clone()))
    }

    fn record(&mut self, page: u64, state: &MarkdownBlockState, text: &str) {
        if !text.contains("]:") {
            let start = page - 1;
            if let Some((range, after)) = self
                .no_definitions
                .iter_mut()
                .rev()
                .find(|(range, _)| range.end == start)
            {
                range.end = page;
                *after = state.clone();
            } else if !self
                .no_definitions
                .iter()
                .any(|(range, _)| range.contains(&start))
            {
                if self.no_definitions.len() == CHECKPOINT_LIMIT {
                    self.no_definitions.pop_front();
                }
                self.no_definitions.push_back((start..page, state.clone()));
            }
        }
        if page.is_multiple_of(self.stride) {
            self.sparse.insert(page, state.clone());
            if self.sparse.len() > CHECKPOINT_LIMIT {
                self.stride *= 2;
                self.sparse.retain(|&n, _| n.is_multiple_of(self.stride));
            }
        }
        if self.recent.back().is_none_or(|(n, _)| *n != page) {
            if self.recent.len() == RECENT_LIMIT {
                self.recent.pop_front();
            }
            self.recent.push_back((page, state.clone()));
        }
    }
}

pub(super) struct MarkdownContext {
    page: u64,
}

impl MarkdownContext {
    /// 没有跨页标记的首页可以一次交付，其他页用上一页的块状态解释开头。
    pub(super) fn new(page: u64, text: &str) -> Option<Self> {
        (page != 0 || text.contains(['[', '`', '~'])).then_some(Self { page })
    }

    /// 首次局部排版后调用。确认目标页的块上下文，只为实际出现的引用符号寻找定义。
    pub(super) fn resolve(
        self,
        page_text: String,
        keep_going: &mut impl FnMut() -> bool,
        mut read_page: impl FnMut(u64) -> io::Result<String>,
        page_count: u64,
        checkpoints: &Mutex<MarkdownCheckpoints>,
    ) -> io::Result<Option<String>> {
        let state = self.entering_state(keep_going, &mut read_page, checkpoints)?;
        let visible = state.decorate(&page_text);
        let mut after = state.clone();
        after.advance(&page_text);
        checkpoints.lock().expect("Markdown 检查点锁未中毒").record(
            self.page + 1,
            &after,
            &page_text,
        );
        let mut requests = References::from_page(&visible, self.page != 0);
        let mut definitions = String::new();
        if !requests.complete() {
            let mut state = MarkdownBlockState::default();
            let mut page = 0;
            let mut prefetched = None;
            while page < page_count {
                check_cancelled(keep_going)?;
                if let Some((end, after)) = checkpoints
                    .lock()
                    .expect("Markdown 检查点锁未中毒")
                    .skip_non_definitions(page)
                {
                    (page, state) = (end, after);
                    continue;
                }
                let raw = if page == self.page {
                    Cow::Borrowed(page_text.as_str())
                } else if let Some((number, text)) = prefetched.take()
                    && number == page
                {
                    Cow::Owned(text)
                } else {
                    Cow::Owned(read_page(page)?)
                };
                if raw.contains("]:") {
                    let mut corrected = state.decorate(&raw);
                    let source_end = corrected.len();
                    // 引用目的地或标题可以另起一行；只在页尾可能有定义时借下一页作解析前看。
                    if page + 1 < page_count && definition_may_continue(&raw) {
                        let next = if page + 1 == self.page {
                            &page_text
                        } else {
                            &prefetched.insert((page + 1, read_page(page + 1)?)).1
                        };
                        corrected.to_mut().push_str(next);
                    }
                    requests.collect(
                        &corrected,
                        source_end,
                        page == self.page,
                        &mut definitions,
                    )?;
                }
                state.advance(&raw);
                checkpoints
                    .lock()
                    .expect("Markdown 检查点锁未中毒")
                    .record(page + 1, &state, &raw);
                page += 1;
                if requests.complete() {
                    break;
                }
            }
        }
        let footnote_links = requests.footnote_links();
        if definitions.is_empty()
            && footnote_links.is_empty()
            && matches!(visible, Cow::Borrowed(_))
        {
            return Ok(None);
        }
        let mut result = definitions;
        let mut start = 0;
        for (span, label) in footnote_links {
            result.push_str(&visible[start..span.start]);
            result.push_str(&footnote_link(&label));
            start = span.end;
        }
        result.push_str(&visible[start..]);
        Ok(Some(result))
    }

    fn entering_state(
        &self,
        keep_going: &mut impl FnMut() -> bool,
        read_page: &mut impl FnMut(u64) -> io::Result<String>,
        checkpoints: &Mutex<MarkdownCheckpoints>,
    ) -> io::Result<MarkdownBlockState> {
        let (mut page, mut state) = checkpoints
            .lock()
            .expect("Markdown 检查点锁未中毒")
            .before(self.page);
        while page < self.page {
            check_cancelled(keep_going)?;
            // 邻页任务可能刚推进到更近的检查点，直接复用其结果。
            let (known, advanced) = checkpoints
                .lock()
                .expect("Markdown 检查点锁未中毒")
                .before(self.page);
            if known > page {
                (page, state) = (known, advanced);
            } else {
                let text = read_page(page)?;
                state.advance(&text);
                page += 1;
                checkpoints
                    .lock()
                    .expect("Markdown 检查点锁未中毒")
                    .record(page, &state, &text);
            }
        }
        Ok(state)
    }
}

fn definition_may_continue(text: &str) -> bool {
    let last = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix(['\r', '\n']))
        .unwrap_or(text);
    if last.ends_with(['\r', '\n']) {
        return false;
    }
    let mut lines = last.lines().rev();
    let line = lines.next().unwrap_or_default().trim();
    if line.is_empty() || line.starts_with("[^") {
        return false;
    }
    line.contains("]:") || lines.next().is_some_and(|previous| previous.contains("]:"))
}

fn check_cancelled(keep_going: &mut impl FnMut() -> bool) -> io::Result<()> {
    if keep_going() {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "已取消跨页 Markdown 解析",
        ))
    }
}

#[derive(Default)]
struct References {
    labels: BTreeSet<String>,
    notes: BTreeSet<String>,
    note_spans: Vec<(Range<usize>, String)>,
    found_notes: BTreeSet<String>,
}

impl References {
    fn from_page(text: &str, earlier_definitions: bool) -> Self {
        let mut requests = Self::default();
        if !text.contains('[') {
            return requests;
        }
        let mut broken = BTreeSet::new();
        let parser = Parser::new_with_broken_link_callback(
            text,
            Options::ENABLE_FOOTNOTES,
            Some(|link: BrokenLink<'_>| {
                broken.insert(link.reference.into_string());
                None
            }),
        );
        let mut local_notes = BTreeSet::new();
        for event in parser {
            match event {
                Event::Start(Tag::Link { id, .. } | Tag::Image { id, .. })
                    if earlier_definitions && !id.is_empty() =>
                {
                    requests.labels.insert(id.into_string());
                }
                Event::FootnoteReference(name) => {
                    local_notes.insert(name.to_lowercase());
                }
                _ => {}
            }
        }
        requests.labels.extend(broken);
        // 旧式脚注扫描器也识别尚未定义的标记，只有文档中找到真实定义后才将它变为链接。
        if text.contains("[^") {
            for (event, span) in
                Parser::new_ext(text, Options::ENABLE_OLD_FOOTNOTES).into_offset_iter()
            {
                if let Event::FootnoteReference(label) = event {
                    let key = label.to_lowercase();
                    if !local_notes.contains(&key) {
                        requests.notes.insert(key);
                        requests.note_spans.push((span, label.into_string()));
                    }
                }
            }
        }
        requests
    }

    fn collect(
        &mut self,
        text: &str,
        source_end: usize,
        local: bool,
        definitions: &mut String,
    ) -> io::Result<()> {
        let parser = Parser::new_ext(text, Options::ENABLE_FOOTNOTES);
        let refs = parser.reference_definitions();
        let mut resolved = Vec::new();
        for label in &self.labels {
            if let Some(def) = refs.get(label)
                && def.span.start < source_end
            {
                if !local || def.span.end > source_end {
                    let definition = &text[def.span.clone()];
                    if definitions.len() + definition.len() + 2 > DEFINITION_BUDGET {
                        return Err(io::Error::other(
                            "当前 Markdown 页引用的定义超过 512 KiB 预览预算",
                        ));
                    }
                    definitions.push_str(definition);
                    definitions.push_str("\n\n");
                }
                resolved.push(label.clone());
            }
        }
        for label in resolved {
            self.labels.remove(&label);
        }
        if !self.notes.is_empty() {
            for (event, span) in parser.into_offset_iter() {
                if let Event::Start(Tag::FootnoteDefinition(label)) = event
                    && span.start < source_end
                {
                    let key = label.to_lowercase();
                    if self.notes.remove(&key) {
                        self.found_notes.insert(key);
                    }
                }
            }
        }
        Ok(())
    }

    fn complete(&self) -> bool {
        self.labels.is_empty() && self.notes.is_empty()
    }

    fn footnote_links(self) -> Vec<(Range<usize>, String)> {
        self.note_spans
            .into_iter()
            .filter(|(_, label)| self.found_notes.contains(&label.to_lowercase()))
            .collect()
    }
}

/// 生成与文内脚注定义一致的锚点，Unicode 标签按 UTF-8 编码。
pub fn footnote_anchor(name: &str) -> String {
    let encoded: String =
        url::form_urlencoded::byte_serialize(name.to_lowercase().as_bytes()).collect();
    format!("fn-{encoded}")
}

/// 跨页脚注显示原标签，点击后仍跳到实际定义所在的页。
pub fn footnote_link(name: &str) -> String {
    let label = name
        .replace('&', "&amp;")
        .replace('\\', "\\\\")
        .replace('[', "\\[")
        .replace(']', "\\]");
    format!("[\\[{label}\\]](#{})", footnote_anchor(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn links(text: &str) -> Vec<String> {
        Parser::new(text)
            .filter_map(|event| match event {
                Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. }) => {
                    Some(dest_url.into_string())
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn references_and_footnotes_resolve_only_against_real_definitions() {
        let pages = [
            "查看 [说明][D] 和 [^尾]。 `[无关]`\n\n~~~md\n",
            "[d]: /ignored\n[^尾]: 假注释\n~~~\n\n",
            "[d]: </正确> \"标题\"\n\n[^尾]: 真注释\n",
            "[D]: /后来\n",
        ];
        let mut requested = vec![];
        let corrected = MarkdownContext::new(0, pages[0])
            .unwrap()
            .resolve(
                pages[0].into(),
                &mut || true,
                |i| {
                    requested.push(i);
                    Ok(pages[i as usize].into())
                },
                pages.len() as u64,
                &Mutex::default(),
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            links(&corrected),
            ["/正确", &format!("#{}", footnote_anchor("尾"))]
        );
        assert_eq!(requested, [1, 2]);
        assert!(!corrected.contains("真注释"));
    }

    #[test]
    fn page_inherits_fence_until_matching_close_and_uses_checkpoints() {
        let pages = [
            "before\n\n~~~~rust\n",
            "# code\n~~~\n",
            "still code\n~~~~\n# 真标题\n",
            "final\n",
        ];
        let cache = Mutex::default();
        let mut reads = vec![];
        for page in [1, 2] {
            let rendered = MarkdownContext::new(page, pages[page as usize])
                .unwrap()
                .resolve(
                    pages[page as usize].into(),
                    &mut || true,
                    |i| {
                        reads.push(i);
                        Ok(pages[i as usize].into())
                    },
                    4,
                    &cache,
                )
                .unwrap()
                .unwrap();
            let headings = Parser::new(&rendered)
                .filter(|e| matches!(e, Event::Start(Tag::Heading { .. })))
                .count();
            assert_eq!(headings, usize::from(page == 2));
        }
        assert_eq!(reads, [0]);
        assert!(cache.lock().unwrap().before(3).1.opening.is_none());
    }

    #[test]
    fn false_markers_and_unterminated_fragment_do_not_start_fences() {
        let mut state = MarkdownBlockState::default();
        state.advance("正文 ```code```\n\n    ~~~\n\n<!--\n```\n-->\n");
        assert!(state.opening.is_none());
        state.advance("no line end");
        state.advance("```\n");
        assert!(state.opening.is_none());
        state.advance("  ~~~lang\r\n");
        assert_eq!(state.opening.as_deref(), Some("  ~~~lang"));
        state.advance(" > ~~~\r\n");
        assert!(state.opening.is_some());
        state.advance(" ~~~~ ");
        assert!(state.opening.is_none());
    }

    #[test]
    fn cross_page_definition_preserves_its_destination_and_multiline_title() {
        let pages = ["See [help].\n\n", "[HELP]:\n", "  /guide\n  \"使用说明\"\n"];
        let fixed = MarkdownContext::new(0, pages[0])
            .unwrap()
            .resolve(
                pages[0].into(),
                &mut || true,
                |p| Ok(pages[p as usize].into()),
                3,
                &Mutex::default(),
            )
            .unwrap()
            .unwrap();
        assert!(Parser::new(&fixed).any(|event|matches!(event,Event::Start(Tag::Link{dest_url,title,..}) if dest_url.as_ref()=="/guide" && title.as_ref()=="使用说明")));
    }

    #[test]
    fn table_pages_keep_the_header_alignment_and_stop_before_a_new_block() {
        use pulldown_cmark::Alignment;
        let pages = [
            "before\n\nName | Value\r\n",
            ":--- | ---:\r\nfirst | one\r\n",
            "second | two\nthird | three\n",
            "# 下节\n\n普通段落\n",
        ];
        let mut state = MarkdownBlockState::default();
        for (index, page) in pages.iter().enumerate() {
            let decorated = state.decorate(page);
            let tables: Vec<_> = Parser::new_ext(&decorated, Options::ENABLE_TABLES)
                .filter_map(|event| match event {
                    Event::Start(Tag::Table(columns)) => Some(columns),
                    _ => None,
                })
                .collect();
            if matches!(index, 1 | 2) {
                assert_eq!(tables, [vec![Alignment::Left, Alignment::Right]]);
                assert_eq!(decorated.matches("Name | Value").count(), 1);
            } else {
                assert!(tables.is_empty());
                assert_eq!(decorated.as_ref(), *page);
            }
            state.advance(page);
        }
        assert!(state.table.is_none());
    }

    #[test]
    fn hidden_html_on_first_and_later_pages_never_becomes_a_link_or_heading() {
        for (open, end) in [
            ("<!--", "-->"),
            (r#"<ScRiPt data-test=">">"#, "</sCrIpT>"),
            ("<style media=screen>", "</STYLE >"),
        ] {
            for split in 0..end.len() {
                let head = format!("# Visible first\n\n{open}\n# Hidden first\n");
                let middle = format!(
                    "![hidden](hidden.png)\n\n# Hidden middle\n{}",
                    &end[..split]
                );
                let tail = format!("{}\n\n# Visible last\n", &end[split..]);
                let mut block = MarkdownBlockState::default();
                for (raw, expected) in [
                    (head.as_str(), vec!["Visible first"]),
                    (middle.as_str(), vec![]),
                    (tail.as_str(), vec!["Visible last"]),
                ] {
                    let visible = block.decorate(raw);
                    let events: Vec<_> = Parser::new(&visible).collect();
                    assert!(
                        !events
                            .iter()
                            .any(|event| matches!(event, Event::Start(Tag::Image { .. }))),
                        "{open} / {split}: {visible}"
                    );
                    let text: Vec<_> = events
                        .iter()
                        .filter_map(|event| match event {
                            Event::Text(t) => Some(t.as_ref()),
                            _ => None,
                        })
                        .collect();
                    assert_eq!(text, expected, "{open} / {split}: {visible}");
                    block.advance(raw);
                }
                assert!(block.hidden.is_none());
            }
        }
    }

    #[test]
    fn inline_comment_continues_into_next_page_without_hiding_visible_markdown_after_it() {
        let mut state = MarkdownBlockState::default();
        let first = "visible <!-- hidden ![x](test.png)";
        assert_eq!(state.decorate(first), "visible ");
        state.advance(first);
        assert!(state.hidden.is_some());
        let second = " ![not shown](test2.png) --> and **visible**.";
        assert_eq!(state.decorate(second), " and **visible**.");
        state.advance(second);
        assert!(state.hidden.is_none());
        let code = "literal `<!-- comment`";
        assert_eq!(state.decorate(code), code);
    }

    #[test]
    fn normal_html_and_code_literals_survive_hidden_markup_filtering() {
        let source = "<div title='literal <script> and <!-- in attributes'>before<em>value</em><!-- secret -->after</div>\n\n```html\n<!-- shown --> <script>literal</script>\n```\n\n`<style>literal`";
        let visible = visible_html(source);
        assert_eq!(visible, source.replace("<!-- secret -->", ""));
        let mut state = MarkdownBlockState::default();
        state.advance("~~~html\n");
        let code = "<!-- literal\n<script>\n";
        assert!(state.decorate(code).contains(code));
        state.advance(code);
        assert!(state.hidden.is_none());
        assert!(state.opening.is_some());
    }

    #[test]
    fn sparse_context_index_stays_bounded_and_search_cancels() {
        let checkpoints = Mutex::default();
        let context = MarkdownContext::new(40_000, "hi").unwrap();
        let mut remaining = 1000;
        let result = context.resolve(
            "hi".into(),
            &mut || {
                remaining -= 1;
                remaining > 0
            },
            |_| Ok("unchanged\n".into()),
            50_000,
            &checkpoints,
        );
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        let index = checkpoints.lock().unwrap();
        assert!(index.sparse.len() <= CHECKPOINT_LIMIT && index.recent.len() <= RECENT_LIMIT);
        assert_eq!(index.before(40_000).0, 999);
    }

    #[test]
    fn repeated_reference_search_skips_document_ranges_without_definitions() {
        let cache = Mutex::default();
        let pages = [
            "[first] [second]",
            "No definitions\n",
            "No definitions here either\n",
            "\n[first]: /first\n[second]: /second\n",
        ];
        for (i, expected) in [[1, 2, 3].as_slice(), [3].as_slice()]
            .into_iter()
            .enumerate()
        {
            let mut read = Vec::new();
            let fixed = MarkdownContext::new(0, pages[0])
                .unwrap()
                .resolve(
                    pages[0].into(),
                    &mut || true,
                    |n| {
                        read.push(n);
                        Ok(pages[n as usize].into())
                    },
                    4,
                    &cache,
                )
                .unwrap()
                .unwrap();
            assert_eq!(links(&fixed), ["/first", "/second"]);
            assert_eq!(read, expected, "第 {i} 遍");
        }
    }

    #[test]
    fn first_definition_in_document_wins_even_if_local_page_defines_again() {
        let pages = ["[ref]: /first\n", "[ref] and [ref]\n\n[REF]: /second\n"];
        let fixed = MarkdownContext::new(1, pages[1])
            .unwrap()
            .resolve(
                pages[1].into(),
                &mut || true,
                |p| Ok(pages[p as usize].into()),
                2,
                &Mutex::default(),
            )
            .unwrap()
            .unwrap();
        assert_eq!(links(&fixed), ["/first", "/first"]);
    }
}
