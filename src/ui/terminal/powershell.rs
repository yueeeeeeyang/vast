//! 在交互式会话内保留用户的提示符，为 ConPTY 补充 Windows 终端通用的目录通知。

// 首先调用已加载的提示符，保留主题输出及其对上一条命令状态的判断。
// 目录只作为 OSC 9;9 的数据写给控制台；使用物理路径也支持自定义 PSDrive。
const INSTALL_PROMPT: &str = r#"
$global:__VastOriginalPrompt = $function:prompt
function global:prompt {
    $promptText = & $global:__VastOriginalPrompt
    $directory = $ExecutionContext.SessionState.Path.CurrentFileSystemLocation.ProviderPath
    $Host.UI.Write(('{0}]9;9;{1}{2}{1}{3}' -f [char]27, [char]34, $directory, [char]7))
    $promptText
}
"#;

/// 以固定启动参数安装当前进程的提示符，PowerShell 仍按默认顺序加载用户配置。
pub(super) fn interactive_args() -> Vec<String> {
    ["-NoExit", "-Command", INSTALL_PROMPT]
        .map(str::to_owned)
        .into()
}

#[cfg(test)]
mod tests {
    use super::{
        super::{TerminalPane, system_powershell},
        INSTALL_PROMPT, interactive_args,
    };
    use eframe::egui;
    use std::{
        fs, thread,
        time::{Duration, Instant},
    };

    /// 每帧走生产输入与通知入口，超时报告最后的工作目录和进程状态。
    fn wait_for(
        ctx: &egui::Context,
        terminal: &mut TerminalPane,
        ready: impl Fn(&TerminalPane) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !ready(terminal) {
            assert!(
                Instant::now() < deadline,
                "终端目录 {}，状态 {}",
                terminal.directory().display(),
                terminal.status()
            );
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(720.0, 280.0),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        terminal.show(ui, true);
                    });
                },
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn interactive_powershell_reports_location_changes_and_keeps_the_existing_prompt() {
        let root = tempfile::tempdir().unwrap();
        let child = root.path().join("目录 空格'$&;[#]%");
        let nested = child.join("子目录");
        fs::create_dir_all(&nested).unwrap();
        let ctx = egui::Context::default();
        let mut args = interactive_args();
        assert_eq!(args.pop().as_deref(), Some(INSTALL_PROMPT));
        // 注入测试提示符模拟已加载的主题；测试不读写开发机的 PowerShell 配置。
        args.insert(0, "-NoProfile".into());
        args.push(format!(
            "function global:prompt {{ 'VAST-PROMPT> ' }}\n{INSTALL_PROMPT}"
        ));
        let mut terminal =
            TerminalPane::start_shell(&ctx, root.path(), Some(system_powershell().unwrap()), args)
                .unwrap();
        wait_for(&ctx, &mut terminal, |term| {
            term.backend
                .last_content()
                .cells
                .iter()
                .map(|cell| cell.c)
                .collect::<String>()
                .contains("VAST-PROMPT>")
        });
        // 路径从文件系统返回，带引号和分号的真实目录不会进入命令字符串。
        for (command, expected) in [
            (
                "cd -LiteralPath (Get-ChildItem -Directory).FullName",
                child.as_path(),
            ),
            (
                "Push-Location -LiteralPath (Get-ChildItem -Directory).FullName",
                nested.as_path(),
            ),
            ("Pop-Location", child.as_path()),
            ("Set-Location -LiteralPath ..", root.path()),
        ] {
            terminal
                .backend
                .process_command(egui_term::BackendCommand::Write(
                    format!("{command}\r").into_bytes(),
                ));
            wait_for(&ctx, &mut terminal, |term| {
                same_file::is_same_file(term.directory(), expected).unwrap()
            });
        }
    }
}
