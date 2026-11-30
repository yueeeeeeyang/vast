//! 对象中的键在起始引号处即可着色，超长的键和值都不需要缓存原文或预读后面的冒号。

use super::SyntaxKind;
use memchr::{memchr2, memmem};
use std::ops::Range;

// 每个检查点固定使用 32 字节区分嵌套容器。超出容量后仍可识别左花括号后的键，
// 对逗号之后不确定的字符串使用正文字符串色，退回可追踪深度后恢复精确分类。
const TRACKED_LEVELS: usize = 256;

#[derive(Clone, Debug)]
pub(super) struct JsonLexer {
    comments: bool,
    mode: Mode,
    object_levels: [u64; TRACKED_LEVELS / u64::BITS as usize],
    depth: u64,
    expects_key: bool,
}

#[derive(Clone, Copy, Debug)]
enum Mode {
    Code,
    String {
        kind: SyntaxKind,
        escaped: bool,
    },
    Word {
        spelling: &'static [u8],
        matched: usize,
    },
    Number(Number),
    Slash,
    LineComment,
    BlockComment {
        star: bool,
    },
}

#[derive(Clone, Copy, Debug)]
enum Number {
    Start,
    Minus,
    Integer,
    DecimalPoint,
    Fraction,
    ExponentMark,
    ExponentSign,
    Exponent,
}

impl Number {
    /// 延迟提交必须后接数字的符号，使截断的负号、小数点和指数保留正文色。
    fn pending(self) -> u64 {
        match self {
            Self::Minus | Self::DecimalPoint | Self::ExponentMark => 1,
            Self::ExponentSign => 2,
            _ => 0,
        }
    }

    fn next(self, byte: u8) -> Option<Self> {
        use Number::*;
        Some(match (self, byte) {
            (Start, b'-') => Minus,
            (Start | Minus | Integer, b'0'..=b'9') => Integer,
            (Integer, b'.') => DecimalPoint,
            (DecimalPoint | Fraction, b'0'..=b'9') => Fraction,
            (Integer | Fraction, b'e' | b'E') => ExponentMark,
            (ExponentMark, b'-' | b'+') => ExponentSign,
            (ExponentMark | ExponentSign | Exponent, b'0'..=b'9') => Exponent,
            _ => return None,
        })
    }
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || !byte.is_ascii()
}

impl JsonLexer {
    /// comments 决定是否识别 JSONC 的两种注释；JSON 与逐行 JSON 共享严格模式。
    pub(super) fn new(comments: bool) -> Self {
        Self {
            comments,
            mode: Mode::Code,
            object_levels: [0; TRACKED_LEVELS / u64::BITS as usize],
            depth: 0,
            expects_key: false,
        }
    }

    /// 定位当前层的对象标志；超深结构继续计数，以便退栈后复用外层信息。
    fn level_bit(&self) -> Option<(usize, u64)> {
        let level = self.depth.checked_sub(1)?;
        (level < TRACKED_LEVELS as u64).then(|| {
            let bits = u64::from(u64::BITS);
            ((level / bits) as usize, 1 << (level % bits))
        })
    }

    /// 从 start 续扫字节块，按源位置输出已确认范围。eof 结清没有后续分隔符的字面量。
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
            match self.mode {
                Mode::Code => {
                    match byte {
                        b'{' | b'[' => {
                            self.depth += 1;
                            self.expects_key = byte == b'{';
                            if let Some((slot, bit)) = self.level_bit() {
                                if self.expects_key {
                                    self.object_levels[slot] |= bit;
                                } else {
                                    self.object_levels[slot] &= !bit;
                                }
                            }
                        }
                        b'}' | b']' => {
                            self.depth = self.depth.saturating_sub(1);
                            self.expects_key = false;
                        }
                        b',' => {
                            self.expects_key = self
                                .level_bit()
                                .is_some_and(|(slot, bit)| self.object_levels[slot] & bit != 0);
                        }
                        b':' => self.expects_key = false,
                        b'"' => {
                            let kind = if self.expects_key {
                                SyntaxKind::Property
                            } else {
                                SyntaxKind::String
                            };
                            self.mode = Mode::String {
                                kind,
                                escaped: false,
                            };
                            self.expects_key = false;
                            emit(at..at + 1, kind);
                        }
                        b'/' if self.comments => self.mode = Mode::Slash,
                        b'-' | b'0'..=b'9' => {
                            self.mode = Mode::Number(Number::Start);
                            continue;
                        }
                        _ if is_word_byte(byte) => {
                            let spelling: &[u8] = match byte {
                                b'f' => b"false",
                                b't' => b"true",
                                b'n' => b"null",
                                _ => b"",
                            };
                            self.mode = Mode::Word {
                                spelling,
                                matched: 0,
                            };
                            continue;
                        }
                        _ => {}
                    }
                    i += 1;
                }
                Mode::String { kind, mut escaped } => {
                    self.mode = loop {
                        let Some(&next) = bytes.get(i) else {
                            break Mode::String { kind, escaped };
                        };
                        if matches!(next, b'\r' | b'\n') {
                            break Mode::Code;
                        }
                        i += 1;
                        if !escaped && next == b'"' {
                            break Mode::Code;
                        }
                        escaped = !escaped && next == b'\\';
                    };
                    if at < start + i as u64 {
                        emit(at..start + i as u64, kind);
                    }
                }
                Mode::Number(mut number) => {
                    let begin = at - number.pending();
                    while let Some(next) = bytes.get(i).and_then(|&b| number.next(b)) {
                        number = next;
                        i += 1;
                    }
                    let end = start + i as u64 - number.pending();
                    if begin < end {
                        emit(begin..end, SyntaxKind::Number);
                    }
                    self.mode = if i < bytes.len() {
                        Mode::Code
                    } else {
                        Mode::Number(number)
                    };
                }
                Mode::Word {
                    mut spelling,
                    mut matched,
                } => {
                    let begin = i;
                    i += bytes[i..].iter().take_while(|&&b| is_word_byte(b)).count();
                    if spelling[matched..].starts_with(&bytes[begin..i]) {
                        matched += i - begin;
                    } else {
                        spelling = b"";
                        matched = 0;
                    }
                    self.mode = Mode::Word { spelling, matched };
                    if i < bytes.len() {
                        self.finish_word(start + i as u64, &mut emit);
                    }
                }
                Mode::Slash => {
                    self.mode = match byte {
                        b'/' => Mode::LineComment,
                        b'*' => Mode::BlockComment { star: false },
                        _ => Mode::Code,
                    };
                    if !matches!(self.mode, Mode::Code) {
                        emit(at - 1..at + 1, SyntaxKind::Comment);
                        i += 1;
                    }
                }
                Mode::LineComment => {
                    let remaining = &bytes[i..];
                    let count = memchr2(b'\r', b'\n', remaining).unwrap_or(remaining.len());
                    i += count;
                    if count != 0 {
                        emit(at..start + i as u64, SyntaxKind::Comment);
                    }
                    if i < bytes.len() {
                        self.mode = Mode::Code;
                    }
                }
                Mode::BlockComment { star } => {
                    let close = if star && byte == b'/' {
                        Some(1)
                    } else {
                        memmem::find(&bytes[i..], b"*/").map(|offset| offset + 2)
                    };
                    i += close.unwrap_or(bytes.len() - i);
                    emit(at..start + i as u64, SyntaxKind::Comment);
                    self.mode = if close.is_some() {
                        Mode::Code
                    } else {
                        Mode::BlockComment {
                            star: bytes[i - 1] == b'*',
                        }
                    };
                }
            }
        }
        if eof {
            self.finish_word(start + i as u64, &mut emit);
        }
    }

    fn finish_word(&mut self, end: u64, emit: &mut impl FnMut(Range<u64>, SyntaxKind)) {
        if let Mode::Word { spelling, matched } = self.mode
            && matched > 0
            && matched == spelling.len()
        {
            emit(end - matched as u64..end, SyntaxKind::Literal);
        }
        self.mode = Mode::Code;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use SyntaxKind::{Comment, Literal, Number, Property, String as Str};

    use super::super::{SyntaxLanguage, tests::assert_chunk_colors};

    #[test]
    fn nested_keys_and_values_keep_their_roles_across_chunks_and_records() {
        assert_chunk_colors(
            SyntaxLanguage::Json,
            &[
                ("{", None),
                (r#""中文\"键""#, Some(Property)),
                (":[", None),
                (r#""/* x */""#, Some(Str)),
                (",", None),
                (r#""text\\\"quoted""#, Some(Str)),
                (",{", None),
                (r#""nested""#, Some(Property)),
                (":", None),
                ("true", Some(Literal)),
                ("},", None),
                ("-27.15e+03", Some(Number)),
                ("],", None),
                (r#""empty""#, Some(Property)),
                (":", None),
                (r#""""#, Some(Str)),
                ("}\n", None),
                (r#""next record""#, Some(Str)),
                ("\r\n[", None),
                ("false", Some(Literal)),
                (",", None),
                ("null", Some(Literal)),
                ("]\n", None),
                ("0", Some(Number)),
                ("\n", None),
                ("null", Some(Literal)),
            ],
        );
    }

    #[test]
    fn comments_only_affect_jsonc_and_preserve_property_context() {
        assert_chunk_colors(
            SyntaxLanguage::Jsonc,
            &[
                ("{", None),
                ("/* \"bad\": [\n */", Some(Comment)),
                (r#""real""#, Some(Property)),
                (": ", None),
                ("// ignored }", Some(Comment)),
                ("\r\n", None),
                ("1", Some(Number)),
                (",", None),
                ("// more", Some(Comment)),
                ("\r", None),
                (r#""next""#, Some(Property)),
                (":", None),
                (r#""// value""#, Some(Str)),
                ("} ", None),
                ("/* open", Some(Comment)),
            ],
        );
        assert_chunk_colors(
            SyntaxLanguage::Json,
            &[("// x\n/* y */ / ", None), ("true", Some(Literal))],
        );
    }

    #[test]
    fn incomplete_strings_numbers_and_unknown_words_recover() {
        assert_chunk_colors(
            SyntaxLanguage::Jsonc,
            &[
                ("-", None),
                (" ", None),
                ("2", Some(Number)),
                ("., ", None),
                ("3", Some(Number)),
                ("e+, ", None),
                ("-0.5E-2", Some(Number)),
                (" / truth TRUE true1 n null后 ", None),
                ("\"unfinished\\", Some(Str)),
                ("\r\n", None),
                ("false", Some(Literal)),
                (" tru", None),
            ],
        );
    }

    #[test]
    fn arbitrary_nesting_and_long_keys_keep_checkpoints_bounded() {
        let mut lexer = JsonLexer::new(false);
        let mut document = "[".repeat(TRACKED_LEVELS + 10);
        document.push_str(&"]".repeat(12));
        document.push_str(",{\"first\": [], \"");
        let next = document.len() as u64;
        lexer.scan(document.as_bytes(), 0, false, |_, _| {});
        let mut resumed = lexer.clone();
        let block = vec![b'a'; 64 * 1024];
        for active in [&mut lexer, &mut resumed] {
            let mut cursor = next;
            active.scan(&block, next, false, |range, kind| {
                assert_eq!(kind, Property);
                assert_eq!(range.start, cursor);
                cursor = range.end;
            });
            assert_eq!(cursor, next + block.len() as u64);
            let mut tail = Vec::new();
            active.scan(br#"":"value"}]"#, cursor, true, |range, kind| {
                super::super::append_span(&mut tail, range, kind);
            });
            assert_eq!(tail.len(), 2);
            assert_eq!(tail[0].range, cursor..cursor + 1);
            assert_eq!(tail[0].kind, Property);
            assert_eq!(tail[1].range, cursor + 2..cursor + 9);
            assert_eq!(tail[1].kind, Str);
        }
    }
}
