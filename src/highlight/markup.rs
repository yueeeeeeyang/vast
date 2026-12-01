//! XML 与 HTML 共用标签和属性语法。HTML 的原始文本元素只在遇到对应结束标签后退出。

use super::{SyntaxKind, word::WordPrefix};
use memchr::{memchr, memchr2};
use std::ops::Range;

#[derive(Clone, Debug)]
pub(super) struct MarkupLexer {
    html: bool,
    mode: Mode,
    raw_after_tag: Option<&'static [u8]>,
}

#[derive(Clone, Debug)]
enum Mode {
    Text,
    AfterLess,
    ExpectName,
    Bang,
    Prefix {
        opening: &'static [u8],
        matched: usize,
    },
    Declaration {
        quote: Option<u8>,
        depth: u64,
    },
    Name {
        opening: bool,
        word: WordPrefix<8>,
    },
    Tag,
    Attribute,
    BeforeValue,
    Quoted(u8),
    Unquoted,
    Delimited {
        repeat: u8,
        matched: u8,
    },
    Reference {
        length: u8,
        name: Reference,
    },
    Raw {
        closing: &'static [u8],
        matched: usize,
    },
}

#[derive(Clone, Copy, Debug)]
enum Reference {
    Start,
    Name,
    Hash,
    HexStart,
    Decimal,
    Hex,
}

impl Reference {
    fn next(self, byte: u8) -> Option<Self> {
        use Reference::*;
        Some(match (self, byte) {
            (Start, b'#') => Hash,
            (Start, _) if name_start(byte) => Name,
            (Name, _) if name_part(byte) => Name,
            (Hash, b'x' | b'X') => HexStart,
            (Hash | Decimal, b'0'..=b'9') => Decimal,
            (HexStart | Hex, _) if byte.is_ascii_hexdigit() => Hex,
            _ => return None,
        })
    }
}

fn name_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || matches!(byte, b'_' | b':') || !byte.is_ascii()
}

fn name_part(byte: u8) -> bool {
    name_start(byte) || byte.is_ascii_digit() || matches!(byte, b'.' | b'-')
}

fn raw_closing(name: &[u8]) -> Option<&'static [u8]> {
    [
        b"</script".as_slice(),
        b"</style",
        b"</textarea",
        b"</title",
    ]
    .into_iter()
    .find(|closing| name.eq_ignore_ascii_case(&closing[2..]))
}

impl MarkupLexer {
    pub(super) fn new(html: bool) -> Self {
        Self {
            html,
            mode: Mode::Text,
            raw_after_tag: None,
        }
    }

    /// 按源偏移交付连续块。未确认的实体与标签前缀长度有界，文件末尾的残缺前缀沿用正文色。
    pub(super) fn scan(
        &mut self,
        bytes: &[u8],
        start: u64,
        _eof: bool,
        mut emit: impl FnMut(Range<u64>, SyntaxKind),
    ) {
        use SyntaxKind::{Comment, Keyword, Literal, Property, String as Str, Type};
        let mut i = 0;
        while let Some(&byte) = bytes.get(i) {
            let at = start + i as u64;
            match &mut self.mode {
                Mode::Text => {
                    let Some(skip) = memchr2(b'<', b'&', &bytes[i..]) else {
                        break;
                    };
                    i += skip;
                    self.mode = if bytes[i] == b'<' {
                        Mode::AfterLess
                    } else {
                        Mode::Reference {
                            length: 1,
                            name: Reference::Start,
                        }
                    };
                    i += 1;
                }
                Mode::AfterLess => {
                    self.mode = match byte {
                        b'!' => Mode::Bang,
                        b'/' | b'?' => Mode::ExpectName,
                        _ if name_start(byte) => {
                            self.mode = Mode::Name {
                                opening: true,
                                word: WordPrefix::default(),
                            };
                            continue;
                        }
                        _ => {
                            self.mode = Mode::Text;
                            continue;
                        }
                    };
                    i += 1;
                }
                Mode::ExpectName => {
                    self.mode = if name_start(byte) {
                        Mode::Name {
                            opening: false,
                            word: WordPrefix::default(),
                        }
                    } else {
                        Mode::Text
                    };
                }
                Mode::Bang => {
                    let opening: &[u8] = match byte {
                        b'-' => b"<!--",
                        b'[' => b"<![CDATA[",
                        _ => {
                            emit(at - 2..at, Keyword);
                            self.mode = Mode::Declaration {
                                quote: None,
                                depth: 0,
                            };
                            continue;
                        }
                    };
                    self.mode = Mode::Prefix {
                        opening,
                        matched: 2,
                    };
                }
                Mode::Prefix { opening, matched } => {
                    if byte != opening[*matched] {
                        emit(at - *matched as u64..at, Keyword);
                        self.mode = Mode::Declaration {
                            quote: None,
                            depth: 0,
                        };
                        continue;
                    }
                    *matched += 1;
                    i += 1;
                    if *matched == opening.len() {
                        let comment = opening.ends_with(b"--");
                        emit(
                            at + 1 - *matched as u64..at + 1,
                            if comment { Comment } else { Str },
                        );
                        self.mode = Mode::Delimited {
                            repeat: if comment { b'-' } else { b']' },
                            matched: 0,
                        };
                    }
                }
                Mode::Declaration { quote, depth } => {
                    // DOCTYPE 内部子集和引号里的右尖括号都不能提前结束声明。
                    while let Some(&next) = bytes.get(i) {
                        i += 1;
                        if let Some(delimiter) = *quote {
                            if next == delimiter {
                                *quote = None;
                            }
                        } else {
                            match next {
                                b'\'' | b'"' => *quote = Some(next),
                                b'[' => *depth += 1,
                                b']' => *depth = depth.saturating_sub(1),
                                b'>' if *depth == 0 => {
                                    self.mode = Mode::Text;
                                    break;
                                }
                                _ => {}
                            }
                        }
                    }
                    emit(at..start + i as u64, Keyword);
                }
                Mode::Delimited { repeat, matched } => {
                    let kind = if *repeat == b'-' { Comment } else { Str };
                    while let Some(&next) = bytes.get(i) {
                        i += 1;
                        if *matched == 2 && next == b'>' {
                            self.mode = Mode::Text;
                            break;
                        }
                        *matched = if next == *repeat {
                            (*matched + 1).min(2)
                        } else {
                            0
                        };
                    }
                    emit(at..start + i as u64, kind);
                }
                Mode::Name { opening, word } => {
                    let end = i + bytes[i..].iter().take_while(|&&b| name_part(b)).count();
                    if i < end {
                        if self.html && *opening {
                            word.extend(&bytes[i..end]);
                        }
                        emit(at..start + end as u64, Type);
                        i = end;
                    }
                    if i < bytes.len() {
                        self.raw_after_tag = if self.html && *opening {
                            word.as_bytes().and_then(raw_closing)
                        } else {
                            None
                        };
                        self.mode = Mode::Tag;
                    }
                }
                Mode::Tag => match byte {
                    b'=' => {
                        self.mode = Mode::BeforeValue;
                        i += 1;
                    }
                    b'>' => {
                        self.mode =
                            self.raw_after_tag
                                .take()
                                .map_or(Mode::Text, |closing| Mode::Raw {
                                    closing,
                                    matched: 0,
                                });
                        i += 1;
                    }
                    _ if name_start(byte) => self.mode = Mode::Attribute,
                    _ => i += 1,
                },
                Mode::Attribute => {
                    let end = i + bytes[i..].iter().take_while(|&&b| name_part(b)).count();
                    if end > i {
                        emit(at..start + end as u64, Property);
                        i = end;
                    }
                    if i < bytes.len() {
                        self.mode = Mode::Tag;
                    }
                }
                Mode::BeforeValue => match byte {
                    b'\'' | b'"' => {
                        emit(at..at + 1, Str);
                        self.mode = Mode::Quoted(byte);
                        i += 1;
                    }
                    b'>' => self.mode = Mode::Tag,
                    _ if byte.is_ascii_whitespace() => i += 1,
                    _ => self.mode = Mode::Unquoted,
                },
                Mode::Quoted(quote) => {
                    if let Some(offset) = memchr(*quote, &bytes[i..]) {
                        i += offset + 1;
                        self.mode = Mode::Tag;
                    } else {
                        i = bytes.len();
                    }
                    emit(at..start + i as u64, Str);
                }
                Mode::Unquoted => {
                    let end = i + bytes[i..]
                        .iter()
                        .take_while(|&&b| !b.is_ascii_whitespace() && b != b'>')
                        .count();
                    if end > i {
                        emit(at..start + end as u64, Str);
                        i = end;
                    }
                    if i < bytes.len() {
                        self.mode = Mode::Tag;
                    }
                }
                Mode::Reference { length, name } => {
                    // 最长的 HTML 命名实体有 31 个字符。未知长名字无需缓存原文或跨页回填。
                    if byte == b';'
                        && matches!(name, Reference::Name | Reference::Decimal | Reference::Hex)
                    {
                        emit(at - u64::from(*length)..at + 1, Literal);
                        self.mode = Mode::Text;
                        i += 1;
                    } else if *length < 32
                        && let Some(next) = name.next(byte)
                    {
                        *name = next;
                        *length += 1;
                        i += 1;
                    } else {
                        self.mode = Mode::Text;
                    }
                }
                Mode::Raw { closing, matched } => {
                    if *matched == 0 {
                        let Some(skip) = memchr(b'<', &bytes[i..]) else {
                            break;
                        };
                        i += skip + 1;
                        *matched = 1;
                    } else if *matched < closing.len()
                        && byte.eq_ignore_ascii_case(&closing[*matched])
                    {
                        i += 1;
                        *matched += 1;
                    } else if *matched == closing.len()
                        && (byte.is_ascii_whitespace() || matches!(byte, b'/' | b'>'))
                    {
                        emit(at + 2 - *matched as u64..at, Type);
                        self.mode = Mode::Tag;
                    } else {
                        *matched = 0;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{SyntaxKind::*, SyntaxLanguage, tests::assert_chunk_colors};

    #[test]
    fn xml_names_attributes_and_opaque_sections_cross_chunks() {
        assert_chunk_colors(
            SyntaxLanguage::Xml,
            &[
                ("<?", None),
                ("xml", Some(Type)),
                (" ", None),
                ("version", Some(Property)),
                ("=", None),
                ("\"1.0\"", Some(String)),
                ("?>\n", None),
                ("<!DOCTYPE root [<!ELEMENT root ANY>]>", Some(Keyword)),
                ("\n<", None),
                ("ns:根", Some(Type)),
                (" ", None),
                ("xml:lang", Some(Property)),
                ("=", None),
                ("'zh'", Some(String)),
                (" ", None),
                ("描述", Some(Property)),
                (" = ", None),
                ("\"a >\nb\"", Some(String)),
                (">字", None),
                ("&amp;", Some(Literal)),
                (" ", None),
                ("&#x4E00;", Some(Literal)),
                (" ", None),
                ("&#65;", Some(Literal)),
                (" &bad &#x; ", None),
                ("<!-- a <b>\n--->", Some(Comment)),
                ("<![CDATA[<&\n标签]]>", Some(String)),
                ("</", None),
                ("ns:根", Some(Type)),
                ("> 2 < 3 ", None),
                ("<!-- open", Some(Comment)),
            ],
        );
    }

    #[test]
    fn html_handles_boolean_attributes_unquoted_values_and_raw_elements() {
        assert_chunk_colors(
            SyntaxLanguage::Html,
            &[
                ("<!doctype html>", Some(Keyword)),
                ("<", None),
                ("input", Some(Type)),
                (" ", None),
                ("checked", Some(Property)),
                (" ", None),
                ("value", Some(Property)),
                ("=", None),
                ("text", Some(String)),
                ("><", None),
                ("ScRiPt", Some(Type)),
                (">if (x < y) write('<b>');\n</scripted>\n</", None),
                ("SCRIPT", Some(Type)),
                ("><", None),
                ("a", Some(Type)),
                (" ", None),
                ("title", Some(Property)),
                ("=", None),
                ("'unfinished", Some(String)),
            ],
        );
        assert_chunk_colors(
            SyntaxLanguage::Xml,
            &[
                ("<", None),
                ("script", Some(Type)),
                ("><", None),
                ("child", Some(Type)),
                ("/></", None),
                ("script", Some(Type)),
                (">", None),
            ],
        );
    }
}
