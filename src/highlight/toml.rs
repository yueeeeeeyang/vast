//! TOML 按键、表头和值区分颜色。字符串、数组和内联表的状态均可跨行续扫。
use super::{SyntaxKind, lexical::ContainerKinds, scan_line_comment, word::WordPrefix};
use std::ops::Range;

#[derive(Clone, Debug, Default)]
pub(super) struct TomlLexer {
    mode: Mode,
    position: Position,
    containers: ContainerKinds,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Position {
    #[default]
    Key,
    Header,
    Value,
}

#[derive(Clone, Debug, Default)]
enum Mode {
    #[default]
    Code,
    Comment,
    Sign,
    Word {
        prefix: WordPrefix<5>,
        signed: bool,
    },
    Number,
    Opening {
        quote: u8,
        count: u8,
        kind: SyntaxKind,
    },
    Quoted {
        quote: u8,
        triple: bool,
        matched: u8,
        escaped: bool,
        kind: SyntaxKind,
    },
    AfterTriple {
        quote: u8,
        remaining: u8,
    },
}

fn bare(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
}

impl TomlLexer {
    fn finish_word(&mut self, end: u64, emit: &mut impl FnMut(Range<u64>, SyntaxKind)) {
        let Mode::Word { prefix, signed } = std::mem::take(&mut self.mode) else {
            return;
        };
        let Some(word) = prefix.as_bytes() else {
            return;
        };
        let kind = match word {
            b"true" | b"false" if !signed => SyntaxKind::Literal,
            b"inf" | b"nan" => SyntaxKind::Number,
            _ => return,
        };
        emit(end - word.len() as u64 - u64::from(signed)..end, kind);
    }

    /// 从 start 对应的连续投影块生成区间。只有有限长度的布尔值和特殊浮点值需要等到词尾。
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
                        b'#' => {
                            self.mode = Mode::Comment;
                            continue;
                        }
                        b'\r' | b'\n' => {
                            self.position = if self.containers.is_empty() || self.containers.flag()
                            {
                                Position::Key
                            } else {
                                Position::Value
                            };
                        }
                        b'=' => self.position = Position::Value,
                        b'[' if self.position == Position::Key && self.containers.is_empty() => {
                            self.position = Position::Header
                        }
                        b'[' if self.position == Position::Value => self.containers.push(false),
                        b'{' if self.position == Position::Value => {
                            self.containers.push(true);
                            self.position = Position::Key;
                        }
                        b'}' | b']' if self.position != Position::Header => {
                            self.containers.pop();
                            self.position = Position::Value;
                        }
                        b',' => {
                            self.position = if self.containers.flag() {
                                Position::Key
                            } else {
                                Position::Value
                            }
                        }
                        b'"' | b'\'' => {
                            let kind = match self.position {
                                Position::Key => SyntaxKind::Property,
                                Position::Header => SyntaxKind::Type,
                                Position::Value => SyntaxKind::String,
                            };
                            emit(at..at + 1, kind);
                            self.mode = if self.position == Position::Value {
                                Mode::Opening {
                                    quote: byte,
                                    count: 1,
                                    kind,
                                }
                            } else {
                                Mode::Quoted {
                                    quote: byte,
                                    triple: false,
                                    matched: 0,
                                    escaped: false,
                                    kind,
                                }
                            };
                        }
                        byte if self.position != Position::Value && bare(byte) => {
                            i += bytes[i..].iter().take_while(|&&b| bare(b)).count();
                            let kind = if self.position == Position::Header {
                                SyntaxKind::Type
                            } else {
                                SyntaxKind::Property
                            };
                            emit(at..start + i as u64, kind);
                            continue;
                        }
                        b'+' | b'-' if self.position == Position::Value => self.mode = Mode::Sign,
                        b'0'..=b'9' => {
                            self.mode = Mode::Number;
                            continue;
                        }
                        byte if byte.is_ascii_alphabetic() && self.position == Position::Value => {
                            self.mode = Mode::Word {
                                prefix: WordPrefix::default(),
                                signed: false,
                            };
                            continue;
                        }
                        _ => {}
                    }
                    i += 1;
                }
                Mode::Comment => {
                    i += scan_line_comment(&bytes[i..], at, &mut emit);
                    if i < bytes.len() {
                        self.mode = Mode::Code;
                    }
                }
                Mode::Sign => {
                    if byte.is_ascii_digit() {
                        emit(at - 1..at, SyntaxKind::Number);
                        self.mode = Mode::Number;
                    } else if matches!(byte, b'i' | b'n') {
                        self.mode = Mode::Word {
                            prefix: WordPrefix::default(),
                            signed: true,
                        };
                    } else {
                        self.mode = Mode::Code;
                    }
                }
                Mode::Number => {
                    // 日期时间和不同进制共享数字色；井号、引号和结构分隔符在当前字节停止。
                    let count = bytes[i..]
                        .iter()
                        .take_while(|&&b| {
                            b.is_ascii_hexdigit()
                                || matches!(
                                    b,
                                    b'x' | b'o'
                                        | b'_'
                                        | b'.'
                                        | b'+'
                                        | b'-'
                                        | b':'
                                        | b'T'
                                        | b't'
                                        | b'Z'
                                        | b'z'
                                )
                        })
                        .count();
                    i += count;
                    if count > 0 {
                        emit(at..start + i as u64, SyntaxKind::Number);
                    }
                    if i < bytes.len() {
                        self.mode = Mode::Code;
                    }
                }
                Mode::Word { prefix, .. } => {
                    let count = bytes[i..]
                        .iter()
                        .take_while(|&&b| bare(b) || !b.is_ascii())
                        .count();
                    prefix.extend(&bytes[i..i + count]);
                    i += count;
                    if i < bytes.len() {
                        self.finish_word(start + i as u64, &mut emit);
                    }
                }
                Mode::Opening { quote, count, kind } => {
                    if byte == *quote {
                        *count += 1;
                        emit(at..at + 1, *kind);
                        i += 1;
                        if *count < 3 {
                            continue;
                        }
                    } else if *count == 2 {
                        self.mode = Mode::Code;
                        continue;
                    }
                    self.mode = Mode::Quoted {
                        quote: *quote,
                        triple: *count == 3,
                        matched: 0,
                        escaped: false,
                        kind: *kind,
                    };
                }
                Mode::Quoted {
                    quote,
                    triple,
                    matched,
                    escaped,
                    kind,
                } => {
                    let mut finished = false;
                    while let Some(&next) = bytes.get(i) {
                        if !*triple && matches!(next, b'\r' | b'\n') {
                            finished = true;
                            break;
                        }
                        i += 1;
                        if !*escaped && next == *quote {
                            *matched += 1;
                            if !*triple || *matched == 3 {
                                finished = true;
                                break;
                            }
                        } else {
                            *matched = 0;
                        }
                        *escaped = !*escaped && *quote == b'"' && next == b'\\';
                    }
                    if at < start + i as u64 {
                        emit(at..start + i as u64, *kind);
                    }
                    if finished {
                        // TOML 允许在结束的三引号前直接放一到两个同种引号。
                        self.mode = if *triple {
                            Mode::AfterTriple {
                                quote: *quote,
                                remaining: 2,
                            }
                        } else {
                            Mode::Code
                        };
                    }
                }
                Mode::AfterTriple { quote, remaining } => {
                    if byte == *quote {
                        emit(at..at + 1, SyntaxKind::String);
                        i += 1;
                        *remaining -= 1;
                    } else {
                        *remaining = 0;
                    }
                    if *remaining == 0 {
                        self.mode = Mode::Code;
                    }
                }
            }
        }
        if eof && matches!(self.mode, Mode::Word { .. }) {
            self.finish_word(start + i as u64, &mut emit);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{SyntaxKind::*, SyntaxLanguage, tests::assert_chunk_colors};

    #[test]
    fn headers_inline_tables_and_arrays_restore_the_correct_key_context() {
        assert_chunk_colors(
            SyntaxLanguage::Toml,
            &[
                ("[[", None),
                ("package", Some(Type)),
                (".", None),
                ("'a.b'", Some(Type)),
                ("]]\r\n", None),
                ("\"我的键\"", Some(Property)),
                (".", None),
                ("list", Some(Property)),
                (" = [\n { ", None),
                ("name", Some(Property)),
                (" = ", None),
                ("'使用#符号'", Some(String)),
                (", ", None),
                ("tags", Some(Property)),
                (" = [", None),
                ("true", Some(Literal)),
                (", ", None),
                ("false", Some(Literal)),
                ("] }, ", None),
                ("+inf", Some(Number)),
                (", ", None),
                ("0b1101", Some(Number)),
                ("] ", None),
                ("# 备注", Some(Comment)),
                ("\n", None),
                ("when", Some(Property)),
                (" = ", None),
                ("1979-05-27T07:32:00Z", Some(Number)),
            ],
        );
    }

    #[test]
    fn literal_and_basic_multiline_quotes_ignore_comments_and_recover() {
        assert_chunk_colors(
            SyntaxLanguage::Toml,
            &[
                ("a", Some(Property)),
                (" = ", None),
                ("\"\"\"one\\\"\"\"#\n二\"\"\"\"", Some(String)),
                ("\n", None),
                ("b", Some(Property)),
                (" = ", None),
                ("'''a\\#\r\nb'''''", Some(String)),
                ("\n", None),
                ("c", Some(Property)),
                (" = ", None),
                ("'unfinished", Some(String)),
                ("\n", None),
                ("bad", Some(Property)),
                (" = trueish\n", None),
                ("d", Some(Property)),
                (" = ", None),
                ("\"\"", Some(String)),
            ],
        );
    }
}
