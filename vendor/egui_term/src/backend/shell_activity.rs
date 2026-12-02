//! 后端读线程记录 Shell 自报的阶段，界面在关闭操作发生时读取同一份状态。
use std::sync::atomic::{AtomicU8, Ordering};

const READY: u8 = 1;
const EXECUTING: u8 = 2;
const NATIVE_PROMPT: u8 = 3;
const INPUT_BEFORE_FIRST_PROMPT: u8 = 4;

#[derive(Default)]
pub(super) struct ShellActivity(AtomicU8);

impl ShellActivity {
    /// 专用通知以外的标题交回普通命令标题逻辑，不能影响会话的关闭保护。
    pub(super) fn report(&self, marker: &str) -> bool {
        match marker {
            "vast-shell:busy" => self.0.store(EXECUTING, Ordering::Release),
            "vast-shell:ready" => self.0.store(READY, Ordering::Release),
            "vast-shell:native-prompt" => {
                // 启动期间可能已有提交排队；第一次提示符还没有处理它。
                self.0
                    .update(Ordering::AcqRel, Ordering::Acquire, |previous| {
                        if previous == INPUT_BEFORE_FIRST_PROMPT {
                            EXECUTING
                        } else {
                            NATIVE_PROMPT
                        }
                    });
            }
            _ => return false,
        }
        true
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
        assert!(state.report("vast-shell:native-prompt"));
        assert_eq!(state.is_busy(), Some(true));
        assert!(state.report("vast-shell:native-prompt"));
        assert_eq!(state.is_busy(), None);
        state.submitted_input(b"edited");
        assert_eq!(state.is_busy(), None);
        state.submitted_input(b"\n");
        assert!(!state.report("vast-command:old"));
        assert_eq!(state.is_busy(), Some(true));
        assert!(state.report("vast-shell:native-prompt"));
        assert_eq!(state.is_busy(), None);
        assert!(state.report("vast-shell:ready"));
        state.submitted_input(b"\r");
        assert_eq!(state.is_busy(), Some(false));
    }
}
