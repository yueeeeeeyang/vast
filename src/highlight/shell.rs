//! Shell 的引号、参数展开和命令替换都可能跨行，分页时须保留其词法上下文。
use std::ops::Range;

use memchr::{memchr, memchr2};

use super::{SyntaxKind, word::WordPrefix};

#[derive(Clone)]
pub(super) struct ShellLexer {
    mode: Mode,
    quote: Quote,
    role: Role,
    at_word_start: bool,
    groups: Vec<Group>,
    extra_groups: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Quote {
    Bare,
    Single,
    Double,
}

#[derive(Clone, Copy)]
enum Role {
    Command,
    Argument,
    LoopVariable,
    ExpectIn,
    Assignment,
    FunctionName,
}

#[derive(Clone, Copy)]
struct Group {
    quote: Quote,
    role: Role,
    close: u8,
}

#[derive(Clone)]
enum Mode {
    Text,
    Word(WordPrefix<32>),
    Comment,
    Escape,
    EscapeCr,
    Dollar,
    Variable,
    Braced { depth: u64, escaped: bool },
}

impl Default for ShellLexer {
    fn default() -> Self {
        Self {
            mode: Mode::Text,
            quote: Quote::Bare,
            role: Role::Command,
            at_word_start: true,
            groups: Vec::new(),
            extra_groups: 0,
        }
    }
}

fn name_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_'
}

fn name_byte(byte: u8) -> bool {
    name_start(byte) || byte.is_ascii_digit()
}

fn word_end(byte: u8) -> bool {
    byte.is_ascii_whitespace() || matches!(byte, b';' | b'|' | b'&' | b'(' | b')' | b'<' | b'>')
}

impl ShellLexer {
    /// 复合单词中的引号与展开共享一个命令位置，只有真正开始单词时才推进。
    fn begin_word(&mut self) {
        if self.at_word_start {
            self.role = match self.role {
                Role::LoopVariable => Role::ExpectIn,
                Role::Assignment => Role::Assignment,
                _ => Role::Argument,
            };
            self.at_word_start = false;
        }
    }

    /// 仅缓存可着色的有限长度单词，延迟到分隔符才能区分命令、参数和赋值。
    fn finish_word(&mut self, word: &[u8], next: Option<u8>) -> Option<SyntaxKind> {
        use SyntaxKind::{Function, Keyword, Property};
        if name_start(word[0])
            && matches!(self.role, Role::Command | Role::Assignment)
            && next == Some(b'=')
        {
            self.at_word_start = false;
            return Some(Property);
        }
        let role = self.role;
        self.begin_word();
        let before_backtick =
            next == Some(b'`') && self.groups.last().is_some_and(|group| group.close == b'`');
        if !before_backtick && next.is_some_and(|byte| !word_end(byte)) {
            return None;
        }
        match (role, word) {
            (
                Role::Command,
                b"if" | b"then" | b"else" | b"elif" | b"while" | b"until" | b"do" | b"{" | b"!",
            ) => {
                self.role = Role::Command;
                Some(Keyword)
            }
            (Role::Command, b"for" | b"select" | b"case") => {
                self.role = Role::LoopVariable;
                Some(Keyword)
            }
            (Role::Command, b"function") => {
                self.role = Role::FunctionName;
                Some(Keyword)
            }
            (Role::Command, b"fi" | b"done" | b"esac" | b"}") | (Role::ExpectIn, b"in") => {
                Some(Keyword)
            }
            (Role::LoopVariable, _) => Some(Property),
            (Role::Command, _) if next == Some(b'(') && name_start(word[0]) => Some(Function),
            (Role::FunctionName, _) => Some(Function),
            (Role::Command, b"export" | b"local" | b"declare" | b"readonly" | b"typeset") => {
                self.role = Role::Assignment;
                Some(Function)
            }
            (
                Role::Command,
                b"[" | b"alias" | b"awk" | b"basename" | b"break" | b"cat" | b"cd" | b"chmod"
                | b"command" | b"continue" | b"cp" | b"cut" | b"date" | b"dirname" | b"echo"
                | b"env" | b"eval" | b"exec" | b"exit" | b"false" | b"find" | b"getopts" | b"grep"
                | b"head" | b"kill" | b"ls" | b"mkdir" | b"mv" | b"printf" | b"pwd" | b"read"
                | b"return" | b"rm" | b"sed" | b"set" | b"shift" | b"sleep" | b"sort" | b"source"
                | b"tail" | b"test" | b"touch" | b"tr" | b"trap" | b"true" | b"unset" | b"wait"
                | b"wc" | b"xargs",
            ) => Some(Function),
            _ => None,
        }
    }

    /// 嵌套命令执行完须恢复外层引号；固定检查点深度避免异常文件耗尽内存。
    fn enter_group(&mut self, close: u8) {
        const MAX_GROUPS: usize = 32;
        if self.groups.len() < MAX_GROUPS {
            self.groups.push(Group {
                quote: self.quote,
                role: self.role,
                close,
            });
        } else {
            self.extra_groups += 1;
        }
        self.quote = Quote::Bare;
        self.role = Role::Command;
        self.at_word_start = true;
    }

    fn leave_group(&mut self, close: u8) -> bool {
        if self.extra_groups > 0 {
            self.extra_groups -= 1;
        } else if self.groups.last().is_some_and(|group| group.close == close) {
            let group = self.groups.pop().expect("已匹配命令替换分隔符");
            self.quote = group.quote;
            self.role = group.role;
            self.at_word_start = false;
        } else {
            return false;
        }
        true
    }

    /// 从投影位置 start 扫描代码；遇到文件尾时提交尚未遇到分隔符的单词。
    pub(super) fn scan(
        &mut self,
        bytes: &[u8],
        start: u64,
        eof: bool,
        mut emit: impl FnMut(Range<u64>, SyntaxKind),
    ) {
        use SyntaxKind::{Comment, Keyword, Property, String};
        let mut i = 0;
        loop {
            let next = bytes.get(i).copied();
            let pos = start + i as u64;
            if let Mode::Word(word) = &mut self.mode {
                let len = bytes[i..].iter().take_while(|&&b| name_byte(b)).count();
                word.extend(&bytes[i..i + len]);
                i += len;
                if i == bytes.len() && !eof {
                    break;
                }
                let word = std::mem::take(word);
                self.mode = Mode::Text;
                if let Some(word) = word.as_bytes() {
                    let end = start + i as u64;
                    if let Some(kind) = self.finish_word(word, bytes.get(i).copied()) {
                        emit(end - word.len() as u64..end, kind);
                    }
                } else if bytes.get(i) == Some(&b'=')
                    && matches!(self.role, Role::Command | Role::Assignment)
                {
                    self.at_word_start = false;
                } else {
                    self.begin_word();
                }
                continue;
            }
            let Some(byte) = next else {
                if eof && matches!(self.mode, Mode::Dollar) && self.quote == Quote::Double {
                    emit(pos - 1..pos, String);
                    self.mode = Mode::Text;
                }
                break;
            };
            match &mut self.mode {
                Mode::Word(_) => unreachable!(),
                Mode::Comment => {
                    let len = memchr2(b'\r', b'\n', &bytes[i..]).unwrap_or(bytes.len() - i);
                    if len > 0 {
                        emit(pos..pos + len as u64, Comment);
                        i += len;
                    }
                    if i < bytes.len() {
                        self.mode = Mode::Text;
                    }
                }
                Mode::EscapeCr => {
                    self.mode = Mode::Text;
                    if byte == b'\n' {
                        if self.quote == Quote::Double {
                            emit(pos..pos + 1, String);
                        }
                        i += 1;
                    }
                }
                Mode::Escape => {
                    if self.quote == Quote::Double {
                        emit(pos..pos + 1, String);
                    }
                    if !matches!(byte, b'\r' | b'\n') {
                        self.begin_word();
                    }
                    self.mode = if byte == b'\r' {
                        Mode::EscapeCr
                    } else {
                        Mode::Text
                    };
                    i += 1;
                }
                Mode::Dollar => {
                    self.mode = Mode::Text;
                    match byte {
                        b'{' => {
                            emit(pos - 1..pos + 1, Property);
                            self.mode = Mode::Braced {
                                depth: 1,
                                escaped: false,
                            };
                        }
                        b'(' => {
                            emit(pos - 1..pos + 1, Keyword);
                            self.enter_group(b')');
                        }
                        _ if name_start(byte) => {
                            emit(pos - 1..pos, Property);
                            self.mode = Mode::Variable;
                            continue;
                        }
                        b'0'..=b'9' | b'@' | b'*' | b'#' | b'?' | b'-' | b'$' | b'!' => {
                            emit(pos - 1..pos + 1, Property);
                        }
                        _ => {
                            if self.quote == Quote::Double {
                                emit(pos - 1..pos, String);
                            }
                            continue;
                        }
                    }
                    i += 1;
                }
                Mode::Variable => {
                    let len = bytes[i..].iter().take_while(|&&b| name_byte(b)).count();
                    if len > 0 {
                        emit(pos..pos + len as u64, Property);
                        i += len;
                    }
                    if i < bytes.len() {
                        self.mode = Mode::Text;
                    }
                }
                Mode::Braced { depth, escaped } => {
                    while let Some(&b) = bytes.get(i) {
                        i += 1;
                        if std::mem::take(escaped) {
                            continue;
                        }
                        match b {
                            b'\\' => *escaped = true,
                            b'{' => *depth += 1,
                            b'}' => {
                                *depth -= 1;
                                if *depth == 0 {
                                    self.mode = Mode::Text;
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                    emit(pos..start + i as u64, Property);
                }
                Mode::Text => {
                    if self.quote == Quote::Single {
                        let end = memchr(b'\'', &bytes[i..]);
                        let len = end.map_or(bytes.len() - i, |offset| offset + 1);
                        emit(pos..pos + len as u64, String);
                        i += len;
                        if end.is_some() {
                            self.quote = Quote::Bare;
                        }
                        continue;
                    }
                    if self.quote == Quote::Double && !matches!(byte, b'$' | b'\\' | b'`' | b'"') {
                        let len = bytes[i..]
                            .iter()
                            .position(|b| matches!(b, b'$' | b'\\' | b'`' | b'"'))
                            .unwrap_or(bytes.len() - i);
                        emit(pos..pos + len as u64, String);
                        i += len;
                        continue;
                    }
                    match byte {
                        b'\\' => {
                            if self.quote == Quote::Double {
                                emit(pos..pos + 1, String);
                            }
                            self.mode = Mode::Escape;
                        }
                        b'$' => {
                            self.begin_word();
                            self.mode = Mode::Dollar;
                        }
                        b'`' => {
                            if !self.leave_group(b'`') {
                                self.begin_word();
                                self.enter_group(b'`');
                            }
                            emit(pos..pos + 1, Keyword);
                        }
                        b'\'' | b'"' => {
                            self.begin_word();
                            self.quote = match (self.quote, byte) {
                                (Quote::Double, _) => Quote::Bare,
                                (_, b'\'') => Quote::Single,
                                _ => Quote::Double,
                            };
                            emit(pos..pos + 1, String);
                        }
                        b'#' if self.at_word_start => {
                            self.mode = Mode::Comment;
                            continue;
                        }
                        b')' if self.leave_group(b')') => {
                            emit(pos..pos + 1, Keyword);
                        }
                        b'(' if !self.groups.is_empty() => {
                            self.enter_group(b')');
                            emit(pos..pos + 1, Keyword);
                        }
                        b'\n' | b'\r' | b';' | b'|' | b'&' | b'(' | b')' => {
                            self.role = Role::Command;
                            self.at_word_start = true;
                        }
                        b' ' | b'\t' | b'<' | b'>' => self.at_word_start = true,
                        _ if self.at_word_start
                            && (name_start(byte) || matches!(byte, b'{' | b'}' | b'!' | b'[')) =>
                        {
                            let mut word = WordPrefix::default();
                            word.extend(&[byte]);
                            self.mode = Mode::Word(word);
                        }
                        _ => self.begin_word(),
                    }
                    i += 1;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{SyntaxKind::*, SyntaxLanguage, tests::assert_chunk_colors};

    #[test]
    fn commands_assignments_and_quoted_arguments_keep_their_context() {
        assert_chunk_colors(
            SyntaxLanguage::Shell,
            &[
                ("#!/bin/sh", Some(Comment)),
                ("\r\n", None),
                ("if", Some(Keyword)),
                (" ", None),
                ("test", Some(Function)),
                (" -n ", None),
                ("\"", Some(String)),
                ("${name:-默认}", Some(Property)),
                ("\"", Some(String)),
                ("; ", None),
                ("then", Some(Keyword)),
                ("\n ", None),
                ("out", Some(Property)),
                ("=", None),
                ("'a # b'", Some(String)),
                (" ", None),
                ("printf", Some(Function)),
                (" ", None),
                ("'%s\\n'", Some(String)),
                (" ", None),
                ("\"值 ", Some(String)),
                ("$out", Some(Property)),
                (" \\$out\n", Some(String)),
                ("$?", Some(Property)),
                ("\"", Some(String)),
                (" ", None),
                ("# 行尾注释", Some(Comment)),
                ("\n", None),
                ("fi", Some(Keyword)),
            ],
        );
    }

    #[test]
    fn command_substitutions_restore_surrounding_quote_and_word_boundaries() {
        assert_chunk_colors(
            SyntaxLanguage::Shell,
            &[
                ("echo", Some(Function)),
                (" ", None),
                ("\"目录 ", Some(String)),
                ("$(", Some(Keyword)),
                ("dirname", Some(Function)),
                (" ", None),
                ("\"", Some(String)),
                ("$(", Some(Keyword)),
                ("pwd", Some(Function)),
                (")", Some(Keyword)),
                ("\"", Some(String)),
                (")", Some(Keyword)),
                (" # ", Some(String)),
                ("`", Some(Keyword)),
                ("date", Some(Function)),
                ("`", Some(Keyword)),
                ("!\"", Some(String)),
                (" if then echo foo#bar \\# ", None),
                ("# 注释", Some(Comment)),
            ],
        );
    }

    #[test]
    fn recognizes_loop_names_functions_and_assignment_builtins() {
        assert_chunk_colors(
            SyntaxLanguage::Shell,
            &[
                ("for", Some(Keyword)),
                (" ", None),
                ("item", Some(Property)),
                (" ", None),
                ("in", Some(Keyword)),
                (" one two; ", None),
                ("do", Some(Keyword)),
                (" ", None),
                ("export", Some(Function)),
                (" ", None),
                ("first", Some(Property)),
                ("=", None),
                ("$item", Some(Property)),
                (" ", None),
                ("second", Some(Property)),
                ("=", None),
                ("$1", Some(Property)),
                ("; ", None),
                ("done", Some(Keyword)),
                ("\n", None),
                ("task", Some(Function)),
                ("() ", None),
                ("{", Some(Keyword)),
                (" ", None),
                ("echo", Some(Function)),
                (" ", None),
                ("$@", Some(Property)),
                ("; ", None),
                ("}", Some(Keyword)),
            ],
        );
    }

    #[test]
    fn ordinary_words_and_unfinished_expansions_are_safe_at_eof() {
        assert_chunk_colors(
            SyntaxLanguage::Shell,
            &[
                ("abcdefghijklmnopqrstuvwxyz_long_command=0 ", None),
                ("echo", Some(Function)),
                (" if --option=if\nif-custom arg\n", None),
                ("printf", Some(Function)),
                (" \\\r\n", None),
                ("'保留 $value'", Some(String)),
                (" ", None),
                ("\"literal $", Some(String)),
            ],
        );
        assert_chunk_colors(
            SyntaxLanguage::Shell,
            &[
                ("echo", Some(Function)),
                (" ", None),
                ("${value:-${fallback}", Some(Property)),
            ],
        );
    }
}
