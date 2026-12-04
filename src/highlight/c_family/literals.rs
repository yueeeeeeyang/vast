//! C 系列数字和 C++ 原始字符串的分块状态，均不依赖输入文本的长度。

#[derive(Clone, Copy, Debug)]
pub(super) enum Number {
    Zero,
    Digits(u8),
    Fraction(u8),
    ExponentStart,
    Exponent,
    Suffix,
}

impl Number {
    /// 返回消费当前字节后的状态。加减号只有紧跟指数标记时才属于字面量。
    pub(super) fn next(self, byte: u8) -> Option<Self> {
        use Number::*;
        Some(match (self, byte) {
            (Zero, b'x' | b'X') => Digits(16),
            (Zero, b'b' | b'B') => Digits(2),
            (Zero, _) => return Digits(10).next(byte),
            (Digits(base) | Fraction(base), b)
                if (b as char).is_digit(base.into()) || b == b'\'' =>
            {
                self
            }
            (Digits(base @ (10 | 16)), b'.') => Fraction(base),
            (Digits(10) | Fraction(10), b'e' | b'E') | (Digits(16) | Fraction(16), b'p' | b'P') => {
                ExponentStart
            }
            (ExponentStart, b'+' | b'-') | (ExponentStart | Exponent, b'0'..=b'9' | b'\'') => {
                Exponent
            }
            (_, b'f' | b'F' | b'l' | b'L' | b'u' | b'U' | b'z' | b'Z') => Suffix,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct RawString {
    delimiter: [u8; 16],
    len: usize,
    // 遇到右括号后，从此位置继续匹配自定义分隔符以及最后的双引号。
    matched: Option<usize>,
}

impl RawString {
    /// 原始字面量的分隔符最多 16 个基本字符，左括号由调用者消费。
    pub(super) fn push_delimiter(&mut self, byte: u8) -> bool {
        if self.len == self.delimiter.len()
            || !byte.is_ascii_graphic()
            || matches!(byte, b')' | b'\\')
        {
            return false;
        }
        self.delimiter[self.len] = byte;
        self.len += 1;
        true
    }

    /// 跳过原始正文，返回包含闭合标记的消费长度和是否已闭合。
    pub(super) fn consume(&mut self, bytes: &[u8]) -> (usize, bool) {
        let mut i = 0;
        while i < bytes.len() {
            if let Some(n) = self.matched {
                if n < self.len && bytes[i] == self.delimiter[n] {
                    self.matched = Some(n + 1);
                    i += 1;
                    continue;
                }
                self.matched = None;
                if n == self.len && bytes[i] == b'"' {
                    return (i + 1, true);
                }
            }
            let Some(offset) = memchr::memchr(b')', &bytes[i..]) else {
                break;
            };
            i += offset + 1;
            self.matched = Some(0);
        }
        (bytes.len(), false)
    }
}

#[derive(Clone, Debug)]
pub(super) struct Quoted {
    quote: u8,
    escaped: bool,
    last_backslash: bool,
    after_cr: bool,
}

impl Quoted {
    pub(super) fn new(quote: u8) -> Self {
        Self {
            quote,
            escaped: false,
            last_backslash: false,
            after_cr: false,
        }
    }

    /// C 在解释转义之前删除反斜杠和物理换行；连续反斜杠中仅最后一个参与拼行。
    pub(super) fn consume(&mut self, bytes: &[u8]) -> (usize, bool) {
        for (i, &byte) in bytes.iter().enumerate() {
            if self.after_cr {
                self.after_cr = false;
                if byte == b'\n' {
                    continue;
                }
            }
            if matches!(byte, b'\r' | b'\n') {
                if !self.last_backslash {
                    return (i, true);
                }
                self.after_cr = byte == b'\r';
                self.last_backslash = false;
                self.escaped = !self.escaped;
            } else if byte == b'\\' {
                self.last_backslash = true;
                self.escaped = !self.escaped;
            } else {
                if byte == self.quote && !self.escaped {
                    return (i + 1, true);
                }
                self.last_backslash = false;
                self.escaped = false;
            }
        }
        (bytes.len(), false)
    }
}
