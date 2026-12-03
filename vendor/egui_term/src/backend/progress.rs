//! 按窗格接收 OSC 9;4。进度来自程序的完整报告；普通正文和 Shell 执行阶段均不产生进度。

use std::time::{Duration, Instant};

/// 与 Ghostty 一样，程序异常结束且未清理时，最后一次上报的进度会自动消失。
pub const TERMINAL_PROGRESS_TIMEOUT: Duration = Duration::from_secs(15);

/// 应用请求绘制的进度。数值是 0 到 100 的整数百分比。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalProgress {
    Normal(u8),
    Indeterminate,
    Error(u8),
    Paused(u8),
}

#[derive(Clone, Copy, Default)]
pub(super) struct ProgressState {
    latest: Option<(TerminalProgress, Instant)>,
    // 未知进度只改变显示形式，随后不带数值的暂停或错误仍沿用此前的百分比。
    percent: u8,
}

impl ProgressState {
    /// 按报告时间判断是否仍有效；连续上报相同数值也会刷新期限。
    pub(super) fn active(self, now: Instant) -> Option<(TerminalProgress, Instant)> {
        self.latest
            .filter(|(_, last)| now.duration_since(*last) < TERMINAL_PROGRESS_TIMEOUT)
    }

    /// 仅完整合法的参数会改变状态并返回真。异常报告保留上次上报及其原有期限。
    fn apply(&mut self, args: &[u8], now: Instant) -> bool {
        let Some((&kind @ b'0'..=b'4', rest)) = args.split_first() else {
            return false;
        };
        let value = match rest {
            [] | [b';'] => None,
            [b';', digits @ ..] => {
                let Ok(value) = std::str::from_utf8(digits)
                    .expect("进度参数只收集 ASCII 字节")
                    .parse::<u64>()
                else {
                    return false;
                };
                Some(value.min(100) as u8)
            }
            _ => return false,
        };
        let previous = if self.active(now).is_some() {
            self.percent
        } else {
            0
        };
        self.percent = match kind {
            b'0' => 0,
            b'1' => value.unwrap_or(0),
            b'3' => previous,
            _ => value.unwrap_or(previous),
        };
        let progress = match kind {
            b'1' => Some(TerminalProgress::Normal(self.percent)),
            b'2' => Some(TerminalProgress::Error(self.percent)),
            b'3' => Some(TerminalProgress::Indeterminate),
            b'4' => Some(TerminalProgress::Paused(self.percent)),
            _ => None,
        };
        self.latest = progress.map(|progress| (progress, now));
        true
    }
}

const HEADER: &[u8] = b"9;4;";
// 状态、分号及一个 u64 的十进制表示足以覆盖有效数值，无需为任意终端输出分配空间。
const MAX_ARGUMENTS: usize = 2 + u64::MAX.ilog10() as usize + 1;

#[derive(Clone, Copy, Default)]
enum Scan {
    #[default]
    Text,
    Escape,
    Header(usize),
    Arguments,
    Terminator,
    ControlString,
    ControlStringEscape,
}

#[derive(Default)]
pub(super) struct ProgressParser {
    scan: Scan,
    args: [u8; MAX_ARGUMENTS],
    length: usize,
    progress: ProgressState,
}

impl ProgressParser {
    /// 保留跨读取的前缀和参数，每批只向界面交付最后的状态；无报告的输出无需获取共享锁。
    pub(super) fn read(&mut self, mut bytes: &[u8]) -> Option<ProgressState> {
        let mut reported = false;
        while !bytes.is_empty() {
            if matches!(self.scan, Scan::Text) {
                let Some(offset) = bytes.iter().position(|&byte| byte == 0x1b) else {
                    break;
                };
                bytes = &bytes[offset..];
            }
            let byte = bytes[0];
            bytes = &bytes[1..];
            self.scan = match (self.scan, byte) {
                (_, 0x18 | 0x1a) => Scan::Text,
                // 控制串里的双 ESC 可表示封装的数据；单独的 ESC 也能中断旧串并开启新命令。
                (Scan::ControlString, 0x1b) => Scan::ControlStringEscape,
                (Scan::ControlString, 0x9c) => Scan::Text,
                (Scan::ControlString, _) | (Scan::ControlStringEscape, 0x1b) => Scan::ControlString,
                (
                    Scan::Escape | Scan::Terminator | Scan::ControlStringEscape,
                    b'P' | b'X' | b'^' | b'_',
                ) => Scan::ControlString,
                (Scan::Arguments, 0x07) | (Scan::Terminator, b'\\') => {
                    reported |= self
                        .progress
                        .apply(&self.args[..self.length], Instant::now());
                    Scan::Text
                }
                (Scan::Arguments, 0x1b) => Scan::Terminator,
                // 被下一条 OSC 打断的报告不可发布，新的前缀仍可跨读取继续。
                (Scan::Escape | Scan::Terminator | Scan::ControlStringEscape, b']') => {
                    Scan::Header(0)
                }
                (_, 0x1b) => Scan::Escape,
                (Scan::Header(i), byte) if byte == HEADER[i] => {
                    if i + 1 == HEADER.len() {
                        self.length = 0;
                        Scan::Arguments
                    } else {
                        Scan::Header(i + 1)
                    }
                }
                (Scan::Arguments, b'0'..=b'9' | b';') if self.length < self.args.len() => {
                    self.args[self.length] = byte;
                    self.length += 1;
                    Scan::Arguments
                }
                _ => Scan::Text,
            };
        }
        reported.then_some(self.progress)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_and_indeterminate_reports_survive_all_read_boundaries() {
        for (sequence, expected) in [
            (&b"\x1b]9;4;1;42\x07"[..], TerminalProgress::Normal(42)),
            (b"\x1b]9;4;3\x1b\\", TerminalProgress::Indeterminate),
            (
                b"\x1bPqpayload\x9c\x1b]9;4;3\x07",
                TerminalProgress::Indeterminate,
            ),
            (b"\x1b]9;4;1\x1b\\", TerminalProgress::Normal(0)),
            (
                b"\x1bPqpartial\x1b]9;4;3\x07",
                TerminalProgress::Indeterminate,
            ),
            (
                b"\x1b]9;4;1;18446744073709551615\x07",
                TerminalProgress::Normal(100),
            ),
            (b"\x1b]9;4;4;8\x07", TerminalProgress::Paused(8)),
            (b"\x1b]9;4;2;53\x1b\\", TerminalProgress::Error(53)),
        ] {
            for split in 0..sequence.len() {
                let mut parser = ProgressParser::default();
                assert!(parser.read(&sequence[..split]).is_none());
                let report = parser.read(&sequence[split..]).unwrap();
                assert_eq!(report.active(Instant::now()).unwrap().0, expected);
            }
        }
    }

    #[test]
    fn batches_changes_and_keeps_the_last_percent_until_explicit_clear() {
        let mut parser = ProgressParser::default();
        let report = parser
            .read(b"\x1b]9;4;1;64\x07\x1b]9;4;3;1\x07\x1b]9;4;2\x07")
            .unwrap();
        assert_eq!(
            report.active(Instant::now()).unwrap().0,
            TerminalProgress::Error(64)
        );
        let report = parser.read(b"\x1b]9;4;0\x1b\\").unwrap();
        assert!(report.active(Instant::now()).is_none());
        let report = parser.read(b"\x1b]9;4;4\x07").unwrap();
        assert_eq!(
            report.active(Instant::now()).unwrap().0,
            TerminalProgress::Paused(0)
        );
    }

    #[test]
    fn ordinary_output_cancellations_and_malformed_sequences_leave_progress_alone() {
        let mut parser = ProgressParser::default();
        let before = parser.read(b"\x1b]9;4;1;21\x07").unwrap().latest;
        for bytes in [
            &b"download 70% \r\x1b[2K\\"[..],
            b"\x1b]2;vast-shell:busy\x07\x1b]9;9;9;4;1;99\x07",
            b"\x1bPtmux;\x1b\x1b]9;4;1;99\x07\x1b\\",
            b"\x1b]9;4;3\x18\x07\x1b]9;4;1;9\x1a\x1b\\",
            b"\x1b]9;4;1;84\x1b[2K\x1b]9;4;5;94\x07",
            b"\x1b]9;4;1;-4\x07\x1b]9;4;1;1;2\x07\x1b]9;4;1;4_2\x07",
            b"\x1b]9;4;1;18446744073709551616\x07\x1b]9;4;1;0000000000000000000042\x07",
        ] {
            for byte in bytes.chunks(1) {
                assert!(parser.read(byte).is_none());
            }
            assert_eq!(parser.progress.latest, before);
        }
        let recovered = parser.read(b"\x1b]9;4;1;99\x1b]9;4;3\x07").unwrap();
        assert_eq!(recovered.latest.unwrap().0, TerminalProgress::Indeterminate);
    }

    #[test]
    fn repeated_reports_refresh_the_timeout_and_expiry_discards_the_old_percent() {
        let mut state = ProgressState::default();
        let start = Instant::now();
        let refresh = start + Duration::from_secs(10);
        assert!(state.apply(b"1;80", start));
        assert!(state.apply(b"1;80", refresh));
        assert_eq!(
            state.active(start + TERMINAL_PROGRESS_TIMEOUT),
            Some((TerminalProgress::Normal(80), refresh))
        );
        let expired = refresh + TERMINAL_PROGRESS_TIMEOUT;
        assert!(state.active(expired).is_none());
        assert!(state.apply(b"2", expired));
        assert_eq!(
            state.active(expired),
            Some((TerminalProgress::Error(0), expired))
        );
    }
}
