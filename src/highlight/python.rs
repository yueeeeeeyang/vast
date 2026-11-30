//! Python 词法状态仅保留有限的单词前缀和引号状态，长字符串与长注释可逐块交付。

use super::{SyntaxKind, word::WordPrefix};
use memchr::memchr2;
use std::ops::Range;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct PythonLexer {
    mode: Mode,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum Mode {
    #[default]
    Code,
    Word(WordPrefix<LONGEST_WORD>),
    ExpectName(SyntaxKind),
    Name(SyntaxKind),
    Number(Number),
    Dots(u8),
    Comment,
    Opening {
        quote: u8,
        count: u8,
    },
    String(StringBody),
}

const LONGEST_WORD: usize = b"NotImplemented".len();

/// 延迟到词尾区分普通标识符、保留字和紧邻引号的字符串前缀。
fn finish_word(
    prefix: &WordPrefix<LONGEST_WORD>,
    end: u64,
    next: Option<u8>,
    emit: &mut impl FnMut(Range<u64>, SyntaxKind),
) -> Mode {
    let Some(word) = prefix.as_bytes() else {
        return Mode::Code;
    };
    let kind = match word {
        b"False" | b"None" | b"True" | b"NotImplemented" | b"Ellipsis" | b"__debug__" => {
            SyntaxKind::Literal
        }
        b"and" | b"as" | b"assert" | b"async" | b"await" | b"break" | b"class" | b"continue"
        | b"def" | b"del" | b"elif" | b"else" | b"except" | b"finally" | b"for" | b"from"
        | b"global" | b"if" | b"import" | b"in" | b"is" | b"lambda" | b"nonlocal" | b"not"
        | b"or" | b"pass" | b"raise" | b"return" | b"try" | b"while" | b"with" | b"yield"
        | b"match" | b"case" => SyntaxKind::Keyword,
        b"bool" | b"bytearray" | b"bytes" | b"complex" | b"dict" | b"float" | b"frozenset"
        | b"int" | b"list" | b"memoryview" | b"object" | b"range" | b"set" | b"slice" | b"str"
        | b"tuple" | b"type" => SyntaxKind::Type,
        _ if matches!(next, Some(b'\'' | b'"')) && is_string_prefix(word) => SyntaxKind::String,
        _ => return Mode::Code,
    };
    emit(end - word.len() as u64..end, kind);
    match word {
        b"def" => Mode::ExpectName(SyntaxKind::Function),
        b"class" => Mode::ExpectName(SyntaxKind::Type),
        _ => Mode::Code,
    }
}

fn is_string_prefix(word: &[u8]) -> bool {
    match word {
        [single] => matches!(
            single.to_ascii_lowercase(),
            b'r' | b'u' | b'b' | b'f' | b't'
        ),
        [first, last] => matches!(
            (first.to_ascii_lowercase(), last.to_ascii_lowercase()),
            (b'r', b'b' | b'f' | b't') | (b'b' | b'f' | b't', b'r')
        ),
        _ => false,
    }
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Number {
    Zero,
    Decimal,
    Hex,
    Octal,
    Binary,
    Fraction,
    ExponentStart,
    Exponent,
    Imaginary,
}

impl Number {
    /// 仅在指数标记后接受符号，使算术表达式的运算符保留正文色。
    fn next(self, byte: u8) -> Option<Self> {
        use Number::*;
        Some(match (self, byte) {
            (Zero, b'x' | b'X') => Hex,
            (Zero, b'o' | b'O') => Octal,
            (Zero, b'b' | b'B') => Binary,
            (Zero | Decimal, b'0'..=b'9' | b'_') => Decimal,
            (Hex, _) if byte.is_ascii_hexdigit() || byte == b'_' => Hex,
            (Octal, b'0'..=b'7' | b'_') => Octal,
            (Binary, b'0'..=b'1' | b'_') => Binary,
            (Zero | Decimal, b'.') | (Fraction, b'0'..=b'9' | b'_') => Fraction,
            (Zero | Decimal | Fraction, b'e' | b'E') => ExponentStart,
            (ExponentStart, b'+' | b'-') | (ExponentStart | Exponent, b'0'..=b'9' | b'_') => {
                Exponent
            }
            (Zero | Decimal | Fraction | Exponent, b'j' | b'J') => Imaginary,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct StringBody {
    quote: u8,
    delimiter_width: u8,
    closing_quotes: u8,
    escaped: bool,
    escaped_cr: bool,
}

impl StringBody {
    fn new(quote: u8, delimiter_width: u8) -> Self {
        Self {
            quote,
            delimiter_width,
            closing_quotes: 0,
            escaped: false,
            escaped_cr: false,
        }
    }

    /// 返回本块属于字符串的长度及其是否结束。转义换行的 CR、LF 可以分别落在两个块中。
    fn consume(&mut self, bytes: &[u8]) -> (usize, bool) {
        for (i, &byte) in bytes.iter().enumerate() {
            if self.escaped_cr {
                self.escaped_cr = false;
                if byte == b'\n' {
                    continue;
                }
            }
            if self.escaped {
                self.escaped = false;
                self.escaped_cr = byte == b'\r';
            } else if byte == self.quote {
                self.closing_quotes += 1;
                if self.closing_quotes == self.delimiter_width {
                    return (i + 1, true);
                }
                continue;
            } else if self.delimiter_width == 1 && matches!(byte, b'\r' | b'\n') {
                return (i, true);
            } else {
                self.escaped = byte == b'\\';
            }
            self.closing_quotes = 0;
        }
        (bytes.len(), false)
    }
}

impl PythonLexer {
    /// 从投影偏移 start 继续扫描，将已确认的非空区间按顺序交给 emit；eof 结清最后一个单词。
    pub(super) fn scan(
        &mut self,
        bytes: &[u8],
        start: u64,
        eof: bool,
        mut emit: impl FnMut(Range<u64>, SyntaxKind),
    ) {
        let mut i = 0;
        while i < bytes.len() {
            let byte = bytes[i];
            let at = start + i as u64;
            match &mut self.mode {
                Mode::Code => match byte {
                    _ if is_identifier_start(byte) => self.mode = Mode::Word(WordPrefix::default()),
                    b'0'..=b'9' => {
                        self.mode = Mode::Number(if byte == b'0' {
                            Number::Zero
                        } else {
                            Number::Decimal
                        });
                        emit(at..at + 1, SyntaxKind::Number);
                        i += 1;
                    }
                    b'.' => {
                        self.mode = Mode::Dots(1);
                        i += 1;
                    }
                    b'#' => self.mode = Mode::Comment,
                    b'\'' | b'"' => {
                        self.mode = Mode::Opening {
                            quote: byte,
                            count: 1,
                        };
                        emit(at..at + 1, SyntaxKind::String);
                        i += 1;
                    }
                    _ => i += 1,
                },
                Mode::ExpectName(kind) => {
                    if matches!(byte, b' ' | b'\t' | 0x0c) {
                        i += 1;
                    } else if is_identifier_start(byte) {
                        self.mode = Mode::Name(*kind);
                    } else {
                        // Python 的注释、换行和标点终止当前声明名的匹配。
                        self.mode = Mode::Code;
                    }
                }
                Mode::Name(kind) => {
                    let count = word_len(&bytes[i..]);
                    if count > 0 {
                        i += count;
                        emit(at..start + i as u64, *kind);
                    }
                    if i < bytes.len() {
                        self.mode = Mode::Code;
                    }
                }
                Mode::Word(word) => {
                    let count = word_len(&bytes[i..]);
                    word.extend(&bytes[i..i + count]);
                    i += count;
                    if let Some(&next) = bytes.get(i) {
                        self.mode = finish_word(word, start + i as u64, Some(next), &mut emit);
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
                    if i < bytes.len() {
                        self.mode = Mode::Code;
                    }
                }
                Mode::Dots(count) => {
                    if byte == b'.' {
                        *count += 1;
                        if *count == 3 {
                            emit(at - 2..at + 1, SyntaxKind::Literal);
                            self.mode = Mode::Code;
                        }
                        i += 1;
                    } else if byte.is_ascii_digit() {
                        emit(at - 1..at, SyntaxKind::Number);
                        self.mode = Mode::Number(Number::Fraction);
                    } else {
                        self.mode = Mode::Code;
                    }
                }
                Mode::Comment => {
                    let rest = &bytes[i..];
                    let count = memchr2(b'\r', b'\n', rest).unwrap_or(rest.len());
                    if count > 0 {
                        emit(at..at + count as u64, SyntaxKind::Comment);
                    }
                    i += count;
                    if i < bytes.len() {
                        self.mode = Mode::Code;
                    }
                }
                Mode::Opening { quote, count } => {
                    if byte == *quote {
                        *count += 1;
                        if *count == 3 {
                            self.mode = Mode::String(StringBody::new(*quote, 3));
                        }
                        emit(at..at + 1, SyntaxKind::String);
                        i += 1;
                    } else if *count == 1 {
                        self.mode = Mode::String(StringBody::new(*quote, 1));
                    } else {
                        self.mode = Mode::Code;
                    }
                }
                Mode::String(body) => {
                    let (count, closed) = body.consume(&bytes[i..]);
                    if count > 0 {
                        emit(at..at + count as u64, SyntaxKind::String);
                        i += count;
                    }
                    if closed {
                        self.mode = Mode::Code;
                    }
                }
            }
        }
        if eof {
            if let Mode::Word(word) = &self.mode {
                finish_word(word, start + bytes.len() as u64, None, &mut emit);
            }
            self.mode = Mode::Code;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::super::{SyntaxLanguage, tests::assert_chunk_colors};

    #[test]
    fn python_strings_numbers_and_words_survive_byte_splits() {
        use SyntaxKind::{Comment, Keyword, Literal, Number, String as Str, Type};
        assert_chunk_colors(
            SyntaxLanguage::Python,
            &[
                ("async", Some(Keyword)),
                (" ", None),
                ("def", Some(Keyword)),
                (" ", None),
                ("定义", Some(SyntaxKind::Function)),
                ("(name: ", None),
                ("str", Some(Type)),
                (") -> ", None),
                ("dict", Some(Type)),
                (":\r\n    ", None),
                ("return", Some(Keyword)),
                (" {", None),
                (r"BR'\'bytes'", Some(Str)),
                (": ", None),
                ("None", Some(Literal)),
                (", ", None),
                ("rf'''{name}\n# 两个引号 '' 也在字符串中'''", Some(Str)),
                (": ", None),
                (".25e+2j", Some(Number)),
                ("+", None),
                ("0xA_B", Some(Number)),
                ("-", None),
                ("0o755", Some(Number)),
                ("*", None),
                ("0b1_0", Some(Number)),
                (", ", None),
                ("...", Some(Literal)),
                (": ", None),
                ("True", Some(Literal)),
                ("} ", None),
                ("# \"return\"", Some(Comment)),
                ("\n xyR", None),
                ("''", Some(Str)),
                (" True值 ", None),
                ("pass", Some(Keyword)),
            ],
        );
    }

    #[test]
    fn declaration_names_stop_at_python_statement_boundaries() {
        use SyntaxKind::{Comment, Function, Keyword, Type};
        assert_chunk_colors(
            SyntaxLanguage::Python,
            &[
                ("class", Some(Keyword)),
                (" ", None),
                ("数据类", Some(Type)),
                (":\n ", None),
                ("def", Some(Keyword)),
                ("\t", None),
                ("计算_123", Some(Function)),
                ("(self): ", None),
                ("return", Some(Keyword)),
                (" 计算_123()\n", None),
                ("def", Some(Keyword)),
                (" ", None),
                ("# name", Some(Comment)),
                ("\nvalue()\n", None),
                ("class", Some(Keyword)),
                ("\r\nname; ", None),
                ("def", Some(Keyword)),
                (" (): pending", None),
            ],
        );
    }

    #[test]
    fn incomplete_literals_recover_at_newlines_and_long_tokens_stay_bounded() {
        use SyntaxKind::{Comment, Keyword, String as Str};
        assert_chunk_colors(
            SyntaxLanguage::Python,
            &[
                ("'unfinished", Some(Str)),
                ("\r\n", None),
                ("if", Some(Keyword)),
                (" ", None),
                ("'line\\\r\nnext'", Some(Str)),
                (": ", None),
                ("'''unterminated\n#", Some(Str)),
            ],
        );
        let block = [b'a'; 4096];
        for (opener, expected) in [
            ("def ", Some(SyntaxKind::Function)),
            ("class ", Some(SyntaxKind::Type)),
            ("prefix_", None),
            ("#", Some(Comment)),
            ("\"\"\"", Some(Str)),
        ] {
            let mut lexer = PythonLexer::default();
            lexer.scan(opener.as_bytes(), 0, false, |_, _| {});
            let mut offset = opener.len() as u64;
            for _ in 0..64 {
                let end = offset + block.len() as u64;
                let mut covered = offset;
                lexer.scan(&block, offset, false, |range, kind| {
                    assert_eq!(Some(kind), expected);
                    assert_eq!(range.start, covered);
                    covered = range.end;
                });
                assert_eq!(covered, if expected.is_some() { end } else { offset });
                offset = end;
            }
        }
    }
}
