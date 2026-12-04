//! Go 原始字符串跨行保留，普通字符串及 rune 在未转义的引号处结束。
use super::{
    SyntaxKind,
    lexical::{Quoted, block_comment},
    scan_line_comment,
    word::{WordPrefix, is_identifier_start, word_len},
};
use std::ops::Range;

#[derive(Clone, Debug, Default)]
pub(super) struct GoLexer {
    mode: Mode,
    declaration: Option<SyntaxKind>,
}

#[derive(Clone, Debug, Default)]
enum Mode {
    #[default]
    Code,
    Slash,
    LineComment,
    BlockComment(bool),
    Raw,
    Quoted(Quoted),
    Word(WordPrefix<32>),
    Name(SyntaxKind),
    Number(Number),
    Dot,
}

#[derive(Clone, Copy, Debug)]
enum Number {
    Zero,
    Digits(u8),
    Fraction(u8),
    ExponentStart,
    Exponent,
    Imaginary,
}

impl Number {
    /// 进制决定可接受的数字和指数标志，虚数后缀之后开始新的词元。
    fn next(self, byte: u8) -> Option<Self> {
        use Number::*;
        Some(match (self, byte) {
            (Zero, b'x' | b'X') => Digits(16),
            (Zero, b'b' | b'B') => Digits(2),
            (Zero, b'o' | b'O') => Digits(8),
            (Zero, _) => return Digits(10).next(byte),
            (Digits(base) | Fraction(base), digit)
                if digit == b'_' || (digit as char).is_digit(base.into()) =>
            {
                self
            }
            (Digits(base @ (10 | 16)), b'.') => Fraction(base),
            (Digits(10) | Fraction(10), b'e' | b'E') | (Digits(16) | Fraction(16), b'p' | b'P') => {
                ExponentStart
            }
            (ExponentStart, b'+' | b'-') | (ExponentStart | Exponent, b'0'..=b'9' | b'_') => {
                Exponent
            }
            (Digits(_) | Fraction(_) | Exponent, b'i') => Imaginary,
            _ => return None,
        })
    }
}

impl GoLexer {
    fn finish_word(
        &mut self,
        end: u64,
        next: Option<u8>,
        emit: &mut impl FnMut(Range<u64>, SyntaxKind),
    ) {
        let Mode::Word(prefix) = std::mem::take(&mut self.mode) else {
            return;
        };
        let Some(word) = prefix.as_bytes() else {
            return;
        };
        let kind = match word {
            b"break" | b"case" | b"chan" | b"const" | b"continue" | b"default" | b"defer"
            | b"else" | b"fallthrough" | b"for" | b"func" | b"go" | b"goto" | b"if" | b"import"
            | b"interface" | b"map" | b"package" | b"range" | b"return" | b"select" | b"struct"
            | b"switch" | b"type" | b"var" => SyntaxKind::Keyword,
            b"bool" | b"byte" | b"complex64" | b"complex128" | b"error" | b"float32"
            | b"float64" | b"int" | b"int8" | b"int16" | b"int32" | b"int64" | b"rune"
            | b"string" | b"uint" | b"uint8" | b"uint16" | b"uint32" | b"uint64" | b"uintptr"
            | b"any" | b"comparable" => SyntaxKind::Type,
            b"true" | b"false" | b"nil" | b"iota" => SyntaxKind::Literal,
            _ if next == Some(b'(') => SyntaxKind::Function,
            _ => return,
        };
        emit(end - word.len() as u64..end, kind);
        self.declaration = match word {
            b"func" => Some(SyntaxKind::Function),
            b"type" => Some(SyntaxKind::Type),
            _ => None,
        };
    }

    /// 从投影偏移 start 续扫，实时交付长注释、名称及原始字符串，EOF 结清待分类的短词。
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
                    self.mode = match byte {
                        b'/' => Mode::Slash,
                        b'"' | b'\'' => {
                            self.declaration = None;
                            emit(at..at + 1, SyntaxKind::String);
                            Mode::Quoted(Quoted::new(byte))
                        }
                        b'\x60' => {
                            self.declaration = None;
                            emit(at..at + 1, SyntaxKind::String);
                            Mode::Raw
                        }
                        b'.' => {
                            self.declaration = None;
                            Mode::Dot
                        }
                        b'0'..=b'9' => {
                            self.declaration = None;
                            emit(at..at + 1, SyntaxKind::Number);
                            Mode::Number(if byte == b'0' {
                                Number::Zero
                            } else {
                                Number::Digits(10)
                            })
                        }
                        _ if is_identifier_start(byte) => {
                            self.mode = self
                                .declaration
                                .take()
                                .map_or_else(|| Mode::Word(WordPrefix::default()), Mode::Name);
                            continue;
                        }
                        _ => {
                            if !byte.is_ascii_whitespace() {
                                self.declaration = None;
                            }
                            Mode::Code
                        }
                    };
                    i += 1;
                }
                Mode::Name(kind) => {
                    i += word_len(&bytes[i..]);
                    if at < start + i as u64 {
                        emit(at..start + i as u64, *kind);
                    }
                    if i < bytes.len() {
                        self.mode = Mode::Code;
                    }
                }
                Mode::Word(prefix) => {
                    let count = word_len(&bytes[i..]);
                    prefix.extend(&bytes[i..i + count]);
                    i += count;
                    if i < bytes.len() {
                        self.finish_word(start + i as u64, Some(bytes[i]), &mut emit);
                    }
                }
                Mode::Slash => {
                    self.mode = match byte {
                        b'/' => Mode::LineComment,
                        b'*' => Mode::BlockComment(false),
                        _ => {
                            self.declaration = None;
                            Mode::Code
                        }
                    };
                    if !matches!(self.mode, Mode::Code) {
                        emit(at - 1..at + 1, SyntaxKind::Comment);
                        i += 1;
                    }
                }
                Mode::LineComment => {
                    i += scan_line_comment(&bytes[i..], at, &mut emit);
                    if i < bytes.len() {
                        self.mode = Mode::Code;
                    }
                }
                Mode::BlockComment(star) => {
                    let (count, closed) = block_comment(&bytes[i..], star);
                    i += count;
                    emit(at..start + i as u64, SyntaxKind::Comment);
                    if closed {
                        self.mode = Mode::Code;
                    }
                }
                Mode::Raw => {
                    let closing = memchr::memchr(b'\x60', &bytes[i..]);
                    i += closing.map_or(bytes.len() - i, |offset| offset + 1);
                    emit(at..start + i as u64, SyntaxKind::String);
                    if closing.is_some() {
                        self.mode = Mode::Code;
                    }
                }
                Mode::Quoted(body) => {
                    let (count, closed) = body.consume(&bytes[i..], false);
                    i += count;
                    if count > 0 {
                        emit(at..start + i as u64, SyntaxKind::String);
                    }
                    if closed {
                        self.mode = Mode::Code;
                    }
                }
                Mode::Dot => {
                    if byte.is_ascii_digit() {
                        emit(at - 1..at, SyntaxKind::Number);
                        self.mode = Mode::Number(Number::Fraction(10));
                    } else {
                        self.mode = Mode::Code;
                    }
                }
                Mode::Number(number) => {
                    while let Some(next) = bytes.get(i).and_then(|byte| number.next(*byte)) {
                        *number = next;
                        i += 1;
                    }
                    if at < start + i as u64 {
                        emit(at..start + i as u64, SyntaxKind::Number);
                    }
                    if i < bytes.len() {
                        self.mode = Mode::Code;
                    }
                }
            }
        }
        if eof && matches!(self.mode, Mode::Word(_)) {
            self.finish_word(start + i as u64, None, &mut emit);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{SyntaxKind::*, SyntaxLanguage, tests::assert_chunk_colors};

    #[test]
    fn declarations_raw_strings_comments_and_numeric_bases_survive_chunk_edges() {
        assert_chunk_colors(
            SyntaxLanguage::Go,
            &[
                ("package", Some(Keyword)),
                (" main\n", None),
                ("type", Some(Keyword)),
                (" ", None),
                ("记录", Some(Type)),
                (" ", None),
                ("struct", Some(Keyword)),
                ("{ s ", None),
                ("string", Some(Type)),
                (" }\n", None),
                ("func", Some(Keyword)),
                (" ", None),
                ("/* 说明 */", Some(Comment)),
                (" ", None),
                ("测试", Some(Function)),
                ("() { ", None),
                ("println", Some(Function)),
                (r#"("#, None),
                ("\x60// 原文\n/*\x60", Some(String)),
                (", ", None),
                (r"'\''", Some(String)),
                (", ", None),
                ("0x1.fp-2i", Some(Number)),
                (" + ", None),
                (".5e2", Some(Number)),
                (" + ", None),
                ("0b101_0", Some(Number)),
                (", ", None),
                ("nil", Some(Literal)),
                (") } ", None),
                ("// 末尾", Some(Comment)),
            ],
        );
    }

    #[test]
    fn unfinished_strings_and_slashes_recover_at_the_next_line() {
        assert_chunk_colors(
            SyntaxLanguage::Go,
            &[
                ("a / ", None),
                ("\"未闭合\\", Some(String)),
                ("\r\n", None),
                ("return", Some(Keyword)),
                (" ", None),
                ("true", Some(Literal)),
                (" / ", None),
                ("/* 尚未结束", Some(Comment)),
            ],
        );
    }
}
