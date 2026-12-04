//! JS、TS 与 TSX 共用词法状态；模板插值、JSX 子节点和属性中的表达式可切回脚本。
#[cfg(test)]
mod tests;
mod tokens;

use super::{
    SyntaxKind, SyntaxLanguage, scan_line_comment,
    word::{WordPrefix, is_identifier_start},
};
use std::ops::Range;
use tokens::{Number, word_kind};

type Word = WordPrefix<32>;
// 纯 JSX 标签或表达式括号按深度计数，只有跨语法嵌套才需要额外的检查点状态。
const MAX_EMBEDDINGS: usize = 64;
const EXTENDS: &[u8] = b"extends";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Region {
    Code,
    TypeArguments,
    Template,
    Children,
    Tag { closing: bool },
}

#[derive(Clone, Debug)]
enum Token {
    Start,
    Word(Word),
    Name(SyntaxKind),
    Number(Number),
    Dot(u8),
    Slash,
    LineComment,
    BlockComment {
        star: bool,
    },
    Quoted {
        quote: u8,
        escaped: bool,
        escaped_cr: bool,
    },
    Regex {
        escaped: bool,
        in_class: bool,
    },
    RegexFlags,
    Sign {
        sign: u8,
        prefix: bool,
    },
    TemplateEscape,
    TemplateDollar,
    Less,
    TagExtends(usize),
    AfterExtends(u8),
}

#[derive(Clone)]
pub(super) struct EcmaLexer {
    language: SyntaxLanguage,
    token: Token,
    region: Region,
    depth: u64,
    parents: Vec<(Region, u64)>,
    expects_operand: bool,
    declared_name: Option<SyntaxKind>,
    member: bool,
}

fn name_start(byte: u8) -> bool {
    is_identifier_start(byte) || byte == b'$'
}

fn name_part(byte: u8) -> bool {
    name_start(byte) || byte.is_ascii_digit()
}

impl EcmaLexer {
    /// 语言决定是否识别类型和 JSX；三个入口使用相同的分块与字节区间约定。
    pub(super) fn new(language: SyntaxLanguage) -> Self {
        Self {
            language,
            token: Token::Start,
            region: Region::Code,
            depth: 0,
            parents: Vec::new(),
            expects_operand: true,
            declared_name: None,
            member: false,
        }
    }

    /// 普通括号只占一个计数。异常深的语言交替在最内层沿用外层规则，保证检查点有界。
    fn enter(&mut self, region: Region) -> bool {
        if self.parents.len() == MAX_EMBEDDINGS {
            return false;
        }
        self.parents.push((self.region, self.depth));
        self.region = region;
        self.depth = 1;
        self.expects_operand = true;
        true
    }

    fn leave(&mut self) {
        (self.region, self.depth) = self.parents.pop().expect("嵌入区域应有返回位置");
        self.expects_operand = false;
    }

    /// 后继括号可以确认调用；点后的保留拼写也按普通成员名处理。
    fn finish_word(
        &mut self,
        word: Option<&[u8]>,
        end: u64,
        next: Option<u8>,
        emit: &mut impl FnMut(Range<u64>, SyntaxKind),
    ) {
        self.token = Token::Start;
        let member = std::mem::take(&mut self.member);
        self.expects_operand = false;
        let Some(word) = word else {
            return;
        };
        let typed = self.language != SyntaxLanguage::JavaScript;
        let kind = if member {
            Some(if next == Some(b'(') {
                SyntaxKind::Function
            } else {
                SyntaxKind::Property
            })
        } else {
            let kind = word_kind(word, typed);
            self.declared_name = match word {
                b"function" => Some(SyntaxKind::Function),
                b"class" | b"new" => Some(SyntaxKind::Type),
                b"type" | b"interface" | b"enum" | b"namespace" if typed => Some(SyntaxKind::Type),
                _ => None,
            };
            self.expects_operand =
                kind == Some(SyntaxKind::Keyword) && !matches!(word, b"this" | b"super");
            kind.or_else(|| (next == Some(b'(')).then_some(SyntaxKind::Function))
        };
        if let Some(kind) = kind {
            emit(end - word.len() as u64..end, kind);
        }
    }

    /// 只在可开始表达式的位置识别 JSX，保留比较运算和类型参数周围的脚本词法。
    fn after_less(&mut self, byte: u8) -> bool {
        let closing = byte == b'/';
        let from_code = self.region == Region::Code;
        self.token = Token::Start;
        if !(name_start(byte) || byte == b'>' || closing && !from_code) {
            return false;
        }
        let tag = Region::Tag { closing };
        if from_code {
            if !self.enter(tag) {
                return false;
            }
        } else {
            self.region = tag;
            if !closing {
                self.depth += 1;
            }
        }
        self.token = Token::Name(SyntaxKind::Type);
        closing
    }

    /// 从投影偏移 start 续扫并按源顺序交付非空着色区间；eof 用于确认最后一个标识符。
    pub(super) fn scan(
        &mut self,
        bytes: &[u8],
        start: u64,
        eof: bool,
        mut emit: impl FnMut(Range<u64>, SyntaxKind),
    ) {
        use SyntaxKind::{Comment, String as Str};
        let mut i = 0;
        while let Some(&byte) = bytes.get(i) {
            let at = start + i as u64;
            match &mut self.token {
                Token::Start => match self.region {
                    Region::Code | Region::TypeArguments => {
                        if name_start(byte) {
                            self.token = match self.declared_name.take() {
                                Some(kind) => {
                                    self.expects_operand = false;
                                    Token::Name(kind)
                                }
                                None => Token::Word(Word::default()),
                            };
                            continue;
                        }
                        if !byte.is_ascii_whitespace() && !matches!(byte, b'/' | b'*') {
                            self.declared_name = None;
                            self.member = false;
                        }
                        match byte {
                            b'/' => self.token = Token::Slash,
                            b'\'' | b'"' => {
                                emit(at..at + 1, Str);
                                self.token = Token::Quoted {
                                    quote: byte,
                                    escaped: false,
                                    escaped_cr: false,
                                };
                                self.expects_operand = false;
                            }
                            b'`' => {
                                emit(at..at + 1, Str);
                                self.enter(Region::Template);
                                self.expects_operand = false;
                            }
                            b'0'..=b'9' => {
                                emit(at..at + 1, SyntaxKind::Number);
                                self.token = Token::Number(if byte == b'0' {
                                    Number::Zero
                                } else {
                                    Number::Decimal
                                });
                                self.expects_operand = false;
                            }
                            b'.' => self.token = Token::Dot(1),
                            b'<' if self.region == Region::TypeArguments => self.depth += 1,
                            b'>' if self.region == Region::TypeArguments => {
                                self.depth -= 1;
                                if self.depth == 0 {
                                    self.leave();
                                }
                            }
                            b'{' | b'}' if self.region == Region::TypeArguments => {}
                            b'<' if self.language == SyntaxLanguage::Tsx
                                && self.expects_operand =>
                            {
                                self.token = Token::Less
                            }
                            b'{' => {
                                if self.depth > 0 {
                                    self.depth += 1;
                                }
                                self.expects_operand = true;
                            }
                            b'}' => {
                                if self.depth == 1 {
                                    self.leave();
                                    if self.region == Region::Template {
                                        emit(at..at + 1, Str);
                                    }
                                } else {
                                    self.depth = self.depth.saturating_sub(1);
                                }
                                self.expects_operand = false;
                            }
                            b'+' | b'-' => {
                                self.token = Token::Sign {
                                    sign: byte,
                                    prefix: self.expects_operand,
                                }
                            }
                            b')' | b']' => self.expects_operand = false,
                            b if b.is_ascii_whitespace() => {}
                            _ => self.expects_operand = true,
                        }
                        i += 1;
                    }
                    Region::Template => {
                        let next = memchr::memchr3(b'`', b'\\', b'$', &bytes[i..]).map(|n| i + n);
                        i = next.map_or(bytes.len(), |n| n + 1);
                        emit(at..start + i as u64, Str);
                        match next.map(|n| bytes[n]) {
                            Some(b'`') => {
                                self.leave();
                            }
                            Some(b'\\') => self.token = Token::TemplateEscape,
                            Some(b'$') => self.token = Token::TemplateDollar,
                            _ => {}
                        }
                    }
                    Region::Children => {
                        let Some(next) = memchr::memchr2(b'<', b'{', &bytes[i..]) else {
                            break;
                        };
                        i += next + 1;
                        if bytes[i - 1] == b'{' {
                            self.enter(Region::Code);
                        } else {
                            self.token = Token::Less;
                        }
                    }
                    Region::Tag { closing } => {
                        match byte {
                            b'<' if !closing => {
                                self.enter(Region::TypeArguments);
                            }
                            b'>' if closing => {
                                self.depth -= 1;
                                if self.depth == 0 {
                                    self.leave();
                                } else {
                                    self.region = Region::Children;
                                }
                            }
                            b'>' => self.region = Region::Children,
                            b'/' => self.region = Region::Tag { closing: true },
                            b'{' => {
                                self.enter(Region::Code);
                            }
                            b'\'' | b'"' => {
                                emit(at..at + 1, Str);
                                self.token = Token::Quoted {
                                    quote: byte,
                                    escaped: false,
                                    escaped_cr: false,
                                };
                            }
                            b',' if self.depth == 1 => {
                                // TSX 泛型箭头函数用尾逗号区分类型参数和元素起始标签。
                                self.leave();
                            }
                            b'e' if self.depth == 1 && !closing => {
                                self.token = Token::TagExtends(0);
                                continue;
                            }
                            b if name_start(b) => {
                                self.token = Token::Name(SyntaxKind::Property);
                                continue;
                            }
                            _ => {}
                        }
                        i += 1;
                    }
                },
                Token::Word(word) => {
                    let count = bytes[i..].iter().take_while(|&&b| name_part(b)).count();
                    word.extend(&bytes[i..i + count]);
                    i += count;
                    if let Some(&next) = bytes.get(i) {
                        let word = std::mem::take(word);
                        self.finish_word(word.as_bytes(), start + i as u64, Some(next), &mut emit);
                    }
                }
                Token::Name(kind) => {
                    let markup = matches!(self.region, Region::Tag { .. });
                    let count = bytes[i..]
                        .iter()
                        .take_while(|&&b| name_part(b) || markup && matches!(b, b'-' | b':' | b'.'))
                        .count();
                    if count > 0 {
                        i += count;
                        emit(at..start + i as u64, *kind);
                    }
                    if i < bytes.len() {
                        self.token = Token::Start;
                    }
                }
                Token::Number(number) => {
                    let begin = i;
                    while let Some(next) = bytes.get(i).and_then(|&b| number.next(b)) {
                        *number = next;
                        i += 1;
                    }
                    if i > begin {
                        emit(at..start + i as u64, SyntaxKind::Number);
                    }
                    if i < bytes.len() {
                        self.token = Token::Start;
                    }
                }
                Token::Dot(count) => {
                    if byte == b'.' {
                        i += 1;
                        *count += 1;
                        if *count == 3 {
                            self.token = Token::Start;
                            self.expects_operand = true;
                        }
                    } else if *count == 1 && byte.is_ascii_digit() {
                        self.token = Token::Number(Number::Fraction);
                        emit(at - 1..at, SyntaxKind::Number);
                        self.expects_operand = false;
                    } else {
                        self.member = *count == 1;
                        self.token = Token::Start;
                    }
                }
                Token::Sign { sign, prefix } => {
                    self.expects_operand = byte != *sign || *prefix;
                    if byte == *sign {
                        i += 1;
                    }
                    self.token = Token::Start;
                }
                Token::Slash => match byte {
                    b'/' | b'*' => {
                        emit(at - 1..at + 1, Comment);
                        self.token = if byte == b'/' {
                            Token::LineComment
                        } else {
                            Token::BlockComment { star: false }
                        };
                        i += 1;
                    }
                    _ if self.expects_operand => {
                        emit(at - 1..at, Str);
                        self.token = Token::Regex {
                            escaped: false,
                            in_class: false,
                        };
                        self.expects_operand = false;
                    }
                    _ => {
                        self.token = Token::Start;
                        self.expects_operand = true;
                    }
                },
                Token::LineComment => {
                    i += scan_line_comment(&bytes[i..], at, &mut emit);
                    if i < bytes.len() {
                        self.token = Token::Start;
                    }
                }
                Token::BlockComment { star } => {
                    while let Some(&b) = bytes.get(i) {
                        i += 1;
                        if *star && b == b'/' {
                            self.token = Token::Start;
                            break;
                        }
                        *star = b == b'*';
                    }
                    emit(at..start + i as u64, Comment);
                }
                Token::Quoted {
                    quote,
                    escaped,
                    escaped_cr,
                } => {
                    let markup = matches!(self.region, Region::Tag { .. });
                    let begin = i;
                    while let Some(&b) = bytes.get(i) {
                        if *escaped_cr {
                            *escaped_cr = false;
                            if b == b'\n' {
                                i += 1;
                                continue;
                            }
                        }
                        if *escaped {
                            *escaped = false;
                            *escaped_cr = b == b'\r';
                        } else if b == *quote {
                            i += 1;
                            self.token = Token::Start;
                            break;
                        } else if !markup {
                            if matches!(b, b'\r' | b'\n') {
                                self.token = Token::Start;
                                break;
                            }
                            *escaped = b == b'\\';
                        }
                        i += 1;
                    }
                    if i > begin {
                        emit(at..start + i as u64, Str);
                    }
                }
                Token::Regex { escaped, in_class } => {
                    let begin = i;
                    while let Some(&b) = bytes.get(i) {
                        if matches!(b, b'\r' | b'\n') {
                            self.token = Token::Start;
                            break;
                        }
                        i += 1;
                        if *escaped {
                            *escaped = false;
                        } else {
                            match b {
                                b'\\' => *escaped = true,
                                b'[' => *in_class = true,
                                b']' => *in_class = false,
                                b'/' if !*in_class => {
                                    self.token = Token::RegexFlags;
                                    break;
                                }
                                _ => {}
                            }
                        }
                    }
                    if i > begin {
                        emit(at..start + i as u64, Str);
                    }
                }
                Token::RegexFlags => {
                    let count = bytes[i..]
                        .iter()
                        .take_while(|&&b| {
                            matches!(b, b'd' | b'g' | b'i' | b'm' | b's' | b'u' | b'v' | b'y')
                        })
                        .count();
                    i += count;
                    if count > 0 {
                        emit(at..start + i as u64, Str);
                    }
                    if i < bytes.len() {
                        self.token = Token::Start;
                    }
                }
                Token::TemplateEscape => {
                    emit(at..at + 1, Str);
                    i += 1;
                    self.token = Token::Start;
                }
                Token::TemplateDollar => {
                    self.token = Token::Start;
                    if byte == b'{' {
                        emit(at..at + 1, Str);
                        self.enter(Region::Code);
                        i += 1;
                    }
                }
                Token::Less => {
                    if self.after_less(byte) {
                        i += 1;
                    }
                }
                Token::TagExtends(matched) => {
                    // “<T extends U>”属于泛型参数，拼写更长或后接等号的 extends 属性仍属于 JSX。
                    if EXTENDS.get(*matched) == Some(&byte) {
                        *matched += 1;
                        i += 1;
                    } else if *matched == EXTENDS.len() && byte.is_ascii_whitespace() {
                        self.token = Token::AfterExtends(0);
                    } else {
                        if *matched > 0 {
                            emit(at - *matched as u64..at, SyntaxKind::Property);
                        }
                        self.token = Token::Name(SyntaxKind::Property);
                    }
                }
                Token::AfterExtends(spaces) => {
                    // 保留有界前看，用下一个非空白字符区分带等号的 JSX 属性和类型约束。
                    const SPACE_LIMIT: u8 = 32;
                    if byte.is_ascii_whitespace() && *spaces < SPACE_LIMIT {
                        *spaces += 1;
                        i += 1;
                    } else {
                        let end = at - u64::from(*spaces);
                        let is_type = !matches!(byte, b'=' | b'>' | b'/');
                        emit(
                            end - EXTENDS.len() as u64..end,
                            if is_type {
                                SyntaxKind::Keyword
                            } else {
                                SyntaxKind::Property
                            },
                        );
                        if is_type {
                            self.leave();
                        }
                        self.token = Token::Start;
                    }
                }
            }
        }
        if eof {
            let end = start + bytes.len() as u64;
            match std::mem::replace(&mut self.token, Token::Start) {
                Token::Word(word) => self.finish_word(word.as_bytes(), end, None, &mut emit),
                Token::TagExtends(matched) if matched > 0 => {
                    emit(end - matched as u64..end, SyntaxKind::Property)
                }
                Token::AfterExtends(spaces) => {
                    let end = end - u64::from(spaces);
                    emit(end - EXTENDS.len() as u64..end, SyntaxKind::Property);
                }
                _ => {}
            }
        }
    }
}
