//! SQL 按语句原文识别常见关键字和数据类型，字符串、带引号的标识符与注释支持跨块。
use super::{SyntaxKind, word::WordPrefix};
use memchr::{memchr, memchr2};
use std::ops::Range;

const LONGEST_WORD: usize = b"current_timestamp".len();

#[derive(Clone, Default)]
pub(super) struct SqlLexer {
    mode: Mode,
}

#[derive(Clone, Default)]
enum Mode {
    #[default]
    Code,
    Word(WordPrefix<LONGEST_WORD>),
    Number(NumberPart),
    Dot,
    CommentPrefix(u8),
    LineComment,
    BlockComment {
        depth: u64,
        previous: u8,
    },
    Quoted(u8),
    AfterQuote(u8),
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$') || !byte.is_ascii()
}

/// 在固定长度的栈缓冲区内忽略 ASCII 大小写，只有紧邻左括号的函数名使用调用色。
fn classify(word: &[u8], next: Option<u8>) -> Option<SyntaxKind> {
    let mut lower = [0; LONGEST_WORD];
    let lower = &mut lower[..word.len()];
    lower.copy_from_slice(word);
    lower.make_ascii_lowercase();
    Some(match &*lower {
        b"add" | b"all" | b"alter" | b"and" | b"any" | b"as" | b"asc" | b"begin" | b"between"
        | b"by" | b"case" | b"cast" | b"check" | b"column" | b"commit" | b"constraint"
        | b"create" | b"cross" | b"database" | b"default" | b"delete" | b"desc" | b"distinct"
        | b"drop" | b"else" | b"end" | b"except" | b"exists" | b"explain" | b"fetch" | b"first"
        | b"following" | b"foreign" | b"from" | b"full" | b"grant" | b"group" | b"having"
        | b"if" | b"in" | b"index" | b"inner" | b"insert" | b"intersect" | b"into" | b"is"
        | b"join" | b"key" | b"left" | b"like" | b"limit" | b"merge" | b"not" | b"nulls"
        | b"offset" | b"on" | b"or" | b"order" | b"outer" | b"over" | b"partition"
        | b"preceding" | b"primary" | b"procedure" | b"range" | b"recursive" | b"references"
        | b"returning" | b"revoke" | b"right" | b"rollback" | b"row" | b"rows" | b"schema"
        | b"select" | b"set" | b"some" | b"table" | b"then" | b"top" | b"transaction"
        | b"trigger" | b"truncate" | b"union" | b"unique" | b"update" | b"use" | b"using"
        | b"values" | b"view" | b"when" | b"where" | b"window" | b"with" => SyntaxKind::Keyword,
        b"bigint" | b"binary" | b"bit" | b"blob" | b"bool" | b"boolean" | b"char" | b"clob"
        | b"date" | b"datetime" | b"decimal" | b"double" | b"float" | b"int" | b"integer"
        | b"interval" | b"json" | b"jsonb" | b"nchar" | b"numeric" | b"nvarchar" | b"real"
        | b"smallint" | b"text" | b"time" | b"timestamp" | b"tinyint" | b"uuid" | b"varbinary"
        | b"varchar" | b"varchar2" => SyntaxKind::Type,
        b"false" | b"null" | b"true" | b"current_date" | b"current_time" | b"current_timestamp" => {
            SyntaxKind::Literal
        }
        b"abs" | b"avg" | b"coalesce" | b"concat" | b"count" | b"dense_rank" | b"length"
        | b"lower" | b"max" | b"min" | b"now" | b"nullif" | b"rank" | b"replace" | b"round"
        | b"row_number" | b"substr" | b"substring" | b"sum" | b"trim" | b"upper"
            if next == Some(b'(') =>
        {
            SyntaxKind::Function
        }
        _ => return None,
    })
}

/// 延迟提交指数符号，避免将残缺指数和后续算术运算符一起染成数字。
#[derive(Clone, Copy)]
enum NumberPart {
    Integer,
    Fraction,
    ExponentMark,
    ExponentSign,
    Exponent,
}

impl NumberPart {
    fn next(self, byte: u8) -> Option<Self> {
        use NumberPart::*;
        Some(match (self, byte) {
            (Integer, b'0'..=b'9') => Integer,
            (Integer, b'.') | (Fraction, b'0'..=b'9') => Fraction,
            (Integer | Fraction, b'e' | b'E') => ExponentMark,
            (ExponentMark, b'+' | b'-') => ExponentSign,
            (ExponentMark | ExponentSign | Exponent, b'0'..=b'9') => Exponent,
            _ => return None,
        })
    }

    fn pending(self) -> u64 {
        match self {
            Self::ExponentMark => 1,
            Self::ExponentSign => 2,
            _ => 0,
        }
    }
}

fn quoted_kind(closer: u8) -> SyntaxKind {
    if closer == b'\'' {
        SyntaxKind::String
    } else {
        SyntaxKind::Property
    }
}

impl SqlLexer {
    /// 从 start 继续扫描并交付非空区间；eof 用来结清末尾没有分隔符的关键字。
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
                        b'0'..=b'9' => Mode::Number(NumberPart::Integer),
                        _ if is_word(byte) => Mode::Word(WordPrefix::default()),
                        b'.' => {
                            i += 1;
                            Mode::Dot
                        }
                        b'-' | b'/' => {
                            i += 1;
                            Mode::CommentPrefix(byte)
                        }
                        b'\'' | b'"' | b'`' | b'[' => {
                            let closer = if byte == b'[' { b']' } else { byte };
                            emit(at..at + 1, quoted_kind(closer));
                            i += 1;
                            Mode::Quoted(closer)
                        }
                        _ => {
                            i += 1;
                            Mode::Code
                        }
                    };
                }
                Mode::Word(word) => {
                    let count = bytes[i..].iter().take_while(|&&b| is_word(b)).count();
                    word.extend(&bytes[i..i + count]);
                    i += count;
                    if i < bytes.len() {
                        self.finish_word(start + i as u64, bytes.get(i).copied(), &mut emit);
                    }
                }
                Mode::Dot => {
                    self.mode = if byte.is_ascii_digit() {
                        emit(at - 1..at, SyntaxKind::Number);
                        Mode::Number(NumberPart::Fraction)
                    } else {
                        Mode::Code
                    };
                }
                Mode::Number(part) => {
                    let begin = at - part.pending();
                    while let Some(next) = bytes.get(i).and_then(|&b| part.next(b)) {
                        *part = next;
                        i += 1;
                    }
                    let end = start + i as u64 - part.pending();
                    if begin < end {
                        emit(begin..end, SyntaxKind::Number);
                    }
                    if i < bytes.len() {
                        self.mode = Mode::Code;
                    }
                }
                Mode::CommentPrefix(prefix) => {
                    self.mode = match (*prefix, byte) {
                        (b'-', b'-') => Mode::LineComment,
                        (b'/', b'*') => Mode::BlockComment {
                            depth: 1,
                            previous: 0,
                        },
                        _ => {
                            self.mode = Mode::Code;
                            continue;
                        }
                    };
                    emit(at - 1..at + 1, SyntaxKind::Comment);
                    i += 1;
                }
                Mode::LineComment => {
                    let count = memchr2(b'\r', b'\n', &bytes[i..]).unwrap_or(bytes.len() - i);
                    i += count;
                    if count > 0 {
                        emit(at..start + i as u64, SyntaxKind::Comment);
                    }
                    if i < bytes.len() {
                        self.mode = Mode::Code;
                    }
                }
                Mode::BlockComment { depth, previous } => {
                    while let Some(&next) = bytes.get(i) {
                        i += 1;
                        match (*previous, next) {
                            (b'/', b'*') => {
                                *depth += 1;
                                *previous = 0;
                            }
                            (b'*', b'/') => {
                                *depth -= 1;
                                *previous = 0;
                                if *depth == 0 {
                                    self.mode = Mode::Code;
                                    break;
                                }
                            }
                            _ => *previous = next,
                        }
                    }
                    emit(at..start + i as u64, SyntaxKind::Comment);
                }
                Mode::Quoted(closer) => {
                    let closer = *closer;
                    if let Some(offset) = memchr(closer, &bytes[i..]) {
                        i += offset + 1;
                        self.mode = Mode::AfterQuote(closer);
                    } else {
                        i = bytes.len();
                    }
                    emit(at..start + i as u64, quoted_kind(closer));
                }
                Mode::AfterQuote(closer) => {
                    // SQL 用连续两个结束符转义，引号对拆到不同块时也属于同一字段。
                    self.mode = if *closer == byte {
                        emit(at..at + 1, quoted_kind(byte));
                        i += 1;
                        Mode::Quoted(byte)
                    } else {
                        Mode::Code
                    };
                }
            }
        }
        if eof && matches!(self.mode, Mode::Word(_)) {
            self.finish_word(start + i as u64, None, &mut emit);
        }
    }

    fn finish_word(
        &mut self,
        end: u64,
        next: Option<u8>,
        emit: &mut impl FnMut(Range<u64>, SyntaxKind),
    ) {
        if let Mode::Word(ref prefix) = self.mode
            && let Some(word) = prefix.as_bytes()
            && let Some(kind) = classify(word, next)
        {
            emit(end - word.len() as u64..end, kind);
        }
        self.mode = Mode::Code;
    }
}

#[cfg(test)]
mod tests {
    use super::super::{SyntaxKind::*, SyntaxLanguage, tests::assert_chunk_colors};

    #[test]
    fn distinguishes_sql_words_numbers_comments_and_quoted_identifiers() {
        assert_chunk_colors(
            SyntaxLanguage::Sql,
            &[
                ("sElEcT", Some(Keyword)),
                (" ", None),
                ("COUNT", Some(Function)),
                ("(", None),
                ("\"列\"\"名\"", Some(Property)),
                ("), ", None),
                ("'北''京\r\n-- /*'", Some(String)),
                (", ", None),
                (".5e-2", Some(Number)),
                (" + ", None),
                ("10.25", Some(Number)),
                (" ", None),
                ("FROM", Some(Keyword)),
                (" ", None),
                ("[ta]]ble]", Some(Property)),
                (" ", None),
                ("-- 注释", Some(Comment)),
                ("\r\n", None),
                ("WHERE", Some(Keyword)),
                (" ", None),
                ("`a`", Some(Property)),
                (" ", None),
                ("IS", Some(Keyword)),
                (" ", None),
                ("NULL", Some(Literal)),
                ("; ", None),
                ("/* outer\n/* inner */ //x **/", Some(Comment)),
                (" ", None),
                ("VaRChar", Some(Type)),
            ],
        );
    }

    #[test]
    fn respects_word_boundaries_and_unfinished_tokens() {
        assert_chunk_colors(
            SyntaxLanguage::Sql,
            &[
                (
                    "selectivity my_null 数据FROM first$last exceptionally_long_column_name ",
                    None,
                ),
                ("1", Some(Number)),
                ("e+ / - . ", None),
                ("'unterminated --\nSELECT", Some(String)),
            ],
        );
        assert_chunk_colors(
            SyntaxLanguage::Sql,
            &[("/* unclosed /* nested */", Some(Comment))],
        );
        assert_chunk_colors(SyntaxLanguage::Sql, &[("SELECT", Some(Keyword))]);
    }
}
