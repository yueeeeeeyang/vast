//! Properties 的键和值都可以跨自然行，续行开头的空白不属于任何字段。
use std::ops::Range;

use super::SyntaxKind;
use memchr::memchr2;

#[derive(Clone, Default)]
pub(super) struct PropertiesLexer {
    mode: Mode,
    escaped: bool,
    skip_lf: bool,
    skip_indent: bool,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Mode {
    #[default]
    LineStart,
    Key,
    AfterKey,
    BeforeValue,
    Value,
    Comment,
}

fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | 0x0c)
}

impl PropertiesLexer {
    /// 按投影位置 start 扫描键、原样字符串值与整行注释，块尾无需等候完整逻辑行。
    pub(super) fn scan(
        &mut self,
        bytes: &[u8],
        start: u64,
        _eof: bool,
        mut emit: impl FnMut(Range<u64>, SyntaxKind),
    ) {
        let mut i = 0;
        while let Some(&byte) = bytes.get(i) {
            if std::mem::take(&mut self.skip_lf) && byte == b'\n' {
                i += 1;
                continue;
            }
            if matches!(byte, b'\n' | b'\r') {
                self.skip_lf = byte == b'\r';
                self.skip_indent = std::mem::take(&mut self.escaped);
                if !self.skip_indent {
                    self.mode = Mode::LineStart;
                }
                i += 1;
                continue;
            }
            if self.skip_indent {
                if is_space(byte) {
                    i += 1;
                    continue;
                }
                self.skip_indent = false;
            }

            let begin = i;
            match self.mode {
                // 键后空白与显式分隔符之间也允许续行，只有反斜杠转义了实际字符才进入值。
                Mode::AfterKey if self.escaped => self.mode = Mode::Value,
                Mode::LineStart | Mode::AfterKey | Mode::BeforeValue => {
                    if is_space(byte) {
                        i += 1;
                    } else {
                        self.mode = match self.mode {
                            Mode::LineStart if matches!(byte, b'#' | b'!') => Mode::Comment,
                            Mode::LineStart => Mode::Key,
                            Mode::AfterKey if matches!(byte, b'=' | b':') => {
                                i += 1;
                                Mode::BeforeValue
                            }
                            Mode::AfterKey if byte == b'\\' => {
                                self.escaped = true;
                                i += 1;
                                emit(start + begin as u64..start + i as u64, SyntaxKind::String);
                                Mode::AfterKey
                            }
                            _ => Mode::Value,
                        };
                    }
                }
                Mode::Comment => {
                    i += memchr2(b'\r', b'\n', &bytes[i..]).unwrap_or(bytes.len() - i);
                    emit(start + begin as u64..start + i as u64, SyntaxKind::Comment);
                }
                Mode::Key | Mode::Value => {
                    let key = self.mode == Mode::Key;
                    while let Some(&next) = bytes.get(i) {
                        if matches!(next, b'\n' | b'\r') {
                            break;
                        }
                        if key && !self.escaped && (is_space(next) || matches!(next, b'=' | b':')) {
                            self.mode = Mode::AfterKey;
                            break;
                        }
                        self.escaped = !self.escaped && next == b'\\';
                        i += 1;
                    }
                    if begin < i {
                        let kind = if key {
                            SyntaxKind::Property
                        } else {
                            SyntaxKind::String
                        };
                        emit(start + begin as u64..start + i as u64, kind);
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
    fn separates_keys_and_values_only_at_unescaped_delimiters() {
        assert_chunk_colors(
            SyntaxLanguage::Properties,
            &[
                (" \t", None),
                ("! note\\", Some(Comment)),
                ("\r\n", None),
                (r"键\ name\=a\:b", Some(Property)),
                (" \t : \x0c", None),
                ("值 # ! = : ", Some(String)),
                ("\n", None),
                ("empty", Some(Property)),
                ("=\r", None),
                ("key", Some(Property)),
                (" ", None),
                ("true", Some(String)),
                ("\n", None),
                (":", None),
                ("empty key", Some(String)),
                ("\n", None),
                ("# tail", Some(Comment)),
            ],
        );
    }

    #[test]
    fn odd_backslashes_continue_keys_and_values_across_crlf() {
        assert_chunk_colors(
            SyntaxLanguage::Properties,
            &[
                ("first\\", Some(Property)),
                ("\r\n  ", None),
                ("#tail", Some(Property)),
                ("=", None),
                ("part\\", Some(String)),
                ("\r\n\t", None),
                ("!next\\\\", Some(String)),
                ("\n", None),
                ("# comment", Some(Comment)),
                ("\n", None),
                ("spaced", Some(Property)),
                (" ", None),
                ("\\", Some(String)),
                ("\r\n\t: ", None),
                ("continued", Some(String)),
                ("\n", None),
                ("eof", Some(Property)),
                ("=", None),
                ("trailing\\", Some(String)),
            ],
        );
    }
}
