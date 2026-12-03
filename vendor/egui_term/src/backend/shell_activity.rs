//! 后端读线程记录 Shell 自报的阶段，界面在关闭操作发生时读取同一份状态。
use std::sync::atomic::{AtomicU8, Ordering};

const READY: u8 = 1;
const EXECUTING: u8 = 2;
const NATIVE_PROMPT: u8 = 3;
const INPUT_BEFORE_FIRST_PROMPT: u8 = 4;

#[derive(Default)]
pub(super) struct ShellActivity(AtomicU8);

impl ShellActivity {
    /// 更新提示符状态并返回同一通知携带的命令；普通窗口标题不参与关闭保护。
    pub(super) fn report_title<'a>(&self, title: &'a str) -> Option<&'a str> {
        let (phase, command) = if let Some(report) = title.strip_prefix("vast-ps:") {
            // ConPTY 按帧合并标题并丢弃相同值。每个阶段带序号，同时携带相关命令。
            let (phase, report) = report.split_once(':')?;
            let (sequence, command) = report.split_once(':')?;
            sequence.parse::<u64>().ok()?;
            (phase, (!command.is_empty()).then_some(command))
        } else if let Some(phase) = title.strip_prefix("vast-shell:") {
            (phase, None)
        } else {
            return title.strip_prefix("vast-command:");
        };
        match phase {
            "busy" => self.0.store(EXECUTING, Ordering::Release),
            "ready" => self.0.store(READY, Ordering::Release),
            "native-prompt" => {
                // 启动期间可能已有提交排队；第一次提示符还没有处理它。
                self.0
                    .update(Ordering::AcqRel, Ordering::Acquire, |previous| {
                        if previous == INPUT_BEFORE_FIRST_PROMPT && command.is_none() {
                            EXECUTING
                        } else {
                            NATIVE_PROMPT
                        }
                    });
            }
            _ => return None,
        }
        command
    }

    /// 已知的执行和提示符状态立即返回；Windows 原生提示符空闲时再检查其子进程。
    pub(super) fn is_busy(&self) -> Option<bool> {
        match self.0.load(Ordering::Acquire) {
            READY => Some(false),
            EXECUTING => Some(true),
            #[cfg(windows)]
            0 | INPUT_BEFORE_FIRST_PROMPT => Some(true),
            _ => None,
        }
    }

    /// 原生读行模式无法报告执行前状态，提交后保护到下一次提示符，不保存输入内容。
    pub(super) fn submitted_input(&self, bytes: &[u8]) {
        if bytes.iter().any(|byte| matches!(byte, b'\r' | b'\n')) {
            self.0.update(
                Ordering::AcqRel,
                Ordering::Acquire,
                |previous| match previous {
                    0 => INPUT_BEFORE_FIRST_PROMPT,
                    NATIVE_PROMPT => EXECUTING,
                    other => other,
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_shell_protects_queued_input_and_clears_it_when_a_command_returns() {
        let state = ShellActivity::default();
        state.submitted_input(b"first\r");
        assert_eq!(state.report_title("vast-shell:native-prompt"), None);
        assert_eq!(state.is_busy(), Some(true));
        assert_eq!(state.report_title("vast-shell:native-prompt"), None);
        assert_eq!(state.is_busy(), None);
        state.submitted_input(b"edited");
        assert_eq!(state.is_busy(), None);
        state.submitted_input(b"\n");
        assert_eq!(state.report_title("vast-command:old"), Some("old"));
        assert_eq!(state.is_busy(), Some(true));
        assert_eq!(
            state.report_title("vast-ps:native-prompt:3:Read-Host"),
            Some("Read-Host")
        );
        assert_eq!(state.is_busy(), None);
        assert_eq!(state.report_title("vast-shell:ready"), None);
        state.submitted_input(b"\r");
        assert_eq!(state.is_busy(), Some(false));
    }

    #[test]
    fn powershell_reports_activity_even_when_only_the_last_title_reaches_the_terminal() {
        let state = ShellActivity::default();
        assert_eq!(
            state.report_title("vast-ps:busy:1:Read-Host x:y"),
            Some("Read-Host x:y")
        );
        assert_eq!(state.is_busy(), Some(true));
        assert_eq!(
            state.report_title("vast-ps:ready:2:Read-Host x:y"),
            Some("Read-Host x:y")
        );
        assert_eq!(state.is_busy(), Some(false));
        assert_eq!(
            state.report_title("vast-ps:native-prompt:broken:line"),
            None
        );
        assert_eq!(state.is_busy(), Some(false));
        assert_eq!(state.report_title("vast-ps:native-prompt:3:"), None);
        for next in ["vast-ps:native-prompt:4:", "vast-ps:native-prompt:5:"] {
            state.submitted_input(b"\r");
            assert_eq!(state.is_busy(), Some(true));
            assert_eq!(state.report_title(next), None);
            assert_eq!(state.is_busy(), None);
        }
    }
}
