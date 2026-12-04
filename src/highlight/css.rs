//! CSS 根据选择器、声明和值决定名称的角色，分块边界可以落在注释、颜色和尺寸内部。
use super::{
    SyntaxKind,
    lexical::{ContainerKinds, Quoted, block_comment},
    word::{WordPrefix, is_identifier_start},
};
use std::ops::Range;

#[derive(Clone, Debug, Default)]
pub(super) struct CssLexer {
    mode: Mode,
    position: Position,
    blocks: ContainerKinds,
    group_rule: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Position {
    #[default]
    Selector,
    Declaration,
    Value,
    Prelude,
}

#[derive(Clone, Debug, Default)]
enum Mode {
    #[default]
    Code,
    Slash,
    Comment(bool),
    Quoted(Quoted),
    AtRule(WordPrefix<32>),
    Name(SyntaxKind),
    Value(WordPrefix<32>),
    Hash {
        count: u8,
        hex: bool,
    },
    Sign(u8),
    Dot {
        signed: bool,
    },
    Number {
        fraction: bool,
    },
    Dimension,
}

fn name_byte(byte: u8) -> bool {
    is_identifier_start(byte) || byte.is_ascii_digit() || byte == b'-'
}

fn name_len(bytes: &[u8]) -> usize {
    bytes.iter().take_while(|&&byte| name_byte(byte)).count()
}

impl CssLexer {
    fn begin_statement(&mut self) {
        self.group_rule = false;
        self.position = if self.blocks.flag() {
            Position::Declaration
        } else {
            Position::Selector
        };
    }

    fn finish_token(
        &mut self,
        end: u64,
        next: Option<u8>,
        emit: &mut impl FnMut(Range<u64>, SyntaxKind),
    ) {
        match std::mem::take(&mut self.mode) {
            Mode::AtRule(prefix) => {
                // 媒体查询、级联层及关键帧内部仍是规则集，字体、页面等描述块则以声明开头。
                self.group_rule = prefix.as_bytes().is_some_and(|word| {
                    [
                        b"media".as_slice(),
                        b"supports",
                        b"layer",
                        b"container",
                        b"scope",
                        b"starting-style",
                        b"document",
                        b"keyframes",
                        b"-webkit-keyframes",
                    ]
                    .iter()
                    .any(|rule| word.eq_ignore_ascii_case(rule))
                });
                self.position = Position::Prelude;
            }
            Mode::Value(prefix) => {
                let Some(word) = prefix.as_bytes() else {
                    return;
                };
                let kind = if next == Some(b'(') {
                    SyntaxKind::Function
                } else if word.starts_with(b"--") {
                    SyntaxKind::Property
                } else if word.eq_ignore_ascii_case(b"important") {
                    SyntaxKind::Keyword
                } else if self.position == Position::Value {
                    SyntaxKind::Literal
                } else {
                    return;
                };
                emit(end - word.len() as u64..end, kind);
            }
            Mode::Hash {
                count: count @ (3 | 4 | 6 | 8),
                hex: true,
            } => {
                emit(end - u64::from(count) - 1..end, SyntaxKind::Literal);
            }
            _ => {}
        }
    }

    /// 逐块消费源投影，固定容量的词前缀足以区分规则种类，长选择器和属性名可立即交付。
    pub(super) fn scan(
        &mut self,
        bytes: &[u8],
        start: u64,
        eof: bool,
        mut emit: impl FnMut(Range<u64>, SyntaxKind),
    ) {
        let mut i = 0;
        while let Some(&byte) = bytes.get(i) {
            let at = start + i as u64;
            match &mut self.mode {
                Mode::Code => {
                    match byte {
                        b'/' => self.mode = Mode::Slash,
                        b'\'' | b'"' => {
                            emit(at..at + 1, SyntaxKind::String);
                            self.mode = Mode::Quoted(Quoted::new(byte));
                        }
                        b'{' => {
                            self.blocks.push(!self.group_rule || self.blocks.flag());
                            self.begin_statement();
                        }
                        b'}' => {
                            self.blocks.pop();
                            self.begin_statement();
                        }
                        b';' => self.begin_statement(),
                        b'&' if self.position == Position::Declaration => {
                            self.position = Position::Selector;
                        }
                        b'.' | b'#' if self.position == Position::Declaration => {
                            self.position = Position::Selector;
                            continue;
                        }
                        b':' if self.position == Position::Declaration => {
                            self.position = Position::Value
                        }
                        b'@' => {
                            emit(at..at + 1, SyntaxKind::Keyword);
                            self.mode = Mode::AtRule(WordPrefix::default());
                        }
                        b'#' if self.position == Position::Value => {
                            self.mode = Mode::Hash {
                                count: 0,
                                hex: true,
                            }
                        }
                        b'.' | b'#' | b':' if self.position == Position::Selector => {
                            let kind = if byte == b':' {
                                SyntaxKind::Keyword
                            } else {
                                SyntaxKind::Type
                            };
                            emit(at..at + 1, kind);
                            self.mode = Mode::Name(kind);
                        }
                        b'.' => self.mode = Mode::Dot { signed: false },
                        b'+' | b'-'
                            if matches!(self.position, Position::Value | Position::Prelude) =>
                        {
                            self.mode = Mode::Sign(byte);
                        }
                        b'0'..=b'9' => {
                            emit(at..at + 1, SyntaxKind::Number);
                            self.mode = Mode::Number { fraction: false };
                        }
                        _ if name_byte(byte) => {
                            self.mode = match self.position {
                                Position::Selector => Mode::Name(SyntaxKind::Type),
                                Position::Declaration => Mode::Name(SyntaxKind::Property),
                                _ => Mode::Value(WordPrefix::default()),
                            };
                            continue;
                        }
                        _ => {}
                    }
                    i += 1;
                }
                Mode::Slash => {
                    if byte == b'*' {
                        emit(at - 1..at + 1, SyntaxKind::Comment);
                        self.mode = Mode::Comment(false);
                        i += 1;
                    } else {
                        self.mode = Mode::Code;
                    }
                }
                Mode::Comment(star) => {
                    let (count, closed) = block_comment(&bytes[i..], star);
                    i += count;
                    emit(at..start + i as u64, SyntaxKind::Comment);
                    if closed {
                        self.mode = Mode::Code;
                    }
                }
                Mode::Quoted(body) => {
                    let (count, closed) = body.consume(&bytes[i..], true);
                    i += count;
                    if count > 0 {
                        emit(at..start + i as u64, SyntaxKind::String);
                    }
                    if closed {
                        self.mode = Mode::Code;
                    }
                }
                Mode::Name(kind) => {
                    let count = name_len(&bytes[i..]);
                    i += count;
                    if count > 0 {
                        emit(at..start + i as u64, *kind);
                    }
                    if i < bytes.len() {
                        self.mode = Mode::Code;
                    }
                }
                Mode::AtRule(prefix) | Mode::Value(prefix) => {
                    let count = name_len(&bytes[i..]);
                    prefix.extend(&bytes[i..i + count]);
                    i += count;
                    if count > 0 && matches!(self.mode, Mode::AtRule(_)) {
                        emit(at..start + i as u64, SyntaxKind::Keyword);
                    }
                    if i < bytes.len() {
                        self.finish_token(start + i as u64, Some(bytes[i]), &mut emit);
                    }
                }
                Mode::Hash { count, hex } => {
                    let len = name_len(&bytes[i..]);
                    *hex &= bytes[i..i + len].iter().all(u8::is_ascii_hexdigit);
                    *count = (*count as usize + len).min(9) as u8;
                    i += len;
                    if i < bytes.len() {
                        self.finish_token(start + i as u64, bytes.get(i).copied(), &mut emit);
                    }
                }
                Mode::Sign(sign) => {
                    if byte.is_ascii_digit() {
                        emit(at - 1..at, SyntaxKind::Number);
                        self.mode = Mode::Number { fraction: false };
                    } else if byte == b'.' {
                        self.mode = Mode::Dot { signed: true };
                        i += 1;
                    } else if *sign == b'-' && name_byte(byte) {
                        let mut prefix = WordPrefix::default();
                        prefix.extend(b"-");
                        self.mode = Mode::Value(prefix);
                    } else {
                        self.mode = Mode::Code;
                    }
                }
                Mode::Dot { signed } => {
                    if byte.is_ascii_digit() {
                        emit(at - 1 - u64::from(*signed)..at, SyntaxKind::Number);
                        self.mode = Mode::Number { fraction: true };
                    } else {
                        self.mode = Mode::Code;
                    }
                }
                Mode::Number { fraction } => {
                    while let Some(&digit) = bytes.get(i) {
                        if digit == b'.' && !*fraction {
                            *fraction = true;
                        } else if !digit.is_ascii_digit() {
                            break;
                        }
                        i += 1;
                    }
                    if at < start + i as u64 {
                        emit(at..start + i as u64, SyntaxKind::Number);
                    }
                    if let Some(&next) = bytes.get(i) {
                        self.mode = if is_identifier_start(next) {
                            Mode::Dimension
                        } else {
                            if next == b'%' {
                                emit(start + i as u64..start + i as u64 + 1, SyntaxKind::Number);
                                i += 1;
                            }
                            Mode::Code
                        };
                    }
                }
                Mode::Dimension => {
                    let count = name_len(&bytes[i..]);
                    i += count;
                    if count > 0 {
                        emit(at..start + i as u64, SyntaxKind::Number);
                    }
                    if i < bytes.len() {
                        self.mode = Mode::Code;
                    }
                }
            }
        }
        if eof {
            self.finish_token(start + i as u64, None, &mut emit);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{SyntaxKind::*, SyntaxLanguage, tests::assert_chunk_colors};

    #[test]
    fn selectors_nested_rules_declarations_and_values_survive_chunk_edges() {
        assert_chunk_colors(
            SyntaxLanguage::Css,
            &[
                ("@media", Some(Keyword)),
                (" screen { ", None),
                (".项", Some(Type)),
                (":hover", Some(Keyword)),
                (", ", None),
                ("#x", Some(Type)),
                (" { ", None),
                ("--ink", Some(Property)),
                (": ", None),
                ("#a7bc", Some(Literal)),
                ("; ", None),
                ("color", Some(Property)),
                (": ", None),
                ("var", Some(Function)),
                ("(", None),
                ("--ink", Some(Property)),
                (") !", None),
                ("important", Some(Keyword)),
                ("; ", None),
                ("width", Some(Property)),
                (": ", None),
                ("calc", Some(Function)),
                ("(", None),
                ("100%", Some(Number)),
                (" - ", None),
                ("-.5rem", Some(Number)),
                (") } }", None),
            ],
        );
    }

    #[test]
    fn nested_rules_resume_the_parent_declarations() {
        assert_chunk_colors(
            SyntaxLanguage::Css,
            &[
                (".outer", Some(Type)),
                (" { ", None),
                ("@media", Some(Keyword)),
                (" screen { ", None),
                ("color", Some(Property)),
                (": ", None),
                ("red", Some(Literal)),
                ("; &", None),
                (":hover", Some(Keyword)),
                (" { ", None),
                ("opacity", Some(Property)),
                (": ", None),
                (".5", Some(Number)),
                (" } } ", None),
                (".inner", Some(Type)),
                (" { ", None),
                ("display", Some(Property)),
                (": ", None),
                ("block", Some(Literal)),
                (" } }", None),
            ],
        );
    }

    #[test]
    fn quotes_comments_and_invalid_hex_recover_without_swallowing_the_next_rule() {
        assert_chunk_colors(
            SyntaxLanguage::Css,
            &[
                ("p", Some(Type)),
                (" { ", None),
                ("content", Some(Property)),
                (":", None),
                ("\"text\\\r\n/*这里*/\"", Some(String)),
                ("; ", None),
                ("/*;\n}*/", Some(Comment)),
                (" ", None),
                ("border", Some(Property)),
                (": #zzzz; ", None),
                ("content", Some(Property)),
                (": ", None),
                ("'broken", Some(String)),
                ("\n; } ", None),
                ("/* 未闭合", Some(Comment)),
            ],
        );
    }
}
