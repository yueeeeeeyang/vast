//! 以连续 UTF-8 字节块推进 Java 词法状态。语法标点和关键字均为 ASCII，
//! 非 ASCII 标识符的字节不需要先拼成字符，即使块边界落在中文字符中间也能继续。

mod javadoc;
mod names;

use super::SyntaxKind;
use javadoc::Javadoc;
use memchr::{memchr2, memmem};
use names::{NameContext, Word};
use std::ops::Range;

/// 方法名须等待后面的左括号；页前看与词法器共用这个投影单位预算。
pub(super) const NAME_LOOKAHEAD: u64 = 128;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct JavaLexer {
    mode: Mode,
    context: NameContext,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum Mode {
    #[default]
    Code,
    Word(Word),
    FollowingWord {
        word: Word,
        end: u64,
    },
    LongName(Option<SyntaxKind>),
    AfterNonHyphen,
    Slash,
    Dot,
    Number(Number),
    LineComment,
    BlockCommentStart,
    BlockComment {
        star: bool,
    },
    Javadoc(Javadoc),
    OpeningQuotes(u8),
    Quoted {
        delimiter: u8,
        escaped: bool,
    },
    TextBlock {
        quotes: u8,
        escaped: bool,
    },
}

fn identifier_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || matches!(byte, b'_' | b'$') || !byte.is_ascii()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Number {
    Zero,
    Decimal,
    Binary,
    Hex,
    DecimalFraction,
    HexFraction,
    ExponentStart,
    Exponent,
    Suffixed,
}

impl Number {
    /// 消费数字的一部分。符号只能紧跟指数标记，普通表达式中的加减法须留在词元之外。
    fn next(self, byte: u8) -> Option<Self> {
        use Number::*;
        Some(match (self, byte) {
            (Zero, b'x' | b'X') => Hex,
            (Zero, b'b' | b'B') => Binary,
            (Zero | Decimal, b'0'..=b'9' | b'_') => Decimal,
            (Binary, b'0' | b'1' | b'_') => Binary,
            (Zero | Decimal, b'.') => DecimalFraction,
            (Hex, b'.') => HexFraction,
            (Hex | HexFraction, _) if byte.is_ascii_hexdigit() || byte == b'_' => self,
            (DecimalFraction, b'0'..=b'9' | b'_') => DecimalFraction,
            (Zero | Decimal | DecimalFraction, b'e' | b'E') | (Hex | HexFraction, b'p' | b'P') => {
                ExponentStart
            }
            (ExponentStart, b'+' | b'-') | (ExponentStart | Exponent, b'0'..=b'9' | b'_') => {
                Exponent
            }
            (Zero | Decimal | Binary | Hex, b'l' | b'L') => Suffixed,
            (Zero | Decimal | DecimalFraction | Exponent, b'd' | b'D' | b'f' | b'F') => Suffixed,
            _ => return None,
        })
    }
}

impl JavaLexer {
    /// 从文档位置 start 继续处理本块。结果按位置递增，可以从块前开始，例如刚确认的关键字。
    /// 跨块的字符串及注释每块都交付已知范围；eof 用来结清缺少分隔符的末尾关键字。
    pub(super) fn scan(
        &mut self,
        bytes: &[u8],
        start: u64,
        eof: bool,
        mut emit: impl FnMut(Range<u64>, SyntaxKind),
    ) {
        let mut i = 0;
        while i < bytes.len() {
            let at = start + i as u64;
            let byte = bytes[i];
            match &mut self.mode {
                Mode::Code => match byte {
                    _ if identifier_start(byte) => self.mode = Mode::Word(Word::default()),
                    b'0'..=b'9' => {
                        self.context = NameContext::Ordinary;
                        self.mode = Mode::Number(if byte == b'0' {
                            Number::Zero
                        } else {
                            Number::Decimal
                        });
                        emit(at..at + 1, SyntaxKind::Number);
                        i += 1;
                    }
                    b'/' | b'.' => {
                        self.mode = if byte == b'/' { Mode::Slash } else { Mode::Dot };
                        i += 1;
                    }
                    b'\'' | b'"' => {
                        self.context = NameContext::Ordinary;
                        self.mode = if byte == b'"' {
                            Mode::OpeningQuotes(1)
                        } else {
                            Mode::Quoted {
                                delimiter: byte,
                                escaped: false,
                            }
                        };
                        emit(at..at + 1, SyntaxKind::String);
                        i += 1;
                    }
                    b'@' => {
                        self.context = NameContext::TypePath;
                        i += 1;
                    }
                    _ => {
                        if !byte.is_ascii_whitespace() {
                            self.context = NameContext::Ordinary;
                        }
                        i += 1;
                    }
                },
                Mode::Word(word) => {
                    let room = (NAME_LOOKAHEAD - word.len) as usize;
                    let count = bytes[i..]
                        .iter()
                        .take(room)
                        .take_while(|&&b| identifier_start(b) || b.is_ascii_digit())
                        .count();
                    word.extend(&bytes[i..i + count]);
                    i += count;
                    let end = start + i as u64;
                    if word.len == NAME_LOOKAHEAD {
                        // 名字或间隔超出预算后，按当前已知类别流式交付，避免跨远页回写。
                        let kind = word.finish(end, None, &mut self.context, &mut emit);
                        self.mode = Mode::LongName(kind);
                    } else if let Some(&next) = bytes.get(i) {
                        if next == b'-' && word.spelling() == Some(b"non") {
                            self.mode = Mode::AfterNonHyphen;
                            self.context = NameContext::Ordinary;
                            i += 1;
                        } else if next.is_ascii_whitespace() && !word.after_non_hyphen {
                            self.mode = Mode::FollowingWord {
                                word: std::mem::take(word),
                                end,
                            };
                        } else {
                            word.finish(end, Some(next), &mut self.context, &mut emit);
                            self.mode = Mode::Code;
                        }
                    }
                }
                Mode::FollowingWord { word, end } => {
                    let remaining = NAME_LOOKAHEAD - word.len - (at - *end);
                    let spaces = bytes[i..]
                        .iter()
                        .take(remaining as usize)
                        .take_while(|b| b.is_ascii_whitespace())
                        .count();
                    i += spaces;
                    let exhausted = spaces as u64 == remaining;
                    if exhausted || i < bytes.len() {
                        let next = if exhausted {
                            None
                        } else {
                            bytes.get(i).copied()
                        };
                        word.finish(*end, next, &mut self.context, &mut emit);
                        self.mode = Mode::Code;
                    }
                }
                Mode::LongName(kind) => {
                    let count = bytes[i..]
                        .iter()
                        .take_while(|&&b| identifier_start(b) || b.is_ascii_digit())
                        .count();
                    if count > 0
                        && let Some(kind) = *kind
                    {
                        emit(at..at + count as u64, kind);
                    }
                    i += count;
                    if i < bytes.len() {
                        self.mode = Mode::Code;
                    }
                }
                Mode::AfterNonHyphen => {
                    self.mode = if byte == b's' {
                        Mode::Word(Word::after_non())
                    } else {
                        Mode::Code
                    };
                }
                Mode::Dot => {
                    if byte.is_ascii_digit() {
                        self.context = NameContext::Ordinary;
                        emit(at - 1..at, SyntaxKind::Number);
                        self.mode = Mode::Number(Number::DecimalFraction);
                    } else {
                        self.context = self.context.after_dot();
                        self.mode = Mode::Code;
                    }
                }
                Mode::Number(number) => {
                    let begin = i;
                    while i < bytes.len() {
                        let Some(next) = number.next(bytes[i]) else {
                            break;
                        };
                        *number = next;
                        i += 1;
                    }
                    if i > begin {
                        emit(at..start + i as u64, SyntaxKind::Number);
                    }
                    if i < bytes.len() {
                        self.mode = Mode::Code;
                    }
                }
                Mode::Slash => {
                    self.mode = match byte {
                        b'/' => Mode::LineComment,
                        b'*' => Mode::BlockCommentStart,
                        _ => {
                            self.context = NameContext::Ordinary;
                            Mode::Code
                        }
                    };
                    if !matches!(self.mode, Mode::Code) {
                        emit(at - 1..at + 1, SyntaxKind::Comment);
                        i += 1;
                    }
                }
                Mode::LineComment => {
                    let remaining = &bytes[i..];
                    let count = memchr2(b'\r', b'\n', remaining).unwrap_or(remaining.len());
                    if count > 0 {
                        emit(at..at + count as u64, SyntaxKind::Comment);
                    }
                    i += count;
                    if i < bytes.len() {
                        self.mode = Mode::Code;
                    }
                }
                Mode::BlockCommentStart => {
                    self.mode = if byte == b'*' {
                        emit(at..at + 1, SyntaxKind::Comment);
                        i += 1;
                        Mode::Javadoc(Javadoc::default())
                    } else {
                        Mode::BlockComment { star: false }
                    };
                }
                Mode::Javadoc(doc) => {
                    let (consumed, closed) = doc.scan(&bytes[i..], at, &mut emit);
                    i += consumed;
                    if closed {
                        self.mode = Mode::Code;
                    }
                }
                Mode::BlockComment { star } => {
                    let close = if *star && byte == b'/' {
                        Some(1)
                    } else {
                        memmem::find(&bytes[i..], b"*/").map(|offset| offset + 2)
                    };
                    let count = close.unwrap_or(bytes.len() - i);
                    i += count;
                    emit(at..start + i as u64, SyntaxKind::Comment);
                    if close.is_some() {
                        self.mode = Mode::Code;
                    } else {
                        *star = bytes[i - 1] == b'*';
                    }
                }
                Mode::OpeningQuotes(quotes) => {
                    if byte == b'"' {
                        *quotes += 1;
                        if *quotes == 3 {
                            self.mode = Mode::TextBlock {
                                quotes: 0,
                                escaped: false,
                            };
                        }
                        emit(at..at + 1, SyntaxKind::String);
                        i += 1;
                    } else if *quotes == 1 {
                        self.mode = Mode::Quoted {
                            delimiter: b'"',
                            escaped: false,
                        };
                    } else {
                        self.mode = Mode::Code;
                    }
                }
                Mode::Quoted { delimiter, escaped } => {
                    let begin = i;
                    while let Some(&c) = bytes.get(i) {
                        if matches!(c, b'\r' | b'\n') {
                            self.mode = Mode::Code;
                            break;
                        }
                        i += 1;
                        if *escaped {
                            *escaped = false;
                        } else if c == b'\\' {
                            *escaped = true;
                        } else if c == *delimiter {
                            self.mode = Mode::Code;
                            break;
                        }
                    }
                    if i > begin {
                        emit(at..start + i as u64, SyntaxKind::String);
                    }
                }
                Mode::TextBlock { quotes, escaped } => {
                    while let Some(&c) = bytes.get(i) {
                        i += 1;
                        if c == b'"' && !*escaped {
                            *quotes += 1;
                            if *quotes == 3 {
                                self.mode = Mode::Code;
                                break;
                            }
                        } else {
                            *quotes = 0;
                        }
                        *escaped = c == b'\\' && !*escaped;
                    }
                    emit(at..start + i as u64, SyntaxKind::String);
                }
            }
        }
        if eof {
            match &mut self.mode {
                Mode::Javadoc(doc) => doc.finish(start + bytes.len() as u64, &mut emit),
                Mode::Word(word) => {
                    word.finish(
                        start + bytes.len() as u64,
                        None,
                        &mut self.context,
                        &mut emit,
                    );
                }
                Mode::FollowingWord { word, end } => {
                    word.finish(*end, None, &mut self.context, &mut emit);
                }
                _ => {}
            }
            self.context = NameContext::Ordinary;
            self.mode = Mode::Code;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::super::{SyntaxLanguage, tests::assert_chunk_colors};

    #[test]
    fn java_constructor_signature_and_member_calls_use_distinct_colors() {
        use SyntaxKind::{Function, Keyword, Number, Property, String as Str, Type};
        assert_chunk_colors(
            SyntaxLanguage::Java,
            &[
                ("public", Some(Keyword)),
                (" ", None),
                ("DBConnectionPool", Some(Function)),
                ("(", None),
                ("String", Some(Type)),
                (" poolname, ", None),
                ("String", Some(Type)),
                (" URL) { ", None),
                ("this", Some(Keyword)),
                (".", None),
                ("URL", Some(Property)),
                (" = URL; ", None),
                ("if", Some(Keyword)),
                (" (", None),
                ("this", Some(Keyword)),
                (".", None),
                ("URL", Some(Property)),
                (".", None),
                ("contains", Some(Function)),
                ("(", None),
                ("\"?\"", Some(Str)),
                (")) { ", None),
                ("BasicDataSource", Some(Type)),
                (" ds = ", None),
                ("new", Some(Keyword)),
                (" ", None),
                ("BasicDataSource", Some(Type)),
                ("(); ds.", None),
                ("setMaxOpenPreparedStatements", Some(Function)),
                (" \r\n  (", None),
                ("50", Some(Number)),
                ("); } ", None),
                ("GCONST", Some(Type)),
                (".", None),
                ("propFileBakName", Some(Property)),
                ("; ", None),
                ("GCONST", Some(Type)),
                (".", None),
                ("getConfigFile", Some(Function)),
                ("(); }", None),
            ],
        );
    }

    #[test]
    fn java_type_paths_generics_and_annotations_preserve_plain_variable_names() {
        use SyntaxKind::{Comment, Function, Keyword, Property, String as Str, Type};
        assert_chunk_colors(
            SyntaxLanguage::Java,
            &[
                ("import", Some(Keyword)),
                (" java.util.", None),
                ("List", Some(Type)),
                ("; @demo.", None),
                ("Override", Some(Type)),
                (" ", None),
                ("class", Some(Keyword)),
                (" ", None),
                ("中文", Some(Type)),
                ("<", None),
                ("T", Some(Type)),
                ("> { ", None),
                ("List", Some(Type)),
                ("<", None),
                ("String", Some(Type)),
                ("> ", None),
                ("items", Some(Function)),
                (" () { ", None),
                ("return", Some(Keyword)),
                (" ", None),
                ("new", Some(Keyword)),
                (" ", None),
                ("/* maker() */", Some(Comment)),
                (" demo.", None),
                ("factory", Some(Type)),
                ("<", None),
                ("T", Some(Type)),
                (">(); } ", None),
                ("void", Some(Type)),
                (" ", None),
                ("open", Some(Function)),
                ("() { ", None),
                ("super", Some(Keyword)),
                (".", None),
                ("open", Some(Function)),
                ("(); obj.", None),
                ("open", Some(Property)),
                (" = ", None),
                ("\"obj.fake()\"", Some(Str)),
                ("; } }", None),
            ],
        );
    }

    #[test]
    fn java_name_lookahead_is_bounded_even_across_checkpoints() {
        use SyntaxKind::{Function, Property, Type};
        let gap = " ".repeat(NAME_LOOKAHEAD as usize - 3);
        let too_far = format!("{gap} ");
        let long_field = format!("member{}", "x".repeat(NAME_LOOKAHEAD as usize));
        let long_type = format!("Custom{}", "x".repeat(NAME_LOOKAHEAD as usize));
        assert_chunk_colors(
            SyntaxLanguage::Java,
            &[
                ("obj.", None),
                ("go", Some(Function)),
                (&gap, None),
                ("(); obj.", None),
                ("go", Some(Property)),
                (&too_far, None),
                ("(); obj.", None),
                (&long_field, Some(Property)),
                ("(); ", None),
                (&long_type, Some(Type)),
                (" value;", None),
            ],
        );
    }

    #[test]
    fn java_literals_and_comments_survive_arbitrary_chunk_boundaries() {
        use SyntaxKind::{Comment, Keyword, Literal, Number, String as Str};
        let pieces = [
            ("package", Some(Keyword)),
            (" 中文; ", None),
            ("synchronized", Some(Keyword)),
            (" ", None),
            ("non-sealed", Some(Keyword)),
            (" non-", None),
            ("static", Some(Keyword)),
            (" non-", None),
            ("2", Some(Number)),
            (
                " void变量 _name $class long_identifier_never_a_keyword ",
                None,
            ),
            ("false", Some(Literal)),
            (" / ", None),
            ("null", Some(Literal)),
            (" ", None),
            ("0x1.FeP-2d", Some(Number)),
            ("+", None),
            (".25E+4F", Some(Number)),
            (" / ", None),
            ("0b01_11L", Some(Number)),
            ("-", None),
            ("15", Some(Number)),
            (";", None),
            ("/* 中文 // **/", Some(Comment)),
            ("", None),
            ("\"a\\\"/*b\"", Some(Str)),
            (";", None),
            ("'\\\''", Some(Str)),
            (" ", None),
            ("// \"role\"", Some(Comment)),
            ("\r\n", None),
            (
                "\"\"\"\n// 注释符也是文本 \\\"\"\" \\\\ \n\"\"\"",
                Some(Str),
            ),
            ("; ", None),
            ("\"\"", Some(Str)),
            ("; ", None),
            ("return", Some(Keyword)),
        ];
        assert_chunk_colors(SyntaxLanguage::Java, &pieces);
    }

    #[test]
    fn malformed_literals_recover_at_line_boundaries() {
        use SyntaxKind::{Comment, Keyword, String as Str};
        let expected = [
            ("\"unfinished\\", Some(Str)),
            ("\r\n", None),
            ("class", Some(Keyword)),
            (" ", None),
            ("// x", Some(Comment)),
            ("\r", None),
            ("int", Some(SyntaxKind::Type)),
            (" ", None),
            ("/* unterminated", Some(Comment)),
        ];
        assert_chunk_colors(SyntaxLanguage::Java, &expected);
        for operator in ["/", ".", "/*/", "*/", "//"] {
            let expected = operator
                .starts_with("/*")
                .then_some(Comment)
                .or_else(|| operator.starts_with("//").then_some(Comment));
            assert_chunk_colors(SyntaxLanguage::Java, &[(operator, expected)]);
        }
    }

    #[test]
    fn checkpoints_deliver_long_tokens_before_the_end_of_input() {
        for (opener, kind) in [
            ("/*", Some(SyntaxKind::Comment)),
            ("//", Some(SyntaxKind::Comment)),
            ("\"", Some(SyntaxKind::String)),
            ("\"\"\"\n", Some(SyntaxKind::String)),
            ("0x", Some(SyntaxKind::Number)),
            ("myIdentifier", None),
        ] {
            let block = vec![b'a'; 32 << 10];
            let mut lexer = JavaLexer::default();
            lexer.scan(opener.as_bytes(), 0, false, |_, _| {});
            let start = opener.len() as u64;
            lexer.scan(&block, start, false, |_, _| {});
            let mut resumed = lexer.clone();
            let next = start + block.len() as u64;
            for active in [&mut lexer, &mut resumed] {
                let mut end = next;
                active.scan(&block, next, false, |range, found| {
                    assert_eq!(range.start, end);
                    assert_eq!(Some(found), kind);
                    end = range.end;
                });
                assert_eq!(
                    end,
                    next + if kind.is_some() {
                        block.len() as u64
                    } else {
                        0
                    }
                );
            }
            assert_eq!(lexer, resumed);
        }
    }
}
