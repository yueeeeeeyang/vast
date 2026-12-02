//! 通过 PowerShell 的读行与提示符获取实际提交的命令和工作目录。

// 读行函数保留原有键位、补全和确认逻辑；缺少此函数时，从会话历史读取刚完成的命令。
// 控制字符可能来自多行粘贴，不能让它们结束标题或开启下一条终端序列。
const SHELL_INTEGRATION: &str = r#"
function global:__VastReportCommand([string]$line) {
    $title = ($line -replace '[\p{Cc}\u2028\u2029]+', ' ').Trim()
    if ($title.Length -gt 0) {
        $title = $title.Replace('%', '%25').Replace(';', '%3B')
        $Host.UI.Write(('{0}]2;vast-command:{1}{2}' -f [char]27, $title, [char]7))
    }
}
$global:__VastHasCommandReader = Microsoft.PowerShell.Management\Test-Path Function:\PSConsoleHostReadLine
if ($global:__VastHasCommandReader) {
    $global:__VastOriginalReadLine = $function:PSConsoleHostReadLine
    function global:PSConsoleHostReadLine {
        $line = & $global:__VastOriginalReadLine
        if ($line -is [string]) { __VastReportCommand $line }
        $line
    }
}
$global:__VastHistoryId = -1
$global:__VastOriginalPrompt = $function:prompt
function global:prompt {
    $promptText = & $global:__VastOriginalPrompt
    if (-not $global:__VastHasCommandReader) {
        $entry = Microsoft.PowerShell.Core\Get-History -Count 1
        $id = if ($entry) { $entry.Id } else { 0 }
        if ($id -and $global:__VastHistoryId -ge 0 -and $id -ne $global:__VastHistoryId) {
            __VastReportCommand $entry.CommandLine
        }
        $global:__VastHistoryId = $id
    }
    $directory = $ExecutionContext.SessionState.Path.CurrentFileSystemLocation.ProviderPath
    $Host.UI.Write(('{0}]9;9;{1}{2}{1}{3}' -f [char]27, [char]34, $directory, [char]7))
    $promptText
}
"#;

/// 以固定启动参数接入当前会话的读行与提示符，PowerShell 仍按默认顺序加载用户配置。
pub(super) fn interactive_args() -> Vec<String> {
    ["-NoExit", "-Command", SHELL_INTEGRATION]
        .map(str::to_owned)
        .into()
}

#[cfg(test)]
mod tests {
    use super::{
        super::{TerminalPane, system_powershell},
        SHELL_INTEGRATION, interactive_args,
    };
    use eframe::egui;
    use std::{
        fs,
        path::Path,
        thread,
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
                terminal.status().unwrap_or("运行中")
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

    /// 在真实 ConPTY 注入测试主题和读行配置，避免依赖当前用户的配置文件。
    fn start(ctx: &egui::Context, directory: &Path, setup: &str) -> TerminalPane {
        let mut args = interactive_args();
        assert_eq!(args.pop().as_deref(), Some(SHELL_INTEGRATION));
        args.insert(0, "-NoProfile".into());
        args.push(format!(
            "{setup}\nfunction global:prompt {{ 'VAST-PROMPT> ' }}\n{SHELL_INTEGRATION}"
        ));
        let mut terminal =
            TerminalPane::start_shell(ctx, directory, Some(system_powershell().unwrap()), args)
                .unwrap();
        wait_for(ctx, &mut terminal, |term| {
            term.backend
                .last_content()
                .cells
                .iter()
                .map(|cell| cell.c)
                .collect::<String>()
                .contains("VAST-PROMPT>")
        });
        terminal
    }

    fn write(terminal: &mut TerminalPane, line: &str) {
        terminal
            .backend
            .process_command(egui_term::BackendCommand::Write(
                format!("{line}\r").into_bytes(),
            ));
    }

    #[test]
    fn prompt_reports_completed_commands_and_location_changes_without_a_line_editor() {
        let root = tempfile::tempdir().unwrap();
        let child = root.path().join("目录 空格'$&;[#]%");
        let nested = child.join("子目录");
        fs::create_dir_all(&nested).unwrap();
        let ctx = egui::Context::default();
        let mut terminal = start(
            &ctx,
            root.path(),
            r"if (Test-Path Function:\PSConsoleHostReadLine) { Remove-Item Function:\PSConsoleHostReadLine }",
        );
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
            write(&mut terminal, command);
            wait_for(&ctx, &mut terminal, |term| {
                same_file::is_same_file(term.directory(), expected).unwrap()
                    && term.title() == command
            });
        }
    }

    #[test]
    fn accepted_line_sets_title_before_execution_and_ignores_a_programs_answer() {
        let root = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        // 用户的读行函数可以改写或取消输入。只有交还给宿主的文本会成为标题。
        let command = "Read-Host '继续 %3B ;;;;;;;;;;;;;;;;;' | Out-Null;\nSet-Content -LiteralPath done -Value 1";
        let title = command.replace('\n', " ");
        let setup = format!(
            r#"function global:PSConsoleHostReadLine {{
    $inputLine = $Host.UI.ReadLine()
    if ($inputLine -eq 'run') {{ return "{command}" }}
    if ($inputLine -eq 'cancel') {{ return '' }}
    $inputLine
}}"#
        );
        let mut terminal = start(&ctx, root.path(), &setup);
        assert_eq!(terminal.title(), "Terminal");
        write(&mut terminal, "cancel");
        wait_for(&ctx, &mut terminal, |term| {
            term.backend
                .last_content()
                .cells
                .iter()
                .map(|cell| cell.c)
                .collect::<String>()
                .matches("VAST-PROMPT>")
                .count()
                >= 2
        });
        assert_eq!(terminal.title(), "Terminal");
        write(&mut terminal, "run");
        wait_for(&ctx, &mut terminal, |term| term.title() == title);
        assert!(!root.path().join("done").exists());
        write(&mut terminal, "回答");
        wait_for(&ctx, &mut terminal, |_| root.path().join("done").is_file());
        assert_eq!(terminal.title(), title);
    }
}
