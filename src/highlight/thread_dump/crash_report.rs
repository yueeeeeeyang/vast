//! HotSpot 崩溃报告的诊断字段可以从行首结构独立识别，适用于远跳和普通日志混排。

use super::SyntaxKind;
use std::ops::Range;

const CURRENT_THREAD: &[u8] = b"Current thread (";
const STACK: &[u8] = b"Stack:";

/// 匹配完整的诊断结构后才交付词元，保留普通说明文字和损坏字段的正文色。
pub(super) fn paint_line(
    line: &[u8],
    emit: &mut impl FnMut(Range<usize>, SyntaxKind),
) -> Option<()> {
    use SyntaxKind::{Keyword, Literal, Number, String, Type};
    match line.first() {
        Some(b'-') => {
            let line = line.trim_ascii_end();
            if !line.ends_with(b"---") {
                return None;
            }
            let start = line.iter().position(|&b| b != b'-')?;
            let tail = line[start..].trim_ascii_start();
            let end = tail.iter().rposition(|&b| b != b'-')?;
            let title = tail[..=end].trim_ascii_end();
            if !matches!(
                title,
                b"T H R E A D" | b"P R O C E S S" | b"S Y S T E M" | b"S U M M A R Y"
            ) {
                return None;
            }
            let at = line.len() - tail.len();
            emit(at..at + title.len(), Keyword);
        }
        Some(b'#') => {
            let text = line[1..].trim_ascii_start();
            const PID: &[u8] = b"), pid=";
            let label = if let Some(details) = text.strip_prefix(b"Out of Memory Error (")
                && memchr::memmem::find(details, PID)
                    .and_then(|at| details.get(at + PID.len()))
                    .is_some_and(u8::is_ascii_digit)
            {
                b"Out of Memory Error".as_slice()
            } else if matches!(
                text.trim_ascii_end(),
                b"There is insufficient memory for the Java Runtime Environment to continue."
                    | b"A fatal error has been detected by the Java Runtime Environment:"
            ) {
                text.trim_ascii_end()
            } else {
                return None;
            };
            let at = line.len() - text.len();
            emit(at..at + label.len(), Literal);
        }
        Some(b'C') => {
            let thread = line.strip_prefix(CURRENT_THREAD)?;
            let address = address_prefix(thread)?;
            let body = thread[address.len()..]
                .strip_prefix(b"):")?
                .trim_ascii_start();
            let name = body.strip_prefix(b"JavaThread ")?.trim_ascii_start();
            let end = memchr::memchr(b'"', name.strip_prefix(b"\"")?)?;
            let at = line.len() - body.len();
            let name_at = line.len() - name.len();
            emit(0..b"Current thread".len(), Keyword);
            emit(
                CURRENT_THREAD.len()..CURRENT_THREAD.len() + address.len(),
                Number,
            );
            emit(at..at + b"JavaThread".len(), Type);
            emit(name_at..name_at + end + 2, String);
        }
        Some(b'S') => {
            let list = line
                .strip_prefix(STACK)?
                .trim_ascii_start()
                .strip_prefix(b"[")?
                .trim_ascii_start();
            let low = address_prefix(list)?;
            let next = list[low.len()..]
                .trim_ascii_start()
                .strip_prefix(b",")?
                .trim_ascii_start();
            let high = address_prefix(next)?;
            if !matches!(
                next[high.len()..].trim_ascii_start().first(),
                Some(b']' | b')')
            ) {
                return None;
            }
            let low_at = line.len() - list.len();
            let high_at = line.len() - next.len();
            emit(0..STACK.len(), Keyword);
            emit(low_at..low_at + low.len(), Number);
            emit(high_at..high_at + high.len(), Number);
        }
        _ => return None,
    }
    Some(())
}

fn address_prefix(bytes: &[u8]) -> Option<&[u8]> {
    let digits = bytes
        .strip_prefix(b"0x")?
        .iter()
        .take_while(|b| b.is_ascii_hexdigit())
        .count();
    (digits > 0).then(|| &bytes[..2 + digits])
}

#[cfg(test)]
mod tests {
    use crate::highlight::{SyntaxKind::*, SyntaxLanguage, tests::assert_chunk_colors};

    #[test]
    fn fatal_report_labels_are_distinct_from_its_advice_across_chunks() {
        assert_chunk_colors(
            SyntaxLanguage::Log,
            &[
                ("# ", None),
                (
                    "There is insufficient memory for the Java Runtime Environment to continue.",
                    Some(Literal),
                ),
                (
                    "\r\n# Possible solutions:\n#   Reduce memory load on the system\n# ",
                    None,
                ),
                ("Out of Memory Error", Some(Literal)),
                (
                    " (allocation.cpp:390), pid=24, tid=0x45\n---------------  ",
                    None,
                ),
                ("T H R E A D", Some(Keyword)),
                ("  ---------------\n", None),
                ("Current thread", Some(Keyword)),
                (" (", None),
                ("0xabc", Some(Number)),
                ("):  ", None),
                ("JavaThread", Some(Type)),
                (" ", None),
                ("\"编译线程 0\"", Some(String)),
                (" daemon [_thread_in_native, id=24]\n", None),
                ("Stack:", Some(Keyword)),
                (" [", None),
                ("0x100", Some(Number)),
                (",", None),
                ("0x400", Some(Number)),
                ("]", None),
            ],
        );
    }

    #[test]
    fn prose_and_incomplete_crash_report_fields_keep_their_normal_colors() {
        assert_chunk_colors(
            SyntaxLanguage::Log,
            &[
                (
                    "--- ordinary heading ---\n--- T H R E A D --- junk ---\n",
                    None,
                ),
                (
                    "# Out of Memory Error in example\n# Possible reasons:\n",
                    None,
                ),
                (
                    "Current thread (0xZZ): JavaThread \"worker\"\nCurrent thread (0x12): JavaThread \"unfinished\n",
                    None,
                ),
                (
                    "Stack: [app, data]\nStack: [0x123,0xGG]\nStack: [0x123,0xA3\n",
                    None,
                ),
                ("WARN", Some(Function)),
            ],
        );
    }
}
