//! C、C++ 和 Objective-C 共用流式扫描，头文件允许使用三者的声明语法。
mod literals;
mod objc;
mod words;

use super::{
    SyntaxKind, SyntaxLanguage,
    lexical::block_comment,
    word::{WordPrefix, is_identifier_start, word_len},
};
use literals::{Number, Quoted, RawString};
use objc::{ObjcNames, Selector};
use std::ops::Range;

// 这个界限也约束函数名和括号间的空白，确保两者在高亮页的 UTF-16 前看窗口内。
pub(super) const NAME_LOOKAHEAD: u64 = 60;

#[derive(Clone)]
pub(super) struct CFamilyLexer {
    language: SyntaxLanguage,
    mode: Mode,
    role: WordRole,
    objc: Option<ObjcNames>,
    line_start: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum WordRole {
    #[default]
    Ordinary,
    Directive,
    // 名称可被任意多次物理续行分开，只保存判定头文件指令所需的最长拼写。
    DirectiveName(WordPrefix<{ b"include_next".len() }>),
    Header,
    TypeName,
}

#[derive(Clone, Debug, Default)]
enum Mode {
    #[default]
    Code,
    Word(WordPrefix<40>),
    FollowingWord(Range<u64>, Selector),
    Slash,
    LineComment {
        backslash: bool,
    },
    LineCommentCr,
    BlockComment(bool),
    Quoted(Quoted),
    Header,
    RawOpening(RawString),
    Raw(RawString),
    Number(Number),
    Dot,
    At,
    Backslash,
    SplicedCr,
}

impl CFamilyLexer {
    pub(super) fn new(language: SyntaxLanguage) -> Self {
        Self {
            language,
            mode: Mode::Code,
            role: WordRole::Ordinary,
            objc: matches!(
                language,
                SyntaxLanguage::ObjectiveC | SyntaxLanguage::CHeader
            )
            .then(ObjcNames::default),
            line_start: true,
        }
    }

    /// 预处理指令和头文件名都不能越过逻辑行；普通类型声明可在下一行写出名称。
    fn newline(&mut self) {
        self.line_start = true;
        if self.role != WordRole::TypeName {
            self.role = WordRole::Ordinary;
        }
    }

    /// 确认词尾后再判断字面量前缀和调用名。返回是否已消费后继引号。
    fn finish_word(
        &mut self,
        end: u64,
        next: Option<u8>,
        emit: &mut impl FnMut(Range<u64>, SyntaxKind),
    ) -> bool {
        let Mode::Word(prefix) = std::mem::take(&mut self.mode) else {
            return false;
        };
        let role = std::mem::take(&mut self.role);
        let selector = self.objc.as_mut().map(ObjcNames::word).unwrap_or_default();
        let Some(word) = prefix.as_bytes() else {
            return false;
        };
        let start = end - word.len() as u64;
        if let Some(quote @ (b'"' | b'\'')) = next {
            let raw = quote == b'"'
                && matches!(self.language, SyntaxLanguage::Cpp | SyntaxLanguage::CHeader)
                && matches!(word, b"R" | b"LR" | b"uR" | b"UR" | b"u8R");
            if raw || matches!(word, b"L" | b"u" | b"U" | b"u8") {
                emit(start..end + 1, SyntaxKind::String);
                self.mode = if raw {
                    Mode::RawOpening(RawString::default())
                } else {
                    Mode::Quoted(Quoted::new(quote))
                };
                return true;
            }
        }
        if selector.ends_at(next) {
            emit(start..end, SyntaxKind::Function);
            return false;
        }
        if words::declares_type(word, self.language) {
            self.role = WordRole::TypeName;
        }
        let kind = words::classify(word, self.language).or_else(|| {
            if role == WordRole::TypeName {
                Some(SyntaxKind::Type)
            } else if next == Some(b'(') {
                Some(SyntaxKind::Function)
            } else {
                None
            }
        });
        if let Some(kind) = kind {
            emit(start..end, kind);
        } else if next.is_some_and(|b| matches!(b, b' ' | b'\t')) {
            self.mode = Mode::FollowingWord(start..end, selector);
        }
        false
    }

    /// 从指定投影偏移扫描连续字节块，长注释和字符串逐块提交，EOF 时提交末尾单词。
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
                    if let WordRole::DirectiveName(prefix) = &mut self.role {
                        let count = word_len(&bytes[i..]);
                        if count > 0 {
                            prefix.extend(&bytes[i..i + count]);
                            emit(at..at + count as u64, SyntaxKind::Keyword);
                            i += count;
                            continue;
                        }
                        // 保留已拼接的名称，交给公共续行状态跳过反斜杠和 LF 或 CRLF。
                        if byte != b'\\' {
                            self.role = match prefix.as_bytes() {
                                Some(b"include" | b"include_next" | b"import" | b"embed") => {
                                    WordRole::Header
                                }
                                _ => WordRole::Ordinary,
                            };
                        }
                    }
                    match byte {
                        b'\n' | b'\r' => self.newline(),
                        b if b.is_ascii_whitespace() => (),
                        b'/' => self.mode = Mode::Slash,
                        b'\\' => self.mode = Mode::Backslash,
                        b'#' if self.line_start => {
                            self.line_start = false;
                            self.role = WordRole::Directive;
                            emit(at..at + 1, SyntaxKind::Keyword);
                        }
                        b if is_identifier_start(b) => {
                            self.line_start = false;
                            if self.role == WordRole::Directive {
                                self.role = WordRole::DirectiveName(WordPrefix::default());
                            } else {
                                self.mode = Mode::Word(WordPrefix::default());
                            }
                            continue;
                        }
                        _ => {
                            if let Some(objc) = &mut self.objc {
                                objc.punctuation(byte, self.line_start);
                            }
                            self.line_start = false;
                            let role = std::mem::take(&mut self.role);
                            self.mode = match byte {
                                b'0'..=b'9' => {
                                    emit(at..at + 1, SyntaxKind::Number);
                                    Mode::Number(if byte == b'0' {
                                        Number::Zero
                                    } else {
                                        Number::Digits(10)
                                    })
                                }
                                b'\'' | b'"' => {
                                    emit(at..at + 1, SyntaxKind::String);
                                    Mode::Quoted(Quoted::new(byte))
                                }
                                b'<' if role == WordRole::Header => {
                                    emit(at..at + 1, SyntaxKind::String);
                                    Mode::Header
                                }
                                b'@' if matches!(
                                    self.language,
                                    SyntaxLanguage::ObjectiveC | SyntaxLanguage::CHeader
                                ) =>
                                {
                                    Mode::At
                                }
                                b'.' => Mode::Dot,
                                _ => Mode::Code,
                            };
                        }
                    }
                    i += 1;
                }
                Mode::Word(word) => {
                    let count = word_len(&bytes[i..]);
                    word.extend(&bytes[i..i + count]);
                    i += count;
                    if let Some(&next) = bytes.get(i) {
                        i += usize::from(self.finish_word(start + i as u64, Some(next), &mut emit));
                    }
                }
                Mode::FollowingWord(name, selector) => {
                    if at - name.start < NAME_LOOKAHEAD && matches!(byte, b' ' | b'\t') {
                        i += 1;
                        continue;
                    }
                    if (byte == b'(' || selector.ends_at(Some(byte)))
                        && at - name.start < NAME_LOOKAHEAD
                    {
                        emit(name.clone(), SyntaxKind::Function);
                    }
                    self.mode = Mode::Code;
                }
                Mode::At => {
                    self.mode = match byte {
                        b'"' | b'\'' => {
                            emit(at - 1..at + 1, SyntaxKind::String);
                            i += 1;
                            Mode::Quoted(Quoted::new(byte))
                        }
                        b'0'..=b'9' => {
                            emit(at - 1..at, SyntaxKind::Number);
                            Mode::Code
                        }
                        b if is_identifier_start(b) => {
                            let mut word = WordPrefix::default();
                            word.extend(b"@");
                            Mode::Word(word)
                        }
                        _ => Mode::Code,
                    };
                }
                Mode::Slash => {
                    self.mode = match byte {
                        b'/' => Mode::LineComment { backslash: false },
                        b'*' => Mode::BlockComment(false),
                        _ => {
                            self.line_start = false;
                            self.role = WordRole::Ordinary;
                            Mode::Code
                        }
                    };
                    if !matches!(self.mode, Mode::Code) {
                        emit(at - 1..at + 1, SyntaxKind::Comment);
                        i += 1;
                    }
                }
                Mode::LineComment { backslash } => {
                    let count =
                        memchr::memchr2(b'\r', b'\n', &bytes[i..]).unwrap_or(bytes.len() - i);
                    if count > 0 {
                        i += count;
                        *backslash = bytes[i - 1] == b'\\';
                        emit(at..at + count as u64, SyntaxKind::Comment);
                    }
                    if let Some(&newline) = bytes.get(i) {
                        if *backslash {
                            emit(start + i as u64..start + i as u64 + 1, SyntaxKind::Comment);
                            i += 1;
                            *backslash = false;
                            if newline == b'\r' {
                                self.mode = Mode::LineCommentCr;
                            }
                        } else {
                            self.mode = Mode::Code;
                        }
                    }
                }
                Mode::LineCommentCr => {
                    if byte == b'\n' {
                        emit(at..at + 1, SyntaxKind::Comment);
                        i += 1;
                    }
                    self.mode = Mode::LineComment { backslash: false };
                }
                Mode::BlockComment(star) => {
                    let (count, closed) = block_comment(&bytes[i..], star);
                    if memchr::memchr2(b'\r', b'\n', &bytes[i..i + count]).is_some() {
                        self.newline();
                    }
                    i += count;
                    emit(at..at + count as u64, SyntaxKind::Comment);
                    if closed {
                        self.mode = Mode::Code;
                    }
                }
                Mode::Backslash => {
                    self.mode = match byte {
                        b'\r' => {
                            i += 1;
                            Mode::SplicedCr
                        }
                        b'\n' => {
                            i += 1;
                            Mode::Code
                        }
                        _ => {
                            self.line_start = false;
                            self.role = WordRole::Ordinary;
                            Mode::Code
                        }
                    };
                }
                Mode::SplicedCr => {
                    if byte == b'\n' {
                        i += 1;
                    }
                    self.mode = Mode::Code;
                }
                Mode::Quoted(quoted) => {
                    let (count, closed) = quoted.consume(&bytes[i..]);
                    i += count;
                    if count > 0 {
                        emit(at..at + count as u64, SyntaxKind::String);
                    }
                    if closed {
                        self.mode = Mode::Code;
                    }
                }
                Mode::Header => {
                    let end = memchr::memchr3(b'>', b'\r', b'\n', &bytes[i..]);
                    let count =
                        end.map_or(bytes.len() - i, |n| n + usize::from(bytes[i + n] == b'>'));
                    i += count;
                    if count > 0 {
                        emit(at..at + count as u64, SyntaxKind::String);
                    }
                    if end.is_some() {
                        self.mode = Mode::Code;
                    }
                }
                Mode::RawOpening(raw) => {
                    if byte == b'(' || raw.push_delimiter(byte) {
                        emit(at..at + 1, SyntaxKind::String);
                        i += 1;
                        if byte == b'(' {
                            self.mode = Mode::Raw(std::mem::take(raw));
                        }
                    } else {
                        // 未完成的分隔符按普通字符串恢复，避免一个输入中的错误吞掉后续所有行。
                        self.mode = Mode::Quoted(Quoted::new(b'"'));
                    }
                }
                Mode::Raw(raw) => {
                    let (count, closed) = raw.consume(&bytes[i..]);
                    i += count;
                    emit(at..at + count as u64, SyntaxKind::String);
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
                    while let Some(next) = bytes.get(i).and_then(|b| number.next(*b)) {
                        *number = next;
                        i += 1;
                    }
                    if i > (at - start) as usize {
                        emit(at..start + i as u64, SyntaxKind::Number);
                    }
                    if i < bytes.len() {
                        self.mode = Mode::Code;
                    }
                }
            }
        }
        if eof && matches!(self.mode, Mode::Word(_)) {
            self.finish_word(start + bytes.len() as u64, None, &mut emit);
        }
    }
}

#[cfg(test)]
mod tests;
