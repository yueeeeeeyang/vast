//! 日志级别常出现在行首、方括号或具名字段中。普通消息里的同名词保留正文色。

use super::{SyntaxKind, word::WordPrefix};
use std::ops::Range;

// 足以容纳带九位小数、时区和字段名的时间戳。超长消息无需进入检查点。
const FIELD_LIMIT: usize = 48;

#[derive(Clone, Debug)]
pub(super) struct LogLexer {
    field: WordPrefix<FIELD_LIMIT>,
    in_header: bool,
    in_brackets: bool,
    quoting: Quoting,
}

#[derive(Clone, Copy, Debug)]
enum Quoting {
    Bare,
    AfterEquals,
    Quoted(u8),
    Escaped(u8),
}

impl Default for LogLexer {
    fn default() -> Self {
        Self {
            field: WordPrefix::default(),
            in_header: true,
            in_brackets: false,
            quoting: Quoting::Bare,
        }
    }
}

impl LogLexer {
    /// 连续扫描日志字段，在分隔符或文件末尾确认完整拼写，避免跨页或截断字段误着色。
    pub(super) fn scan(
        &mut self,
        bytes: &[u8],
        start: u64,
        eof: bool,
        mut emit: impl FnMut(Range<u64>, SyntaxKind),
    ) {
        let mut from = 0;
        for (i, &byte) in bytes.iter().enumerate() {
            // logfmt 引号内可含空格、方括号或形似另一个字段的片段。截断引号只影响当前行。
            self.quoting = match (self.quoting, byte) {
                (_, b'\r' | b'\n') => Quoting::Bare,
                (Quoting::Quoted(quote), b'\\') => Quoting::Escaped(quote),
                (Quoting::Quoted(quote), byte) if byte == quote => Quoting::Bare,
                (Quoting::Quoted(quote) | Quoting::Escaped(quote), _) => Quoting::Quoted(quote),
                (Quoting::AfterEquals, b'"' | b'\'') => Quoting::Quoted(byte),
                (_, b'=') => Quoting::AfterEquals,
                _ => Quoting::Bare,
            };
            if !matches!(self.quoting, Quoting::Bare)
                || !byte.is_ascii_whitespace() && !matches!(byte, b'[' | b']')
            {
                continue;
            }
            self.field.extend(&bytes[from..i]);
            self.finish_field(start + i as u64, &mut emit);
            match byte {
                b'\n' | b'\r' => {
                    self.in_header = true;
                    self.in_brackets = false;
                }
                b'[' => self.in_brackets = true,
                b']' => self.in_brackets = false,
                _ => {}
            }
            from = i + 1;
        }
        self.field.extend(&bytes[from..]);
        if eof {
            self.finish_field(start + bytes.len() as u64, &mut emit);
        }
    }

    /// 方括号内的线程名和行首的进程号都可位于级别之前。
    fn finish_field(&mut self, end: u64, emit: &mut impl FnMut(Range<u64>, SyntaxKind)) {
        let field = std::mem::take(&mut self.field);
        let Some(raw) = field.as_bytes() else {
            self.in_header &= self.in_brackets;
            return;
        };
        if raw.is_empty() {
            return;
        }
        let (name, mut value) = raw
            .iter()
            .position(|&byte| byte == b'=')
            .map_or((None, raw), |at| (Some(&raw[..at]), &raw[at + 1..]));
        let mut offset = raw.len() - value.len();
        if name.is_some()
            && value.len() >= 2
            && matches!(value[0], b'"' | b'\'')
            && value.last() == value.first()
        {
            value = &value[1..value.len() - 1];
            offset += 1;
        }
        let start = end - raw.len() as u64 + offset as u64;
        let named = |keys: &[&[u8]]| {
            name.is_some_and(|key| keys.iter().any(|word| key.eq_ignore_ascii_case(word)))
        };
        if (name.is_none() || named(&[b"time", b"timestamp", b"ts", b"date"]))
            && is_timestamp(value)
        {
            emit(start..start + value.len() as u64, SyntaxKind::Number);
            return;
        }
        if ((self.in_header || self.in_brackets) && name.is_none())
            || named(&[b"level", b"lvl", b"severity"])
        {
            let word = value.strip_suffix(b":").unwrap_or(value);
            if let Some(kind) = severity(word) {
                emit(start..start + word.len() as u64, kind);
                self.in_header = false;
                return;
            }
        }
        self.in_header &= self.in_brackets || raw.iter().all(u8::is_ascii_digit);
    }
}

fn severity(word: &[u8]) -> Option<SyntaxKind> {
    use SyntaxKind::{Comment, Function, Literal, Type};
    const LEVELS: &[(&[u8], SyntaxKind)] = &[
        (b"trace", Comment),
        (b"debug", Comment),
        (b"info", Type),
        (b"notice", Type),
        (b"warn", Function),
        (b"warning", Function),
        (b"error", Literal),
        (b"err", Literal),
        (b"fatal", Literal),
        (b"critical", Literal),
        (b"crit", Literal),
        (b"alert", Literal),
        (b"emerg", Literal),
    ];
    LEVELS
        .iter()
        .find_map(|(name, kind)| word.eq_ignore_ascii_case(name).then_some(*kind))
}

/// 常见日志会把日期、时间分成两列，也会用 ISO 8601 的 T 连写。
fn is_timestamp(value: &[u8]) -> bool {
    if value.get(2) == Some(&b':') {
        return is_clock(value);
    }
    let Some((date, tail)) = value.split_at_checked(10) else {
        return false;
    };
    date[..4].iter().all(u8::is_ascii_digit)
        && matches!(date[4], b'-' | b'/')
        && date[7] == date[4]
        && decimal_pair(&date[5..7], 1, 12)
        && decimal_pair(&date[8..], 1, 31)
        && (tail.is_empty() || matches!(tail, [b'T' | b' ', clock @ ..] if is_clock(clock)))
}

fn is_clock(value: &[u8]) -> bool {
    let Some((clock, mut tail)) = value.split_at_checked(8) else {
        return false;
    };
    if clock[2] != b':'
        || clock[5] != b':'
        || !decimal_pair(&clock[..2], 0, 23)
        || !decimal_pair(&clock[3..5], 0, 59)
        || !decimal_pair(&clock[6..], 0, 60)
    {
        return false;
    }
    if matches!(tail.first(), Some(b'.' | b',')) {
        tail = &tail[1..];
        let digits = tail.iter().take_while(|byte| byte.is_ascii_digit()).count();
        if !(1..=9).contains(&digits) {
            return false;
        }
        tail = &tail[digits..];
    }
    match tail {
        b"" | b"Z" => true,
        [b'+' | b'-', hour @ .., b':', tens, ones] | [b'+' | b'-', hour @ .., tens, ones] => {
            decimal_pair(hour, 0, 23) && decimal_pair(&[*tens, *ones], 0, 59)
        }
        _ => false,
    }
}

fn decimal_pair(bytes: &[u8], min: u8, max: u8) -> bool {
    matches!(bytes, [a @ b'0'..=b'9', b @ b'0'..=b'9']
        if (min..=max).contains(&((a - b'0') * 10 + b - b'0')))
}

#[cfg(test)]
mod tests {
    use super::super::{SyntaxLanguage, tests::assert_chunk_colors};
    use super::SyntaxKind::{Comment, Function, Literal, Number, Type};

    #[test]
    fn timestamps_and_levels_survive_all_chunk_boundaries() {
        assert_chunk_colors(
            SyntaxLanguage::Log,
            &[
                ("[", None),
                ("2025-03-04T09:08:07.123456789+08:00", Some(Number)),
                ("][", None),
                ("DeBuG", Some(Comment)),
                ("] 中文消息\r\n", None),
                ("2025/03/05", Some(Number)),
                (" ", None),
                ("09:08:07,001", Some(Number)),
                (" 42 [worker-1] ", None),
                ("INFO", Some(Type)),
                (" ordinary error message\n", None),
                ("WARNing", Some(Function)),
                (": skipped\rts=\"", None),
                ("09:08:07Z", Some(Number)),
                ("\" severity=", None),
                ("fatal", Some(Literal)),
                (" message=done\n", None),
                ("[", None),
                ("ERROR", Some(Literal)),
                ("]", None),
            ],
        );
    }

    #[test]
    fn only_complete_log_fields_receive_color() {
        let long = "x".repeat(256);
        assert_chunk_colors(
            SyntaxLanguage::Log,
            &[
                ("information notice error 中文INFO\n", None),
                (
                    "24:70:09 2025-99-00 2025-01-01unfinished 09:00:00. 09:00:00+12345\n",
                    None,
                ),
                ("[WARNINGS] level=\"error code\" detail=INFO ", None),
                (&long, None),
                ("warn\n", None),
                ("level=\"", None),
                ("trace", Some(Comment)),
                ("\"", None),
            ],
        );
    }

    #[test]
    fn quoted_logfmt_messages_do_not_introduce_new_fields() {
        assert_chunk_colors(
            SyntaxLanguage::Log,
            &[
                (
                    r#"msg="retry [WARN] \"level=error\" 12:34:56" level="#,
                    None,
                ),
                ("info", Some(Type)),
                (r#" ts=""#, None),
                ("2025-03-04 09:08:07", Some(Number)),
                ("\"\nmsg=\"unfinished [ERROR]\r\n", None),
                ("DEBUG", Some(Comment)),
            ],
        );
    }
}
