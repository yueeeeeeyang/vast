//! 传统 Javadoc 的块标签位于行首，行内标签紧跟左花括号。普通说明和参数名沿用注释色。

use super::super::{SyntaxKind, word::WordPrefix};
use std::ops::Range;

const LONGEST_TAG: usize = b"systemProperty".len();

#[derive(Clone, Debug, PartialEq, Eq)]
struct Tag {
    start: u64,
    name: WordPrefix<LONGEST_TAG>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Javadoc {
    previous: u8,
    line_prefix: bool,
    inline_depth: u64,
    tag: Option<Tag>,
}

impl Default for Javadoc {
    fn default() -> Self {
        // 起始分隔符末尾的星号已由外层消费，空文档注释紧随其后的斜杠即可闭合。
        Self {
            previous: b'*',
            line_prefix: true,
            inline_depth: 0,
            tag: None,
        }
    }
}

fn is_standard_tag(name: &[u8], inline: bool) -> bool {
    if inline {
        matches!(
            name,
            b"code"
                | b"docRoot"
                | b"index"
                | b"inheritDoc"
                | b"link"
                | b"linkplain"
                | b"literal"
                | b"return"
                | b"snippet"
                | b"summary"
                | b"systemProperty"
                | b"value"
        )
    } else {
        matches!(
            name,
            b"author"
                | b"deprecated"
                | b"exception"
                | b"hidden"
                | b"param"
                | b"provides"
                | b"return"
                | b"see"
                | b"serial"
                | b"serialData"
                | b"serialField"
                | b"since"
                | b"spec"
                | b"throws"
                | b"uses"
                | b"version"
        )
    }
}

impl Javadoc {
    /// 从正文的投影偏移 start 续扫，依次交付区间，返回消费长度和是否已遇到闭合分隔符。
    pub(super) fn scan(
        &mut self,
        bytes: &[u8],
        start: u64,
        emit: &mut impl FnMut(Range<u64>, SyntaxKind),
    ) -> (usize, bool) {
        let mut i = 0;
        let mut plain = 0;
        while i < bytes.len() {
            if let Some(tag) = &mut self.tag {
                let count = bytes[i..]
                    .iter()
                    .take_while(|b| b.is_ascii_alphabetic())
                    .count();
                tag.name.extend(&bytes[i..i + count]);
                i += count;
                plain = i;
                let end = start + i as u64;
                if tag.name.as_bytes().is_none() {
                    // 自定义标签可能长达整页，超过已知名称上限就立即交付为注释。
                    self.emit_tag(end, false, emit);
                } else if let Some(&next) = bytes.get(i) {
                    let delimited = next.is_ascii_whitespace() || matches!(next, b'*' | b'}');
                    self.emit_tag(end, delimited, emit);
                }
                if i == bytes.len() {
                    break;
                }
            }
            let byte = bytes[i];
            if byte == b'/' && self.previous == b'*' {
                emit(
                    start + plain as u64..start + i as u64 + 1,
                    SyntaxKind::Comment,
                );
                return (i + 1, true);
            }
            if byte == b'@' && self.inline_depth == 0 && (self.line_prefix || self.previous == b'{')
            {
                if plain < i {
                    emit(start + plain as u64..start + i as u64, SyntaxKind::Comment);
                }
                self.inline_depth = u64::from(self.previous == b'{');
                self.tag = Some(Tag {
                    start: start + i as u64,
                    name: WordPrefix::default(),
                });
                plain = i + 1;
            } else if self.inline_depth > 0 {
                // 行内标签正文中的括号可嵌套，示例文本内的 @param 不应启动新的块标签。
                match byte {
                    b'{' => self.inline_depth += 1,
                    b'}' => self.inline_depth -= 1,
                    _ => {}
                }
            }
            self.line_prefix = matches!(byte, b'\r' | b'\n')
                || (self.line_prefix && matches!(byte, b' ' | b'\t' | b'\x0c' | b'*'));
            self.previous = byte;
            i += 1;
        }
        if plain < i {
            emit(start + plain as u64..start + i as u64, SyntaxKind::Comment);
        }
        (i, false)
    }

    /// 文件末尾也能确认没有分隔符的标签，例如输入中的最后一行刚好结束在 @param。
    pub(super) fn finish(&mut self, end: u64, emit: &mut impl FnMut(Range<u64>, SyntaxKind)) {
        self.emit_tag(end, true, emit);
    }

    fn emit_tag(
        &mut self,
        end: u64,
        delimited: bool,
        emit: &mut impl FnMut(Range<u64>, SyntaxKind),
    ) {
        if let Some(tag) = self.tag.take() {
            let kind = if delimited
                && tag
                    .name
                    .as_bytes()
                    .is_some_and(|name| is_standard_tag(name, self.inline_depth > 0))
            {
                SyntaxKind::Keyword
            } else {
                SyntaxKind::Comment
            };
            emit(tag.start..end, kind);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::{
        SyntaxKind::{Comment, Keyword, String as Str},
        SyntaxLanguage,
        tests::assert_chunk_colors,
    };

    #[test]
    fn javadoc_tags_require_the_right_context_across_chunks() {
        assert_chunk_colors(
            SyntaxLanguage::Java,
            &[
                ("/**/", Some(Comment)),
                (" ", None),
                ("/* @param {@code} */", Some(Comment)),
                ("\n", None),
                ("// @param", Some(Comment)),
                ("\n", None),
                ("/** ", Some(Comment)),
                ("@param", Some(Keyword)),
                (" size 说明\r\n * ", Some(Comment)),
                ("@return", Some(Keyword)),
                (" name@example.org {", Some(Comment)),
                ("@link", Some(Keyword)),
                (" String} and {", Some(Comment)),
                ("@code", Some(Keyword)),
                (" {\n * @param {@link Fake}}}\n * ", Some(Comment)),
                ("@throws", Some(Keyword)),
                (
                    " Error detail\n * @unknownTag with @see\n * @parametric\n * @param2\n */",
                    Some(Comment),
                ),
                (" ", None),
                ("\"/** @param */\"", Some(Str)),
            ],
        );
    }

    #[test]
    fn javadoc_closes_cleanly_or_settles_pending_tags_at_eof() {
        assert_chunk_colors(
            SyntaxLanguage::Java,
            &[
                ("/** @averylongcustomdocumentationtag\n * ", Some(Comment)),
                ("@param", Some(Keyword)),
                ("*/", Some(Comment)),
                (" ", None),
                ("return", Some(Keyword)),
                (" ", None),
                ("/** ", Some(Comment)),
                ("@since", Some(Keyword)),
            ],
        );
    }
}
