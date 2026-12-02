//! 保留源文本范围，用整篇 CommonMark 解析得到的定义补齐分页后的引用。

use super::images::{ImageUris, image_uri};
use std::{borrow::Cow, collections::HashMap, io, ops::Range, path::Path, sync::Arc};

use htmd::HtmlToMarkdown;
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd, html};
use url::Url;

const PAGE_BYTES: usize = 8 * 1024;

fn options() -> Options {
    Options::ENABLE_TABLES
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_DEFINITION_LIST
}

#[derive(Default)]
pub(in crate::ui::markdown) struct PreparedDocument {
    pub(super) text: String,
    pub(super) sections: Vec<Section>,
    pub(super) base: Option<Url>,
    pub(super) image_uris: Arc<ImageUris>,
    anchors: HashMap<String, usize>,
}

pub(super) struct Section {
    pub(super) range: Range<usize>,
    pub(super) markdown: Option<String>,
    lines: usize,
}

impl PreparedDocument {
    /// HTML 先按 CommonMark 识别，再交给 HTML5 解析器。代码中的尖括号保留为字面量。
    pub(in crate::ui::markdown) fn new(source: String, path: Option<&Path>) -> io::Result<Self> {
        Self::with_anchors(source, path, |_, _| {})
    }

    /// 分页查找与显示共用同一套 HTML 转换和标题命名规则，回调按原文顺序给出基本名称和页内名称。
    pub(super) fn with_anchors(
        source: String,
        path: Option<&Path>,
        found: impl FnMut(&str, &str),
    ) -> io::Result<Self> {
        #[cfg(test)]
        let _measurement = super::benchmark::measure_preparation(source.len());
        let mut doc = Self {
            base: path.and_then(|path| Url::from_file_path(path).ok()),
            ..Self::default()
        };
        let source = match vast::markdown_visible_html(&source) {
            Cow::Owned(visible) => visible,
            Cow::Borrowed(_) => source,
        };
        let text = match render_embedded_html(&source)? {
            Cow::Owned(converted) => converted,
            Cow::Borrowed(_) => source,
        };
        let text = match resolve_images(&text, doc.base.as_ref()) {
            Cow::Owned(resolved) => resolved,
            Cow::Borrowed(_) => text,
        };
        doc.index(&text, found);
        doc.text = text;
        Ok(doc)
    }

    /// 未测量的页先按文字规模估高，进入视口后使用实测值；窗口宽度变化时重新估量。
    pub(super) fn estimated_tops(&self, width: f32, line_height: f32) -> Vec<f32> {
        let columns = (width / (line_height * 0.5)).max(1.0) as usize;
        let mut tops = Vec::with_capacity(self.sections.len() + 1);
        let mut y = 0.0;
        tops.push(y);
        for section in &self.sections {
            let rows = section.lines.max(section.range.len().div_ceil(columns));
            y += rows.max(1) as f32 * line_height;
            tops.push(y);
        }
        tops
    }

    pub(super) fn anchor_section(&self, fragment: &str) -> Option<usize> {
        if fragment.is_empty() {
            return Some(0);
        }
        self.anchors.get(fragment).copied()
    }

    fn index(&mut self, text: &str, mut found: impl FnMut(&str, &str)) {
        let mut events = Parser::new_ext(text, options()).into_offset_iter();
        let mut referenced = Vec::new();
        let mut start = 0;
        let mut depth = 0usize;
        let mut heading = None;
        let mut footnote_links = Vec::new();
        let mut repeated_headings = HashMap::new();
        while let Some((event, span)) = events.next() {
            if depth == 0
                && span.start > start
                && (span.start - start >= PAGE_BYTES
                    || matches!(
                        event,
                        Event::Start(Tag::Heading { .. } | Tag::FootnoteDefinition(_))
                    ))
            {
                self.add_section(
                    text,
                    start..span.start,
                    &mut referenced,
                    &mut footnote_links,
                );
                start = span.start;
            }
            match event {
                Event::Start(tag) => {
                    if let Tag::Image { dest_url, .. } = &tag {
                        Arc::make_mut(&mut self.image_uris).insert(image_uri(dest_url));
                    }
                    if depth == 0 && matches!(tag, Tag::Heading { .. }) {
                        heading = Some(String::new());
                    }
                    if let Tag::FootnoteDefinition(name) = &tag {
                        let anchor = vast::markdown_footnote_anchor(name);
                        found(&anchor, &anchor);
                        self.anchors.insert(anchor, self.sections.len());
                    }
                    if let Tag::Link { id, .. } | Tag::Image { id, .. } = tag
                        && !id.is_empty()
                        && let Some(def) = events.reference_definitions().get(&id)
                    {
                        referenced.push(def.span.clone());
                    }
                    depth += 1;
                }
                Event::End(tag) => {
                    depth -= 1;
                    if matches!(tag, TagEnd::Heading(_))
                        && let Some(title) = heading.take()
                    {
                        let slug: String = title
                            .to_lowercase()
                            .chars()
                            .filter_map(|ch| {
                                if ch == ' ' {
                                    Some('-')
                                } else {
                                    (ch.is_alphanumeric() || matches!(ch, '-' | '_')).then_some(ch)
                                }
                            })
                            .collect();
                        let mut name = slug.clone();
                        let duplicate = repeated_headings.entry(slug.clone()).or_insert(0usize);
                        while self.anchors.contains_key(&name) {
                            *duplicate += 1;
                            name = format!("{slug}-{duplicate}");
                        }
                        found(&slug, &name);
                        if let Some(base) = self.base.as_ref() {
                            let mut encoded = base.clone();
                            encoded.set_fragment(Some(&name));
                            if let Some(encoded) = encoded.fragment() {
                                self.anchors.insert(encoded.to_owned(), self.sections.len());
                            }
                        }
                        self.anchors.insert(name, self.sections.len());
                    }
                }
                Event::FootnoteReference(name) => {
                    // 脚注定义可能在另一页；把全文已经解析成功的引用转为指向定义页的链接。
                    footnote_links.push((span, vast::markdown_footnote_link(&name)));
                }
                Event::Code(value) | Event::Text(value) if heading.is_some() => {
                    if let Some(title) = &mut heading {
                        title.push_str(&value);
                    }
                }
                _ => {}
            }
        }
        self.add_section(
            text,
            start..text.len(),
            &mut referenced,
            &mut footnote_links,
        );
    }

    fn add_section(
        &mut self,
        text: &str,
        range: Range<usize>,
        references: &mut Vec<Range<usize>>,
        footnotes: &mut Vec<(Range<usize>, String)>,
    ) {
        let raw = &text[range.clone()];
        references.retain(|span| span.start < range.start || span.end > range.end);
        let markdown = if references.is_empty() && footnotes.is_empty() {
            None
        } else {
            references.sort_unstable_by_key(|span| span.start);
            references.dedup();
            let replacements = footnotes
                .drain(..)
                .map(|(span, label)| (span.start - range.start..span.end - range.start, label))
                .collect();
            let mut with_definitions = apply_replacements(raw, replacements).into_owned();
            for definition in references.drain(..) {
                with_definitions.push_str("\n\n");
                with_definitions.push_str(&text[definition]);
            }
            Some(with_definitions)
        };
        if !raw.trim().is_empty() {
            self.sections.push(Section {
                range,
                markdown,
                lines: raw.lines().count(),
            });
        }
    }
}

fn escape_label(label: &str) -> String {
    label
        .replace('&', "&amp;")
        .replace('\\', "\\\\")
        .replace('[', "\\[")
        .replace(']', "\\]")
}

fn render_embedded_html(source: &str) -> io::Result<Cow<'_, str>> {
    if !source.contains('<') {
        return Ok(Cow::Borrowed(source));
    }
    let mut converter = None;
    let mut replacements = Vec::new();
    let mut block = Vec::new();
    let mut depth = 0usize;
    let mut start = 0;
    let mut has_html = false;
    for (event, span) in Parser::new_ext(source, options()).into_offset_iter() {
        if depth == 0 {
            start = span.start;
        }
        match event {
            Event::Start(_) => depth += 1,
            Event::End(_) => depth -= 1,
            Event::InlineHtml(_) | Event::Html(_) => has_html = true,
            _ => {}
        }
        block.push(event);
        if depth == 0 {
            if has_html {
                let mut html = String::new();
                html::push_html(&mut html, block.drain(..));
                let converter = converter.get_or_insert_with(|| {
                    HtmlToMarkdown::builder()
                        .skip_tags(vec!["script", "style", "head", "template"])
                        .build()
                });
                let markdown = converter.convert(html.as_str())?;
                replacements.push((start..span.end, format!("{markdown}\n\n")));
                has_html = false;
            }
            block.clear();
        }
    }
    Ok(apply_replacements(source, replacements))
}

fn resolve_images<'a>(text: &'a str, base: Option<&Url>) -> Cow<'a, str> {
    if !text.contains("![") {
        return Cow::Borrowed(text);
    }
    let mut replacements = Vec::new();
    let mut image = None;
    let mut image_depth = 0usize;
    let mut alt = String::new();
    for (event, span) in Parser::new_ext(text, options()).into_offset_iter() {
        match event {
            Event::Start(Tag::Image { dest_url, .. }) => {
                if image_depth == 0 {
                    alt.clear();
                    image = base
                        .and_then(|base| base.join(&dest_url).ok())
                        .or_else(|| Url::parse(&dest_url).ok())
                        .and_then(|url| url.to_file_path().ok())
                        .map(|path| (span.start, path));
                }
                image_depth += 1;
            }
            Event::End(TagEnd::Image) => {
                image_depth -= 1;
                if image_depth == 0
                    && let Some((start, path)) = image.take()
                {
                    // egui 文件加载器以 file:// 后的原生路径读盘，不会对百分号编码再次解码。
                    let uri = path
                        .to_string_lossy()
                        .replace('\\', "\\\\")
                        .replace('&', "&amp;")
                        .replace('<', "&lt;")
                        .replace('>', "&gt;");
                    let label = escape_label(&alt);
                    replacements.push((start..span.end, format!("![{label}](<file://{uri}>)")));
                }
            }
            Event::Text(text) | Event::Code(text) if image.is_some() => alt.push_str(&text),
            Event::SoftBreak | Event::HardBreak if image.is_some() => alt.push(' '),
            _ => {}
        }
    }
    apply_replacements(text, replacements)
}

fn apply_replacements(text: &str, replacements: Vec<(Range<usize>, String)>) -> Cow<'_, str> {
    if replacements.is_empty() {
        return Cow::Borrowed(text);
    }
    let mut result = String::with_capacity(text.len());
    let mut previous = 0;
    for (range, replacement) in replacements {
        result.push_str(&text[previous..range.start]);
        result.push_str(&replacement);
        previous = range.end;
    }
    result.push_str(&text[previous..]);
    result.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semantic_html_keeps_formatting_and_leaves_code_literal() {
        let input = "前 <em>斜体</em><br>后\n\n<div><h2>标题</h2><p>内容 <strong>粗体</strong></p></div>\n\n`<i>字面</i>`\n\n<script>hidden()</script>";
        let doc = PreparedDocument::new(input.into(), None).unwrap();
        let events: Vec<_> = Parser::new_ext(&doc.text, options()).collect();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Event::Start(Tag::Emphasis)))
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Event::Start(Tag::Strong)))
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Event::Code(s) if s.as_ref() == "<i>字面</i>"))
        );
        assert!(events.iter().any(|e| matches!(e, Event::HardBreak)));
        assert!(doc.text.contains("标题") && !doc.text.contains("hidden()"));
    }

    #[test]
    fn images_resolve_document_relative_unicode_paths_and_markdown_escapes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("中文 目录").join("笔记.md");
        let source = r#"\![字面](no.png) ![示意][图] ![远程](https://example.org/a.png)

[图]: <../素材/图%20片(一).png>
"#;
        let doc = PreparedDocument::new(source.to_owned(), Some(&path)).unwrap();
        let targets: Vec<_> = Parser::new(&doc.text)
            .filter_map(|event| match event {
                Event::Start(Tag::Image { dest_url, .. }) => Some(dest_url.to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(
            targets,
            [
                format!(
                    "file://{}",
                    dir.path().join("素材").join("图 片(一).png").display()
                ),
                "https://example.org/a.png".to_owned()
            ]
        );
        assert_eq!(*doc.image_uris, targets.into_iter().collect());
    }

    #[test]
    fn preview_tracks_renderable_inline_html_and_relative_images_only() {
        let source = "![图](same.png) ![第二次](same.png)\n\n<img src='html.png'>\n\n`![字面](hidden.png)`\n\n[普通链接](page.png)";
        let doc = PreparedDocument::new(source.into(), None).unwrap();
        assert_eq!(
            *doc.image_uris,
            ImageUris::from(["file://same.png".into(), "file://html.png".into()])
        );
    }

    #[test]
    fn split_pages_preserve_footnotes_reference_definitions_and_heading_anchors() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let text = format!(
            "# 第一章\n\n[链接][末尾] 脚注[^Note]。\n\n{}# 第一章\n\n[末尾]: https://example.org/end\n\n[^Note]: 页末注解",
            "普通段落。\n\n".repeat(1500)
        );
        let doc = PreparedDocument::new(text, Some(file.path())).unwrap();
        assert!(doc.sections.len() > 3);
        assert_eq!(doc.anchor_section("第一章"), Some(0));
        assert_eq!(doc.anchor_section("%E7%AC%AC%E4%B8%80%E7%AB%A0"), Some(0));
        let duplicate = doc.anchor_section("第一章-1").unwrap();
        let footnote = doc.anchor_section("fn-note").unwrap();
        assert!(duplicate > 0 && footnote > duplicate);
        let first = doc.sections[0].markdown.as_deref().unwrap();
        let links: Vec<_> = Parser::new_ext(first, options())
            .filter_map(|e| match e {
                Event::Start(Tag::Link { dest_url, .. }) => Some(dest_url.into_string()),
                _ => None,
            })
            .collect();
        assert_eq!(links, ["https://example.org/end", "#fn-note"]);
        assert!(
            Parser::new_ext(&doc.text[doc.sections[footnote].range.clone()], options())
                .any(|event| matches!(event, Event::Start(Tag::FootnoteDefinition(_))))
        );
        assert_eq!(doc.anchor_section("不存在"), None);
    }

    #[test]
    fn empty_and_unfinished_markdown_have_valid_page_bounds() {
        let empty = PreparedDocument::new(String::new(), None).unwrap();
        assert!(empty.sections.is_empty());
        assert_eq!(empty.estimated_tops(0.0, 14.0), [0.0]);
        let text = "```md\n[^code]\n<div>\n".repeat(500);
        let doc = PreparedDocument::new(text.clone(), None).unwrap();
        assert_eq!(doc.text, text);
        assert_eq!(doc.sections.len(), 1);
        assert_eq!(doc.sections[0].range, 0..text.len());
    }
}
