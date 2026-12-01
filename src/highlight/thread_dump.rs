//! HotSpot 线程转储与应用日志可以混排，仅在行首结构完整时切换着色规则。

mod crash_report;

use super::{SyntaxKind, log::LogLexer};
use std::ops::Range;

// 只暂存可能属于转储的行首，以限制超长日志行的检查点和页面前瞻。
pub(super) const LINE_PREFIX_LIMIT: u64 = 512;

#[derive(Clone, Copy, Debug, Default)]
enum LineMode {
    #[default]
    Start,
    Candidate,
    Ordinary,
    Dump,
}

#[derive(Clone, Debug, Default)]
pub(super) struct ThreadDumpLexer {
    log: LogLexer,
    prefix: Vec<u8>,
    mode: LineMode,
}

impl ThreadDumpLexer {
    /// 按连续的词法字节流返回绝对着色区间，换行和文件末尾均可确认最后一个字段。
    pub(super) fn scan(
        &mut self,
        mut bytes: &[u8],
        mut start: u64,
        eof: bool,
        mut emit: impl FnMut(Range<u64>, SyntaxKind),
    ) {
        while let Some(end) = memchr::memchr2(b'\r', b'\n', bytes) {
            self.scan_line(&bytes[..end], start, true, &mut emit);
            self.log
                .scan(&bytes[end..=end], start + end as u64, false, &mut emit);
            self.mode = LineMode::Start;
            bytes = &bytes[end + 1..];
            start += end as u64 + 1;
        }
        self.scan_line(bytes, start, eof, &mut emit);
        if eof {
            self.log.scan(&[], start + bytes.len() as u64, true, emit);
        }
    }

    /// 只有可能产生转储标记的行才暂存前缀。普通日志继续使用原有的流式字段规则。
    fn scan_line(
        &mut self,
        mut bytes: &[u8],
        mut start: u64,
        finished: bool,
        emit: &mut impl FnMut(Range<u64>, SyntaxKind),
    ) {
        if matches!(self.mode, LineMode::Start) {
            let indent = bytes
                .iter()
                .take_while(|&&b| matches!(b, b' ' | b'\t'))
                .count();
            bytes = &bytes[indent..];
            start += indent as u64;
            let Some(&first) = bytes.first() else { return };
            self.mode = if matches!(
                first,
                b'"' | b'F' | b'j' | b'a' | b'-' | b'L' | b'#' | b'C' | b'S'
            ) {
                LineMode::Candidate
            } else {
                LineMode::Ordinary
            };
        }
        if matches!(self.mode, LineMode::Candidate) {
            let origin = start - self.prefix.len() as u64;
            let count = bytes
                .len()
                .min(LINE_PREFIX_LIMIT as usize - self.prefix.len());
            self.prefix.extend_from_slice(&bytes[..count]);
            let prefix = if self.prefix.len() == LINE_PREFIX_LIMIT as usize {
                // 缓冲区截断时只着色到最近的完整词，避免拆开多字节字符或截断的数字。
                let end = self
                    .prefix
                    .iter()
                    .rposition(u8::is_ascii_whitespace)
                    .unwrap_or(0);
                &self.prefix[..end]
            } else if finished {
                self.prefix.as_slice()
            } else {
                return;
            };
            if paint_line(prefix, &mut |r, kind| {
                emit(origin + r.start as u64..origin + r.end as u64, kind)
            }) {
                self.mode = LineMode::Dump;
            } else {
                self.log.scan(&self.prefix, origin, false, &mut *emit);
                self.mode = LineMode::Ordinary;
            }
            self.prefix.clear();
            bytes = &bytes[count..];
            start += count as u64;
        }
        if matches!(self.mode, LineMode::Ordinary) {
            self.log.scan(bytes, start, false, emit);
        }
    }
}

fn words(bytes: &[u8]) -> impl Iterator<Item = (usize, &[u8])> {
    let mut offset = 0;
    bytes
        .split(u8::is_ascii_whitespace)
        .filter_map(move |word| {
            let at = offset;
            offset += word.len() + 1;
            (!word.is_empty()).then_some((at, word))
        })
}

const VM_HEADER: &[u8] = b"Full thread dump";
const STATE_LABEL: &[u8] = b"java.lang.Thread.State:";

/// JVM 标头还带有虚拟机名称，用于区分普通日志里提及线程转储的文字。
pub(super) fn is_vm_header(line: &[u8]) -> bool {
    line.strip_prefix(VM_HEADER)
        .filter(|tail| tail.first().is_some_and(u8::is_ascii_whitespace))
        .is_some_and(|vm| words(vm).any(|(_, w)| matches!(w, b"VM" | b"VM:")))
}

/// 为格式识别和实际着色返回同一个已知线程状态的位置和类别。
pub(super) fn thread_state(line: &[u8]) -> Option<(Range<usize>, SyntaxKind)> {
    use SyntaxKind::{Function, Keyword, Literal, Type};
    let tail = line.strip_prefix(STATE_LABEL)?;
    if !tail.first().is_some_and(u8::is_ascii_whitespace) {
        return None;
    }
    let (offset, state) = words(tail).next()?;
    let kind = match state {
        b"RUNNABLE" => Type,
        b"WAITING" | b"TIMED_WAITING" => Function,
        b"BLOCKED" => Literal,
        b"NEW" | b"TERMINATED" => Keyword,
        _ => return None,
    };
    let at = STATE_LABEL.len() + offset;
    Some((at..at + state.len(), kind))
}

fn paint_line(line: &[u8], emit: &mut impl FnMut(Range<usize>, SyntaxKind)) -> bool {
    use SyntaxKind::{Keyword, Literal};
    if is_vm_header(line) {
        emit(0..VM_HEADER.len(), Keyword);
        return true;
    }
    let trimmed = line.trim_ascii_end();
    if trimmed == b"Found one Java-level deadlock:" {
        emit(0..trimmed.len(), Literal);
        return true;
    }
    if trimmed == b"Locked ownable synchronizers:" {
        emit(0..b"Locked ownable synchronizers:".len(), Keyword);
        return true;
    }
    if let Some((state, kind)) = thread_state(line) {
        emit(0..STATE_LABEL.len(), Keyword);
        emit(state, kind);
        return true;
    }
    match line.first() {
        Some(b'"') => paint_header(line, emit),
        Some(b'a') => paint_frame(line, emit),
        Some(b'-') if !line.starts_with(b"---") => paint_lock(line, emit),
        Some(b'#' | b'C' | b'S' | b'-') => crash_report::paint_line(line, emit).is_some(),
        _ => false,
    }
}

fn header_field(word: &[u8]) -> Option<usize> {
    let at = memchr::memchr(b'=', word)?;
    let value = &word[at + 1..];
    let valid = match &word[..at] {
        b"prio" | b"os_prio" => decimal(value.strip_prefix(b"-").unwrap_or(value)),
        b"tid" | b"nid" => match value.strip_prefix(b"0x") {
            Some(hex) => !hex.is_empty() && hex.iter().all(u8::is_ascii_hexdigit),
            None => decimal(value),
        },
        b"cpu" | b"elapsed" => value
            .strip_suffix(b"ms")
            .or_else(|| value.strip_suffix(b"s"))
            .is_some_and(|n| match memchr::memchr(b'.', n) {
                Some(dot) => decimal(&n[..dot]) && decimal(&n[dot + 1..]),
                None => decimal(n),
            }),
        _ => false,
    };
    valid.then_some(at)
}

fn decimal(bytes: &[u8]) -> bool {
    !bytes.is_empty() && bytes.iter().all(u8::is_ascii_digit)
}

fn thread_id(word: &[u8]) -> bool {
    word.strip_prefix(b"#").is_some_and(decimal)
}

/// 线程名称可含空格和引号。只有名称后带 HotSpot 编号或调度字段时才返回其结束位置。
pub(super) fn thread_name_end(line: &[u8]) -> Option<usize> {
    let name = line.strip_prefix(b"\"")?;
    let end = memchr::memrchr(b'"', name)? + 2;
    (line.get(end).is_some_and(u8::is_ascii_whitespace)
        && words(&line[end..]).any(|(_, w)| thread_id(w) || header_field(w).is_some()))
    .then_some(end)
}

fn paint_header(line: &[u8], emit: &mut impl FnMut(Range<usize>, SyntaxKind)) -> bool {
    use SyntaxKind::{Keyword, Number, Property, String};
    let Some(quote) = thread_name_end(line) else {
        return false;
    };
    emit(0..quote, String);
    for (offset, w) in words(&line[quote..]) {
        let at = quote + offset;
        if thread_id(w) {
            emit(at..at + w.len(), Number);
        } else if w == b"daemon" {
            emit(at..at + w.len(), Keyword);
        } else if let Some(eq) = header_field(w) {
            emit(at..at + eq, Property);
            emit(at + eq + 1..at + w.len(), Number);
        }
    }
    true
}

/// 支持带模块名与版本的 JVM 栈帧。必须先确认类、方法、括号和源位置再输出区间。
fn paint_frame(line: &[u8], emit: &mut impl FnMut(Range<usize>, SyntaxKind)) -> bool {
    use SyntaxKind::{Comment, Function, Keyword, Number, String, Type};
    if !line.starts_with(b"at") || !line.get(2).is_some_and(u8::is_ascii_whitespace) {
        return false;
    }
    let call = line[2..].trim_ascii_start();
    let start = line.len() - call.len();
    let Some(open) = memchr::memchr(b'(', call) else {
        return false;
    };
    let target = &call[..open];
    let Some(dot) = memchr::memrchr(b'.', target) else {
        return false;
    };
    let class = memchr::memrchr(b'/', target).map_or(0, |slash| slash + 1);
    if class >= dot || dot + 1 == open || target.iter().any(u8::is_ascii_whitespace) {
        return false;
    }
    let Some(close) = memchr::memchr(b')', &call[open + 1..]) else {
        return false;
    };
    let location = &call[open + 1..open + 1 + close];
    // jstack 可把模块及版本放在文件名或 Native Method 前面。
    let source_start = memchr::memrchr(b'/', location).map_or(0, |slash| slash + 1);
    let source = &location[source_start..];
    let special = matches!(
        source,
        b"Native Method" | b"Unknown Source" | b"Compiled Code"
    );
    if !special && (!source.contains(&b'.') || source.iter().any(u8::is_ascii_whitespace)) {
        return false;
    }
    emit(0..2, Keyword);
    emit(start + class..start + dot, Type);
    emit(start + dot + 1..start + open, Function);
    let at = start + open + 1 + source_start;
    let colon = memchr::memrchr(b':', source).filter(|&i| decimal(&source[i + 1..]));
    if let Some(i) = colon {
        emit(at..at + i, String);
        emit(at + i + 1..at + source.len(), Number);
    } else {
        emit(
            at..at + source.len(),
            if special { Comment } else { String },
        );
    }
    true
}

/// 锁说明只有同时包含已知动作和有效地址时才高亮；自有同步器列表可直接列出地址。
fn paint_lock(line: &[u8], emit: &mut impl FnMut(Range<usize>, SyntaxKind)) -> bool {
    use SyntaxKind::{Keyword, Number, Type};
    let Some(open) = memchr::memchr(b'<', line) else {
        return false;
    };
    let action = line[1..open].trim_ascii();
    if !matches!(
        action,
        b"" | b"locked"
            | b"waiting on"
            | b"waiting to lock"
            | b"parking to wait for"
            | b"waiting to re-lock in wait()"
            | b"eliminated"
    ) {
        return false;
    }
    let Some(tail) = line[open..].strip_prefix(b"<0x") else {
        return false;
    };
    let Some(close) = memchr::memchr(b'>', tail) else {
        return false;
    };
    if close == 0 || !tail[..close].iter().all(u8::is_ascii_hexdigit) {
        return false;
    }
    if !action.is_empty() {
        let at = 1 + line[1..open].len() - line[1..open].trim_ascii_start().len();
        emit(at..at + action.len(), Keyword);
    }
    let end = open + 3 + close + 1;
    emit(open..end, Number);
    let after = line[end..].trim_ascii_start();
    if let Some(class) = after
        .strip_prefix(b"(a ")
        .or_else(|| after.strip_prefix(b"(an "))
        && let Some(close) = memchr::memchr(b')', class)
        && close > 0
        && !class[..close].iter().any(u8::is_ascii_whitespace)
    {
        let at = line.len() - class.len();
        emit(at..at + close, Type);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::super::{SyntaxLanguage, tests::assert_chunk_colors};
    use super::SyntaxKind::{Comment, Function, Keyword, Literal, Number, Property, String, Type};

    #[test]
    fn recognizes_hotspot_headers_and_complete_state_words() {
        for header in [
            b"Full thread dump Java HotSpot(TM) 64-Bit Server VM (25.402-b06 mixed mode):"
                .as_slice(),
            b"Full thread dump OpenJDK 64-Bit Server VM (21.0.1 mixed mode, sharing):",
        ] {
            assert!(super::is_vm_header(header));
        }
        assert!(!super::is_vm_header(b"Full thread dump from JVM docs"));
        let name = br#""worker "alpha"""#;
        for fields in [
            b" daemon prio=5 tid=0x46 nid=0x2".as_slice(),
            b" #23 [2145] daemon prio=5 os_prio=0 cpu=0.01ms elapsed=1.00s",
        ] {
            assert_eq!(
                super::thread_name_end(&[name.as_slice(), fields].concat()),
                Some(name.len())
            );
        }
        for value in [
            "NEW",
            "RUNNABLE",
            "BLOCKED",
            "WAITING",
            "TIMED_WAITING",
            "TERMINATED",
        ] {
            let line = format!("java.lang.Thread.State: {value}");
            let (span, _) = super::thread_state(line.as_bytes()).unwrap();
            assert_eq!(&line[span], value);
        }
        assert!(super::thread_state(b"java.lang.Thread.State:").is_none());
        assert!(super::thread_state(b"java.lang.Thread.State: RUNNABLE?").is_none());
    }

    #[test]
    fn thread_records_and_application_logs_can_share_a_stream() {
        assert_chunk_colors(
            SyntaxLanguage::Log,
            &[
                ("Full thread dump", Some(Keyword)),
                (" OpenJDK VM:\r\n", None),
                ("\"工作线程 one\"", Some(String)),
                (" ", None),
                ("#12", Some(Number)),
                (" ", None),
                ("daemon", Some(Keyword)),
                (" ", None),
                ("prio", Some(Property)),
                ("=", None),
                ("5", Some(Number)),
                (" ", None),
                ("nid", Some(Property)),
                ("=", None),
                ("0xFA", Some(Number)),
                (" ", None),
                ("os_prio", Some(Property)),
                ("=", None),
                ("-1", Some(Number)),
                (" ", None),
                ("cpu", Some(Property)),
                ("=", None),
                ("12.30ms", Some(Number)),
                (" waiting on condition\r\n    ", None),
                ("java.lang.Thread.State:", Some(Keyword)),
                (" ", None),
                ("BLOCKED", Some(Literal)),
                (" (on object monitor)\n\t", None),
                ("at", Some(Keyword)),
                (" java.base@17/", None),
                ("java.lang.Thread", Some(Type)),
                (".", None),
                ("run", Some(Function)),
                ("(", None),
                ("Thread.java", Some(String)),
                (":", None),
                ("42", Some(Number)),
                (")\n  - ", None),
                ("waiting to lock", Some(Keyword)),
                (" ", None),
                ("<0x0cAF>", Some(Number)),
                (" (a ", None),
                ("example.Worker", Some(Type)),
                (")\n", None),
                ("INFO", Some(Type)),
                (" end", None),
            ],
        );
    }

    #[test]
    fn special_frames_locks_and_wait_states_are_distinct() {
        assert_chunk_colors(
            SyntaxLanguage::Log,
            &[
                ("java.lang.Thread.State:", Some(Keyword)),
                (" ", None),
                ("RUNNABLE", Some(Type)),
                ("\n", None),
                ("java.lang.Thread.State:", Some(Keyword)),
                (" ", None),
                ("TIMED_WAITING", Some(Function)),
                (" (sleeping)\n\t", None),
                ("at", Some(Keyword)),
                (" ", None),
                ("example.Main", Some(Type)),
                (".", None),
                ("sleep", Some(Function)),
                ("(java.base@17/", None),
                ("Native Method", Some(Comment)),
                (")\n", None),
                ("Locked ownable synchronizers:", Some(Keyword)),
                ("\n   - ", None),
                ("<0x00cc>", Some(Number)),
                (" (an ", None),
                ("example.Sync", Some(Type)),
                (")\n", None),
                ("Found one Java-level deadlock:", Some(Literal)),
            ],
        );
    }

    #[test]
    fn incomplete_or_similar_messages_still_follow_ordinary_log_rules() {
        let long = "x".repeat(super::LINE_PREFIX_LIMIT as usize);
        assert_chunk_colors(
            SyntaxLanguage::Log,
            &[
                (
                    "\"unfinished #12\n\"quoted text\"\nat noon\nat example.Worker.run(Missing\n",
                    None,
                ),
                (
                    "- locked <0xGG>\njava.lang.Thread.State: RUNNABLE_EXTRA\n\"invalid\" tid=0xQQ\n",
                    None,
                ),
                ("\"", None),
                (&long, None),
                ("\" level=", None),
                ("error", Some(Literal)),
                ("\n- locked <0x", None),
            ],
        );
    }

    #[test]
    fn long_header_keeps_confirmed_fields_and_resets_at_the_next_line() {
        let tail = "x".repeat(super::LINE_PREFIX_LIMIT as usize + 1);
        assert_chunk_colors(
            SyntaxLanguage::Log,
            &[
                ("\"worker\"", Some(String)),
                (" ", None),
                ("#2", Some(Number)),
                (" ", None),
                (&tail, None),
                ("\n", None),
                ("WARN", Some(Function)),
            ],
        );
    }
}
