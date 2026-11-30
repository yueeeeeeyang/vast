//! Rust 注释可嵌套，原始字符串的结束标记须与开头的井号数量相同。两者都只需保存计数。

use super::{SyntaxKind, word::WordPrefix};
use memchr::{memchr, memchr2};
use std::ops::Range;

#[derive(Clone, Debug, Default)]
pub(super) struct RustLexer {
    mode: Mode,
    expect_name_after_comment: bool,
}

const LONGEST_WORD: usize = b"debug_assert_ne".len();
type Word = WordPrefix<LONGEST_WORD>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WordRole {
    Ordinary,
    Suffix,
    Declaration,
}

#[derive(Clone, Debug, Default)]
enum Mode {
    #[default]
    Code,
    Word {
        prefix: Word,
        role: WordRole,
    },
    Number(Number),
    NumberDot,
    Slash,
    LineComment,
    BlockComment {
        depth: u64,
        previous: u8,
    },
    Quoted {
        quote: u8,
        escaped: bool,
    },
    RawOpening {
        prefix_len: u8,
        hashes: u8,
        is_declaration: bool,
    },
    Raw(RawString),
    Apostrophe {
        units: u8,
        non_ascii: bool,
    },
    Identifier {
        is_function: bool,
    },
    ExpectName,
    MacroBang(u8),
}

fn is_identifier_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || !byte.is_ascii()
}

fn word_len(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .take_while(|&&b| is_identifier_start(b) || b.is_ascii_digit())
        .count()
}

fn is_standard_macro(word: &[u8]) -> bool {
    matches!(
        word,
        b"println"
            | b"print"
            | b"eprintln"
            | b"eprint"
            | b"format"
            | b"format_args"
            | b"vec"
            | b"dbg"
            | b"panic"
            | b"assert"
            | b"assert_eq"
            | b"assert_ne"
            | b"debug_assert"
            | b"debug_assert_eq"
            | b"debug_assert_ne"
            | b"matches"
            | b"todo"
            | b"unreachable"
            | b"unimplemented"
            | b"write"
            | b"writeln"
    )
}

fn is_numeric_type(word: &[u8]) -> bool {
    matches!(
        word,
        b"u8"
            | b"i8"
            | b"u16"
            | b"i16"
            | b"u32"
            | b"i32"
            | b"u64"
            | b"i64"
            | b"u128"
            | b"i128"
            | b"usize"
            | b"isize"
            | b"f32"
            | b"f64"
    )
}

/// 普通词在后继字符确定后分类，以便区别同名标识符、字面量前缀和原始标识符。
fn finish_word(
    word: &Word,
    role: WordRole,
    end: u64,
    next: Option<u8>,
    emit: &mut impl FnMut(Range<u64>, SyntaxKind),
) -> Mode {
    let Some(word) = word.as_bytes() else {
        return Mode::Code;
    };
    let kind = match word {
        _ if role == WordRole::Suffix && is_numeric_type(word) => SyntaxKind::Number,
        _ if role == WordRole::Suffix => return Mode::Code,
        _ if next == Some(b'!') && is_standard_macro(word) => {
            return Mode::MacroBang(word.len() as u8);
        }
        b"r" | b"br" | b"cr" if matches!(next, Some(b'#' | b'"')) => {
            return Mode::RawOpening {
                prefix_len: word.len() as u8,
                hashes: 0,
                is_declaration: role == WordRole::Declaration,
            };
        }
        b"b" if next == Some(b'\'') => SyntaxKind::String,
        b"b" | b"c" if next == Some(b'"') => SyntaxKind::String,
        b"as" | b"async" | b"await" | b"break" | b"const" | b"continue" | b"crate" | b"dyn"
        | b"else" | b"enum" | b"extern" | b"fn" | b"for" | b"if" | b"impl" | b"in" | b"let"
        | b"loop" | b"match" | b"mod" | b"move" | b"mut" | b"pub" | b"ref" | b"return"
        | b"self" | b"static" | b"struct" | b"super" | b"trait" | b"type" | b"unsafe" | b"use"
        | b"where" | b"while" | b"yield" | b"try" | b"gen" | b"union" | b"macro_rules" => {
            SyntaxKind::Keyword
        }
        b"true" | b"false" => SyntaxKind::Literal,
        b"Self" => SyntaxKind::Type,
        _ if role == WordRole::Declaration => SyntaxKind::Function,
        b"bool" | b"char" | b"str" | b"String" | b"Vec" | b"Option" | b"Result" => SyntaxKind::Type,
        _ if is_numeric_type(word) => SyntaxKind::Type,
        _ => return Mode::Code,
    };
    emit(end - word.len() as u64..end, kind);
    if word == b"fn" {
        Mode::ExpectName
    } else {
        Mode::Code
    }
}

#[derive(Clone, Copy, Debug)]
enum Number {
    Zero,
    Decimal,
    Hex,
    Binary,
    Octal,
    Fraction,
    ExponentStart,
    Exponent,
}

impl Number {
    fn next(self, byte: u8) -> Option<Self> {
        use Number::*;
        Some(match (self, byte) {
            (Zero, b'x') => Hex,
            (Zero, b'b') => Binary,
            (Zero, b'o') => Octal,
            (Zero | Decimal, b'0'..=b'9' | b'_') => Decimal,
            (Binary, b'0' | b'1' | b'_') => Binary,
            (Octal, b'0'..=b'7' | b'_') => Octal,
            (Hex, _) if byte.is_ascii_hexdigit() || byte == b'_' => Hex,
            (Fraction, b'0'..=b'9' | b'_') => Fraction,
            (Zero | Decimal | Fraction, b'e' | b'E') => ExponentStart,
            (ExponentStart, b'+' | b'-') | (ExponentStart | Exponent, b'0'..=b'9' | b'_') => {
                Exponent
            }
            _ => return None,
        })
    }
}

#[derive(Clone, Debug)]
struct RawString {
    hashes: u8,
    pending_hashes: Option<u8>,
}

impl RawString {
    /// 直接跳到双引号，只对可能成为结束标记的井号计数，跨块继续比较。
    fn consume(&mut self, bytes: &[u8]) -> (usize, bool) {
        let mut i = 0;
        while i < bytes.len() {
            if let Some(count) = &mut self.pending_hashes {
                if bytes[i] == b'#' {
                    i += 1;
                    *count += 1;
                    if *count == self.hashes {
                        return (i, true);
                    }
                    continue;
                }
                self.pending_hashes = None;
            }
            let Some(next) = memchr(b'"', &bytes[i..]) else {
                break;
            };
            i += next + 1;
            if self.hashes == 0 {
                return (i, true);
            }
            self.pending_hashes = Some(0);
        }
        (bytes.len(), false)
    }
}

impl RustLexer {
    /// 从投影偏移 start 续扫，把已确定的范围按顺序交给 emit。eof 结清需要前看的词尾。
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
                    _ if is_identifier_start(byte) => {
                        self.mode = Mode::Word {
                            prefix: Word::default(),
                            role: WordRole::Ordinary,
                        }
                    }
                    b'0'..=b'9' => {
                        self.mode = Mode::Number(if byte == b'0' {
                            Number::Zero
                        } else {
                            Number::Decimal
                        });
                        emit(at..at + 1, SyntaxKind::Number);
                        i += 1;
                    }
                    b'/' => {
                        self.mode = Mode::Slash;
                        i += 1;
                    }
                    b'"' => {
                        self.mode = Mode::Quoted {
                            quote: byte,
                            escaped: false,
                        };
                        emit(at..at + 1, SyntaxKind::String);
                        i += 1;
                    }
                    b'\'' => {
                        self.mode = Mode::Apostrophe {
                            units: 0,
                            non_ascii: false,
                        };
                        i += 1;
                    }
                    _ => i += 1,
                },
                Mode::Word { prefix, role } => {
                    let count = word_len(&bytes[i..]);
                    let prior_len = prefix.as_bytes().map_or(0, <[u8]>::len);
                    prefix.extend(&bytes[i..i + count]);
                    i += count;
                    // 超出最长保留字后，声明名已无歧义，后续所有块都能立即交付。
                    if *role == WordRole::Declaration && prefix.as_bytes().is_none() {
                        emit(
                            at - prior_len as u64..start + i as u64,
                            SyntaxKind::Function,
                        );
                        self.mode = Mode::Identifier { is_function: true };
                        continue;
                    }
                    if let Some(&next) = bytes.get(i) {
                        self.mode =
                            finish_word(prefix, *role, start + i as u64, Some(next), &mut emit);
                        if matches!(self.mode, Mode::MacroBang(_)) {
                            i += 1;
                        }
                    }
                }
                Mode::MacroBang(name_len) => {
                    // println!=x 是比较表达式，延迟一个字节再提交宏名与感叹号。
                    if byte != b'=' {
                        emit(at - 1 - u64::from(*name_len)..at, SyntaxKind::Function);
                    }
                    self.mode = Mode::Code;
                }
                Mode::ExpectName => {
                    if byte.is_ascii_whitespace() {
                        i += 1;
                    } else if byte == b'/' {
                        self.expect_name_after_comment = true;
                        self.mode = Mode::Slash;
                        i += 1;
                    } else if is_identifier_start(byte) {
                        self.mode = Mode::Word {
                            prefix: Word::default(),
                            role: WordRole::Declaration,
                        };
                    } else {
                        self.mode = Mode::Code;
                    }
                }
                Mode::Identifier { is_function } => {
                    let n = word_len(&bytes[i..]);
                    i += n;
                    if *is_function && n > 0 {
                        emit(at..start + i as u64, SyntaxKind::Function);
                    }
                    if i < bytes.len() {
                        self.mode = Mode::Code;
                    }
                }
                Mode::Number(number) => {
                    let begin = i;
                    while let Some(next) = bytes.get(i).and_then(|&b| number.next(b)) {
                        *number = next;
                        i += 1;
                    }
                    if i > begin {
                        emit(at..start + i as u64, SyntaxKind::Number);
                    }
                    if let Some(&next) = bytes.get(i) {
                        self.mode =
                            if matches!(number, Number::Zero | Number::Decimal) && next == b'.' {
                                i += 1;
                                Mode::NumberDot
                            } else if is_identifier_start(next) {
                                Mode::Word {
                                    prefix: Word::default(),
                                    role: WordRole::Suffix,
                                }
                            } else {
                                Mode::Code
                            };
                    }
                }
                Mode::NumberDot => {
                    // 范围 1..3 和字段访问 1.max() 中的点属于标点。
                    if byte != b'.' && !is_identifier_start(byte) {
                        emit(at - 1..at, SyntaxKind::Number);
                        self.mode = Mode::Number(Number::Fraction);
                    } else {
                        self.mode = Mode::Code;
                    }
                }
                Mode::Slash => {
                    self.mode = match byte {
                        b'/' => Mode::LineComment,
                        b'*' => Mode::BlockComment {
                            depth: 1,
                            previous: 0,
                        },
                        _ => {
                            self.expect_name_after_comment = false;
                            Mode::Code
                        }
                    };
                    if !matches!(self.mode, Mode::Code) {
                        emit(at - 1..at + 1, SyntaxKind::Comment);
                        i += 1;
                    }
                }
                Mode::LineComment => {
                    i += memchr2(b'\r', b'\n', &bytes[i..]).unwrap_or(bytes.len() - i);
                    if at < start + i as u64 {
                        emit(at..start + i as u64, SyntaxKind::Comment);
                    }
                    if i < bytes.len() {
                        self.mode = if std::mem::take(&mut self.expect_name_after_comment) {
                            Mode::ExpectName
                        } else {
                            Mode::Code
                        };
                    }
                }
                Mode::BlockComment { depth, previous } => {
                    while i < bytes.len() {
                        let Some(skip) = memchr2(b'/', b'*', &bytes[i..]) else {
                            *previous = 0;
                            i = bytes.len();
                            break;
                        };
                        if skip > 0 {
                            *previous = 0;
                        }
                        i += skip + 1;
                        let current = bytes[i - 1];
                        match (*previous, current) {
                            (b'/', b'*') => {
                                *depth += 1;
                                *previous = 0;
                            }
                            (b'*', b'/') => {
                                *depth -= 1;
                                if *depth == 0 {
                                    self.mode =
                                        if std::mem::take(&mut self.expect_name_after_comment) {
                                            Mode::ExpectName
                                        } else {
                                            Mode::Code
                                        };
                                    break;
                                }
                                *previous = 0;
                            }
                            _ => *previous = current,
                        }
                    }
                    emit(at..start + i as u64, SyntaxKind::Comment);
                }
                Mode::RawOpening {
                    prefix_len,
                    hashes,
                    is_declaration,
                } => {
                    if byte == b'#' && *hashes < u8::MAX {
                        *hashes += 1;
                        i += 1;
                    } else if byte == b'"' {
                        emit(
                            at - u64::from(*prefix_len) - u64::from(*hashes)..at + 1,
                            SyntaxKind::String,
                        );
                        self.mode = Mode::Raw(RawString {
                            hashes: *hashes,
                            pending_hashes: None,
                        });
                        i += 1;
                    } else if *prefix_len == 1 && *hashes == 1 && is_identifier_start(byte) {
                        if *is_declaration {
                            emit(at - 2..at, SyntaxKind::Function);
                        }
                        self.mode = Mode::Identifier {
                            is_function: *is_declaration,
                        };
                    } else {
                        self.mode = Mode::Code;
                    }
                }
                Mode::Raw(raw) => {
                    let (n, closed) = raw.consume(&bytes[i..]);
                    i += n;
                    emit(at..start + i as u64, SyntaxKind::String);
                    if closed {
                        self.mode = Mode::Code;
                    }
                }
                Mode::Quoted { quote, escaped } => {
                    let begin = i;
                    while let Some(&b) = bytes.get(i) {
                        if *quote == b'\'' && matches!(b, b'\r' | b'\n') {
                            self.mode = Mode::Code;
                            break;
                        }
                        i += 1;
                        if *escaped {
                            *escaped = false;
                        } else if b == b'\\' {
                            *escaped = true;
                        } else if b == *quote {
                            self.mode = Mode::Code;
                            break;
                        }
                    }
                    if i > begin {
                        emit(at..start + i as u64, SyntaxKind::String);
                    }
                }
                Mode::Apostrophe { units, non_ascii } => {
                    // 一枚非 ASCII 标量在现有投影中最多占四个单位。不确定时推迟区分字符和生命周期。
                    if *units == 0 && byte == b'\\' {
                        emit(at - 1..at + 1, SyntaxKind::String);
                        self.mode = Mode::Quoted {
                            quote: b'\'',
                            escaped: true,
                        };
                        i += 1;
                    } else if *units > 0 && byte == b'\'' {
                        emit(at - 1 - u64::from(*units)..at + 1, SyntaxKind::String);
                        self.mode = Mode::Code;
                        i += 1;
                    } else if (*units == 0 && !matches!(byte, b'\r' | b'\n' | b'\''))
                        || (*non_ascii && !byte.is_ascii() && *units < 4)
                    {
                        *non_ascii = !byte.is_ascii();
                        *units += 1;
                        i += 1;
                    } else if is_identifier_start(byte) || byte.is_ascii_digit() {
                        self.mode = Mode::Identifier { is_function: false };
                    } else {
                        self.mode = Mode::Code;
                    }
                }
            }
        }
        if eof {
            let end = start + bytes.len() as u64;
            match &self.mode {
                Mode::Word { prefix, role } => {
                    finish_word(prefix, *role, end, None, &mut emit);
                }
                Mode::NumberDot => emit(end - 1..end, SyntaxKind::Number),
                Mode::MacroBang(len) => emit(end - 1 - u64::from(*len)..end, SyntaxKind::Function),
                _ => {}
            }
            *self = Self::default();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{SyntaxLanguage, tests::assert_chunk_colors};
    use super::*;

    #[test]
    fn rust_types_lifetimes_comments_and_literals_survive_byte_splits() {
        use SyntaxKind::{Comment, Keyword, Literal, Number, String as Str, Type};
        assert_chunk_colors(
            SyntaxLanguage::Rust,
            &[
                ("fn", Some(Keyword)),
                (" ", None),
                ("sample", Some(SyntaxKind::Function)),
                ("<'a, 'static>(x: &'a ", None),
                ("str", Some(Type)),
                (") -> ", None),
                ("u128", Some(Type)),
                (" { ", None),
                ("/* outer /* inner */ still outer */", Some(Comment)),
                (" ", None),
                ("let", Some(Keyword)),
                (" r#type = ", None),
                ("br##\"text \"# 中国\"##", Some(Str)),
                ("; ", None),
                ("r\"#word\"", Some(Str)),
                ("; ", None),
                ("b\"bytes\"", Some(Str)),
                ("; ", None),
                ("// '\\' 末尾 /", Some(Comment)),
                ("\r\n", None),
                ("'界'", Some(Str)),
                (" ", None),
                ("'🦀'", Some(Str)),
                (" ", None),
                (r"b'\x41'", Some(Str)),
                (" ", None),
                (r"'\u{1f980}'", Some(Str)),
                (" ", None),
                (r"'\''", Some(Str)),
                (" ", None),
                ("true", Some(Literal)),
                ("; ", None),
                ("0xff_u8", Some(Number)),
                (" + ", None),
                ("0b10usize", Some(Number)),
                (" * ", None),
                ("0o7", Some(Number)),
                ("..=", None),
                ("10", Some(Number)),
                (".max(", None),
                ("2.5e-2f64", Some(Number)),
                (") } ", None),
                ("42.", Some(Number)),
            ],
        );
    }

    #[test]
    fn rust_declaration_names_and_standard_macro_calls_require_token_boundaries() {
        use SyntaxKind::{Comment, Function, Keyword, Type};
        assert_chunk_colors(
            SyntaxLanguage::Rust,
            &[
                ("fn", Some(Keyword)),
                (" ", None),
                ("/*fn*/", Some(Comment)),
                (" ", None),
                ("// name", Some(Comment)),
                ("\n", None),
                ("计算", Some(Function)),
                ("() { ", None),
                ("println!", Some(Function)),
                ("(); ", None),
                ("format!", Some(Function)),
                (" {}; ", None),
                ("vec!", Some(Function)),
                ("[]; println!=v; println(x); } ", None),
                ("fn", Some(Keyword)),
                (" ", None),
                ("r#type", Some(Function)),
                ("() {} ", None),
                ("fn", Some(Keyword)),
                ("(", None),
                ("usize", Some(Type)),
                (") -> x; ", None),
                ("fn", Some(Keyword)),
                (" / unrelated; ", None),
                ("fn", Some(Keyword)),
                (" ", None),
                ("/* trailing */", Some(Comment)),
                ("; next; ", None),
                ("dbg!", Some(Function)),
            ],
        );
        let block = vec![b'x'; 16384];
        let mut lexer = RustLexer::default();
        lexer.scan(b"fn ", 0, false, |_, _| {});
        let mut end = 3;
        for _ in 0..4 {
            let start = end;
            lexer.scan(&block, start, false, |span, kind| {
                assert_eq!(kind, Function);
                assert_eq!(span.start, end);
                end = span.end;
            });
            assert_eq!(end, start + block.len() as u64);
        }
    }

    #[test]
    fn raw_delimiter_supports_all_hashes_and_recovers_from_incomplete_input() {
        use SyntaxKind::{Comment, Keyword, String as Str};
        let hashes = "#".repeat(u8::MAX as usize);
        let raw = format!("cr{hashes}\"part \"{} still inside\"{hashes}", &hashes[1..]);
        assert_chunk_colors(
            SyntaxLanguage::Rust,
            &[
                (&raw, Some(Str)),
                ("; r#where r##name ", None),
                ("fn", Some(Keyword)),
                (" ", None),
                ("f", Some(SyntaxKind::Function)),
                ("() { 'label: ", None),
                ("loop", Some(Keyword)),
                (" {} } ", None),
                ("/* /* closed */ still open", Some(Comment)),
            ],
        );
        assert_chunk_colors(SyntaxLanguage::Rust, &[("r#\"unfinished\r\n//", Some(Str))]);
    }
}
