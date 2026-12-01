//! 只跟踪 CommonMark 确认为 HTML 的隐藏区。闭合标记的匹配进度跨页保存。

use pulldown_cmark::{Event, Options, Parser};
use std::{borrow::Cow, ops::Range};

#[derive(Clone, Copy)]
enum Kind {
    Comment,
    Script,
    Style,
}

#[derive(Clone, Copy)]
pub(super) struct HiddenHtml {
    kind: Kind,
    opening: bool,
    quote: u8,
    matched: usize,
}

impl HiddenHtml {
    /// 返回闭合标记结束偏移。找不到时保留部分标记和引号状态供下一页继续。
    pub(super) fn consume(&mut self, text: &str) -> Option<usize> {
        let marker: &[u8] = match self.kind {
            Kind::Comment => b"-->",
            Kind::Script => b"</script",
            Kind::Style => b"</style",
        };
        for (index, byte) in text.bytes().enumerate() {
            if self.opening {
                if self.quote != 0 {
                    if self.quote == byte {
                        self.quote = 0;
                    }
                } else if matches!(byte, b'\'' | b'"') {
                    self.quote = byte;
                } else if byte == b'>' {
                    self.opening = false;
                }
                continue;
            }
            if self.matched == marker.len() {
                if byte == b'>' {
                    return Some(index + 1);
                }
                if byte.is_ascii_whitespace() || byte == b'/' {
                    continue;
                }
                self.matched = 0;
            }
            if byte.eq_ignore_ascii_case(&marker[self.matched]) {
                self.matched += 1;
                if self.matched == marker.len() && matches!(self.kind, Kind::Comment) {
                    return Some(index + 1);
                }
            } else if matches!(self.kind, Kind::Comment) && byte == b'-' {
                self.matched = (self.matched + 1).min(2);
            } else {
                self.matched = usize::from(byte.eq_ignore_ascii_case(&marker[0]));
            }
        }
        None
    }
}

fn opener(bytes: &[u8]) -> Option<(Kind, usize)> {
    if bytes.starts_with(b"<!--") {
        return Some((Kind::Comment, 4));
    }
    for (prefix, kind) in [
        (b"<script".as_slice(), Kind::Script),
        (b"<style".as_slice(), Kind::Style),
    ] {
        if bytes
            .get(..prefix.len())
            .is_some_and(|s| s.eq_ignore_ascii_case(prefix))
            && bytes
                .get(prefix.len())
                .is_none_or(|b| b.is_ascii_whitespace() || matches!(b, b'>' | b'/'))
        {
            return Some((kind, prefix.len()));
        }
    }
    None
}

/// 跳过普通标签及其带引号的属性，属性值中的伪标记不应隐藏后续 Markdown。
fn after_tag(bytes: &[u8]) -> usize {
    let mut quote = 0;
    for (index, byte) in bytes.iter().copied().enumerate().skip(1) {
        if quote != 0 {
            if quote == byte {
                quote = 0;
            }
        } else if matches!(byte, b'\'' | b'"') {
            quote = byte;
        } else if byte == b'>' {
            return index + 1;
        }
    }
    bytes.len()
}

#[derive(Default)]
pub(super) struct HiddenRanges {
    ranges: Vec<Range<usize>>,
    pub(super) pending: Option<HiddenHtml>,
}

impl HiddenRanges {
    /// 普通文本和代码示例不创建隐藏区。HTML 内部只识别注释和明确的原始文本标签。
    pub(super) fn scan(text: &str) -> Self {
        let mut result = Self::default();
        if !text.contains('<') {
            return result;
        }
        let mut next = 0;
        for (event, span) in
            Parser::new_ext(text, Options::ENABLE_TABLES | Options::ENABLE_FOOTNOTES)
                .into_offset_iter()
        {
            if span.end <= next || !matches!(event, Event::Html(_) | Event::InlineHtml(_)) {
                continue;
            }
            let mut at = next.max(span.start);
            while at < span.end {
                let Some(relative) = memchr::memchr(b'<', &text.as_bytes()[at..span.end]) else {
                    break;
                };
                at += relative;
                let bytes = &text.as_bytes()[at..];
                if let Some((kind, length)) = opener(bytes) {
                    let mut state = HiddenHtml {
                        kind,
                        opening: !matches!(kind, Kind::Comment),
                        quote: 0,
                        matched: 0,
                    };
                    let body = at + length;
                    if let Some(end) = state.consume(&text[body..]) {
                        next = body + end;
                        result.ranges.push(at..next);
                    } else {
                        result.ranges.push(at..text.len());
                        result.pending = Some(state);
                        return result;
                    }
                } else if bytes
                    .get(1)
                    .is_some_and(|b| b.is_ascii_alphabetic() || matches!(b, b'/' | b'!' | b'?'))
                {
                    next = at + after_tag(bytes);
                } else {
                    next = at + 1;
                }
                at = next;
            }
        }
        // 行内注释只有看到闭合标记后才被 CommonMark 标为 InlineHtml。用最短的可能后缀
        // 检验分页是否截断了它；代码、转义标记和普通标签属性仍由同一解析器排除。
        if let Some(start) = text.rfind("<!--")
            && result.ranges.last().is_none_or(|span| span.end <= start)
            && !text[start + 4..].contains("-->")
        {
            let missing = if text.ends_with("--") {
                ">"
            } else if text.ends_with('-') {
                "->"
            } else {
                "-->"
            };
            let probe = format!("{text}{missing}");
            if Parser::new_ext(&probe, Options::ENABLE_TABLES | Options::ENABLE_FOOTNOTES)
                .into_offset_iter()
                .any(|(event, span)| {
                    matches!(event, Event::InlineHtml(_))
                        && span.start == start
                        && span.end == probe.len()
                })
            {
                let mut state = HiddenHtml {
                    kind: Kind::Comment,
                    opening: false,
                    quote: 0,
                    matched: 0,
                };
                state.consume(&text[start + 4..]);
                result.pending = Some(state);
                result.ranges.push(start..text.len());
            }
        }
        result
    }

    pub(super) fn visible<'a>(&self, text: &'a str) -> Cow<'a, str> {
        if self.ranges.is_empty() {
            return Cow::Borrowed(text);
        }
        let mut visible = String::new();
        let mut at = 0;
        for hidden in &self.ranges {
            visible.push_str(&text[at..hidden.start]);
            at = hidden.end;
        }
        visible.push_str(&text[at..]);
        Cow::Owned(visible)
    }
}

/// 对已确认上下文的 Markdown 移除 HTML 隐藏区，其他 HTML 仍沿用原有转换和排版。
pub fn visible_html(text: &str) -> Cow<'_, str> {
    HiddenRanges::scan(text).visible(text)
}
