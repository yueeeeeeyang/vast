//! Markdown 按行识别块标记。围栏长度和链接括号深度用计数保存，正文不进入检查点。

use super::SyntaxKind;
use memchr::memchr2;
use std::ops::Range;

// 强调只在找到结束标记后着色。给成句的强调文字留出空间，同时限制大文件每页的前看成本。
pub(super) const EMPHASIS_LOOKAHEAD: u64 = 256;

#[derive(Clone, Debug, Default)]
pub(super) struct MarkdownLexer {
    mode: Mode,
    indent: u8,
    previous_word: bool,
    brackets: usize,
}

#[derive(Clone, Copy, Debug, Default)]
enum Mode {
    #[default]
    Text,
    HeadingMarks(u8),
    Heading,
    Bullet,
    Ordered {
        digits: u8,
        punctuation: bool,
    },
    EmphasisMarks {
        marker: u8,
        width: u8,
        bullet: bool,
    },
    Emphasis {
        start: u64,
        marker: u8,
        width: u8,
        closing: u8,
        escaped: bool,
        after_space: bool,
    },
    CodeMarks {
        marker: u8,
        width: u64,
        block: bool,
    },
    InlineCode {
        width: u64,
        closing: u64,
    },
    Fence {
        marker: u8,
        width: u64,
        line: FenceLine,
    },
    AfterLabel,
    Destination {
        depth: usize,
        escaped: bool,
    },
    Escape,
}

#[derive(Clone, Copy, Debug)]
enum FenceLine {
    Indent(u8),
    Marks(u64),
    Trailing,
    Body,
}

impl FenceLine {
    /// 只有独占一行、缩进不超过三格且不短于起始围栏的标记才能结束代码块。
    fn consume(mut self, bytes: &[u8], marker: u8, width: u64) -> Self {
        for &byte in bytes {
            self = match self {
                Self::Indent(n) if n < 3 && byte == b' ' => Self::Indent(n + 1),
                Self::Indent(_) if byte == marker => Self::Marks(1),
                Self::Marks(n) if byte == marker => Self::Marks(n + 1),
                Self::Marks(n) if n >= width && byte.is_ascii_whitespace() => Self::Trailing,
                Self::Trailing if byte.is_ascii_whitespace() => Self::Trailing,
                _ => return Self::Body,
            };
        }
        self
    }

    fn closes(self, width: u64) -> bool {
        matches!(self, Self::Marks(n) if n >= width) || matches!(self, Self::Trailing)
    }
}

fn word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || !byte.is_ascii()
}

impl MarkdownLexer {
    /// 从投影位置 start 扫描。行末结清短标记，围栏的状态可以跨换行、页和检查点。
    pub(super) fn scan(
        &mut self,
        bytes: &[u8],
        start: u64,
        eof: bool,
        mut emit: impl FnMut(Range<u64>, SyntaxKind),
    ) {
        let mut i = 0;
        while i < bytes.len() {
            let len = memchr2(b'\r', b'\n', &bytes[i..]).unwrap_or(bytes.len() - i);
            self.line(&bytes[i..i + len], start + i as u64, &mut emit);
            i += len;
            if i < bytes.len() {
                self.end_line(start + i as u64, &mut emit);
                if matches!(self.mode, Mode::Fence { .. }) {
                    emit(start + i as u64..start + i as u64 + 1, SyntaxKind::String);
                }
                i += 1;
            }
        }
        if eof {
            self.end_line(start + i as u64, &mut emit);
        }
    }

    fn end_line(&mut self, at: u64, emit: &mut impl FnMut(Range<u64>, SyntaxKind)) {
        use Mode::*;
        self.mode = match self.mode {
            HeadingMarks(n) => {
                emit(at - u64::from(n)..at, SyntaxKind::Keyword);
                Text
            }
            CodeMarks {
                marker,
                width,
                block: true,
            } if width >= 3 => Fence {
                marker,
                width,
                line: FenceLine::Indent(0),
            },
            Fence {
                marker,
                width,
                line,
            } if !line.closes(width) => Fence {
                marker,
                width,
                line: FenceLine::Indent(0),
            },
            _ => Text,
        };
        self.indent = 0;
        self.brackets = 0;
        self.previous_word = false;
    }

    fn line(&mut self, bytes: &[u8], start: u64, emit: &mut impl FnMut(Range<u64>, SyntaxKind)) {
        use Mode::*;
        use SyntaxKind::{Function, Keyword, Property, String as Str};
        let mut i = 0;
        while let Some(&byte) = bytes.get(i) {
            let begin = i;
            let at = start + i as u64;
            let leading = self.indent <= 3;
            match self.mode {
                Text => {
                    self.mode = match byte {
                        b'#' if leading => HeadingMarks(1),
                        b'>' if leading => {
                            emit(at..at + 1, Keyword);
                            Text
                        }
                        b'+' | b'-' if leading => Bullet,
                        b'0'..=b'9' if leading => Ordered {
                            digits: 1,
                            punctuation: false,
                        },
                        b'\\' => Escape,
                        b'[' => {
                            self.brackets += 1;
                            Text
                        }
                        b']' if self.brackets > 0 => {
                            self.brackets -= 1;
                            AfterLabel
                        }
                        b'*' | b'_' if byte == b'*' || !self.previous_word => EmphasisMarks {
                            marker: byte,
                            width: 1,
                            bullet: leading && byte == b'*',
                        },
                        b'`' | b'~' if byte == b'`' || leading => {
                            if byte == b'`' {
                                emit(at..at + 1, Str);
                            }
                            CodeMarks {
                                marker: byte,
                                width: 1,
                                block: leading,
                            }
                        }
                        _ => {
                            // 行首空格后仍可能是块标记；越过行首后可整段跳过普通正文。
                            if !leading {
                                i += bytes[i + 1..]
                                    .iter()
                                    .take_while(|&&b| {
                                        !matches!(b, b'\\' | b'[' | b']' | b'*' | b'_' | b'`')
                                    })
                                    .count();
                            }
                            Text
                        }
                    };
                    i += 1;
                }
                Escape => {
                    self.mode = Text;
                    i += 1;
                }
                HeadingMarks(n) => {
                    if byte == b'#' {
                        i += 1;
                        self.mode = if n == 6 { Text } else { HeadingMarks(n + 1) };
                    } else if byte.is_ascii_whitespace() {
                        emit(at - u64::from(n)..at, Keyword);
                        self.mode = Heading;
                    } else {
                        self.mode = Text;
                    }
                }
                Heading => {
                    emit(at..start + bytes.len() as u64, Keyword);
                    i = bytes.len();
                }
                Bullet => {
                    if byte.is_ascii_whitespace() {
                        emit(at - 1..at, Keyword);
                    }
                    self.mode = Text;
                }
                Ordered {
                    digits,
                    punctuation,
                } => {
                    if !punctuation && byte.is_ascii_digit() && digits < 9 {
                        i += 1;
                        self.mode = Ordered {
                            digits: digits + 1,
                            punctuation: false,
                        };
                    } else if !punctuation && matches!(byte, b'.' | b')') {
                        i += 1;
                        self.mode = Ordered {
                            digits,
                            punctuation: true,
                        };
                    } else {
                        if punctuation && byte.is_ascii_whitespace() {
                            emit(at - u64::from(digits) - 1..at, Keyword);
                        }
                        self.mode = Text;
                    }
                }
                EmphasisMarks {
                    marker,
                    width,
                    bullet,
                } => {
                    if byte == marker {
                        i += 1;
                        self.mode = if width < 3 {
                            EmphasisMarks {
                                marker,
                                width: width + 1,
                                bullet,
                            }
                        } else {
                            Text
                        };
                    } else if byte.is_ascii_whitespace() {
                        if bullet && width == 1 {
                            emit(at - 1..at, Keyword);
                        }
                        self.mode = Text;
                    } else {
                        self.mode = Emphasis {
                            start: at - u64::from(width),
                            marker,
                            width,
                            closing: 0,
                            escaped: false,
                            after_space: false,
                        };
                    }
                }
                Emphasis {
                    start: opening,
                    marker,
                    width,
                    mut closing,
                    mut escaped,
                    mut after_space,
                } => {
                    let limit = (EMPHASIS_LOOKAHEAD - (at - opening)) as usize;
                    let available = (bytes.len() - i).min(limit);
                    while i - begin < available {
                        let next = bytes[i];
                        // 未闭合的乘号或下划线不能吞掉同一行后续的链接和行内代码。
                        if !escaped && matches!(next, b'`' | b'[') {
                            break;
                        }
                        i += 1;
                        if escaped {
                            escaped = false;
                            closing = 0;
                        } else if next == b'\\' {
                            escaped = true;
                            closing = 0;
                        } else if next == marker {
                            closing += u8::from(!after_space);
                            if closing == width {
                                break;
                            }
                        } else {
                            closing = 0;
                        }
                        if next != marker {
                            after_space = next.is_ascii_whitespace();
                        }
                    }
                    self.mode = if closing == width {
                        emit(opening..start + i as u64, Property);
                        Text
                    } else if i < bytes.len() || i - begin == limit {
                        Text
                    } else {
                        Emphasis {
                            start: opening,
                            marker,
                            width,
                            closing,
                            escaped,
                            after_space,
                        }
                    };
                }
                CodeMarks {
                    marker,
                    width,
                    block,
                } => {
                    if byte == marker {
                        let len = bytes[i..].iter().take_while(|&&b| b == marker).count();
                        let total = width + len as u64;
                        if marker == b'`' || width >= 3 {
                            emit(at..at + len as u64, Str);
                        } else if total >= 3 {
                            emit(at - width..at + len as u64, Str);
                        }
                        self.mode = CodeMarks {
                            marker,
                            width: total,
                            block,
                        };
                        i += len;
                    } else if block && width >= 3 {
                        self.mode = Fence {
                            marker,
                            width,
                            line: FenceLine::Body,
                        };
                    } else if marker == b'`' {
                        self.mode = InlineCode { width, closing: 0 };
                    } else {
                        self.mode = Text;
                    }
                }
                InlineCode { width, mut closing } => {
                    while let Some(&next) = bytes.get(i) {
                        if next == b'`' {
                            closing += 1;
                        } else if closing == width {
                            break;
                        } else {
                            closing = 0;
                        }
                        i += 1;
                    }
                    if i > begin {
                        emit(at..start + i as u64, Str);
                    }
                    self.mode = if i < bytes.len() {
                        Text
                    } else {
                        InlineCode { width, closing }
                    };
                }
                Fence {
                    marker,
                    width,
                    line,
                } => {
                    self.mode = Fence {
                        marker,
                        width,
                        line: line.consume(&bytes[i..], marker, width),
                    };
                    emit(at..start + bytes.len() as u64, Str);
                    i = bytes.len();
                }
                AfterLabel => {
                    if byte == b'(' {
                        emit(at..at + 1, Function);
                        self.mode = Destination {
                            depth: 1,
                            escaped: false,
                        };
                        i += 1;
                    } else {
                        self.mode = Text;
                    }
                }
                Destination {
                    mut depth,
                    mut escaped,
                } => {
                    while let Some(&next) = bytes.get(i) {
                        i += 1;
                        if escaped {
                            escaped = false;
                        } else {
                            match next {
                                b'\\' => escaped = true,
                                b'(' => depth += 1,
                                b')' => {
                                    depth -= 1;
                                    if depth == 0 {
                                        break;
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    emit(at..start + i as u64, Function);
                    self.mode = if depth == 0 {
                        Text
                    } else {
                        Destination { depth, escaped }
                    };
                }
            }
            if i > begin {
                if leading {
                    let leading_spaces = bytes[begin..i].iter().take_while(|&&b| b == b' ').count();
                    self.indent = if leading_spaces == i - begin {
                        (usize::from(self.indent) + leading_spaces).min(4) as u8
                    } else {
                        4
                    };
                }
                self.previous_word = word_byte(bytes[i - 1]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{SyntaxKind::*, SyntaxLanguage, tests::assert_chunk_colors};

    #[test]
    fn markdown_marks_headings_lists_links_emphasis_and_code() {
        assert_chunk_colors(
            SyntaxLanguage::Markdown,
            &[
                ("  ", None),
                ("## 中文 title", Some(Keyword)),
                ("\r\n", None),
                ("-", Some(Keyword)),
                (" item ", None),
                ("**重点**", Some(Property)),
                (" ", None),
                ("`*literal*`", Some(String)),
                (" [link]", None),
                ("(a(b)c)", Some(Function)),
                ("\n", None),
                ("12.", Some(Keyword)),
                (" ", None),
                ("_word_", Some(Property)),
                ("\n", None),
                (">", Some(Keyword)),
                (
                    " quoted long_name and \\* text\n#fragment\n####### invalid\n    # indented\n",
                    None,
                ),
                ("#", Some(Keyword)),
            ],
        );
    }

    #[test]
    fn markdown_fences_protect_markup_and_require_matching_end_markers() {
        assert_chunk_colors(
            SyntaxLanguage::Markdown,
            &[
                ("  ", None),
                (
                    "````lang\r\n# code\n```\n  ```` trailing\n`````  ",
                    Some(String),
                ),
                ("\r\n", None),
                ("# outside", Some(Keyword)),
                ("\n", None),
                ("~~~\n** code\n~~~", Some(String)),
                ("\n", None),
                ("*", Some(Keyword)),
                (" list\n", None),
                ("``a`b``", Some(String)),
                (" tail\n~literal\n", None),
                ("~~~open\nmore", Some(String)),
            ],
        );
    }

    #[test]
    fn unmatched_emphasis_keeps_plain_prose_and_later_syntax_readable() {
        let long = "a".repeat(super::EMPHASIS_LOOKAHEAD as usize);
        assert_chunk_colors(
            SyntaxLanguage::Markdown,
            &[
                ("2*3 * 4 and an_unclosed_name\n", None),
                ("text *unfinished ", None),
                ("`code`", Some(String)),
                (" and [link]", None),
                ("(path)", Some(Function)),
                ("\n**", None),
                (&long, None),
                ("** ", None),
                ("*中文*", Some(Property)),
                (" next\n", None),
            ],
        );
    }
}
