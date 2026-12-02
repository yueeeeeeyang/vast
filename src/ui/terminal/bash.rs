use std::{collections::HashMap, env};

// 参数展开在子进程中保存用户提示符执行前的内存历史。子进程沿用上条命令的退出码，
// 原提示符仍能取得原有的 $? 和 PIPESTATUS，也能分辨 history -n 稍后导入的其他会话记录。
const PROMPT_START: &str = r#"case "${__vast_prompt_entry:=$(__vast_status=$?; HISTTIMEFORMAT= builtin history 1; exit "$__vast_status")}" in *)"#;

/// 为交互式 Bash 加入命令通知，两次观察之间仍执行原有提示符逻辑。
pub(super) fn configure(environment: &mut HashMap<String, String>) {
    let hook = include_str!("hooks/bash_prompt");
    let original = match environment.remove("PROMPT_COMMAND") {
        Some(prompt) => prompt,
        None => match env::var("PROMPT_COMMAND") {
            Ok(prompt) => prompt,
            Err(env::VarError::NotPresent) => String::new(),
            Err(env::VarError::NotUnicode(_)) => {
                eprintln!("Bash 提示符配置无法表示为 UTF-8，将保留原提示符");
                return;
            }
        },
    };
    environment.insert("VAST_BASH_OWNER".into(), String::new());
    // 从已有 Vast 终端再启动应用时，继承的提示符可能已装过同一钩子。
    let prompt = if original.starts_with(PROMPT_START) {
        original
    } else {
        format!("{PROMPT_START}\n{original}\n{hook}\n;; esac")
    };
    environment.insert("PROMPT_COMMAND".into(), prompt);
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_term::{BackendCommand, BackendSettings, PtyEvent, TerminalBackend};
    use std::{
        fs,
        io::Write,
        path::Path,
        process::Command,
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };

    fn wait_for_prompt(path: &Path, count: usize) -> String {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(readiness) = fs::read_to_string(path.with_extension("ready"))
                && readiness.lines().count() >= count
                && let Ok(records) = fs::read_to_string(path)
                && records.lines().count() >= count
            {
                return records;
            }
            assert!(
                Instant::now() < deadline,
                "Bash 没有显示第 {count} 个提示符：{:?} / {:?}",
                fs::read_to_string(path),
                fs::read_to_string(path.with_extension("ready"))
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn bash_encodes_control_characters_from_a_real_history_entry_as_one_title() {
        let entry = ": 'safe\x1b]2;vast-command:second\x07end'";
        let shell = Command::new("bash")
            .args([
                "--noprofile",
                "--norc",
                "-c",
                r#"trap ':' DEBUG
source "$1"
builtin history -s "$2" || exit 1
HISTTIMEFORMAT= builtin history 1
__vast_report_command"#,
                "vast-test",
                concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/src/ui/terminal/hooks/bash_prompt"
                ),
                entry,
            ])
            .env_remove("BASH_ENV")
            .env_remove("__vast_installed")
            .env("VAST_BASH_OWNER", "")
            .env("HISTFILE", "/dev/null")
            .output()
            .unwrap();
        assert!(shell.status.success());
        assert!(shell.stdout.ends_with(format!("{entry}\n").as_bytes()));
        assert_eq!(
            shell.stderr,
            b"\x1b]2;vast-command:: 'safe ]2%3Bvast-command:second end'\x07"
        );
    }

    #[test]
    fn interactive_bash_reports_only_submitted_history_and_preserves_the_prompt_status() {
        check_interactive_bash(false);
        check_interactive_bash(true);
    }

    fn check_interactive_bash(user_debug_trap: bool) {
        let root = tempfile::tempdir().unwrap();
        let history = root.path().join("history");
        let prompts = root.path().join("prompts");
        let rc = root.path().join("bashrc");
        fs::write(&history, ": previous session\n").unwrap();
        let user_trap = if user_debug_trap {
            r#"trap 'if [[ $BASH_COMMAND == false ]]; then : > "$HOME/debug-seen"; fi' DEBUG"#
        } else {
            ""
        };
        fs::write(
            &rc,
            format!(
                r#"
PS1='$(printf "ready\n" >> "$HOME/prompts.ready")> '
bind '"@":"led"'
__test_vast_prompt=$PROMPT_COMMAND
PROMPT_COMMAND=$VAST_TEST_ORIGINAL
if (( BASH_VERSINFO[0] > 4 || BASH_VERSINFO[0] == 4 && BASH_VERSINFO[1] >= 4 )); then
    : > "$HOME/has-ps0"
    PS0='$(printf X >> "$HOME/ps0-seen")'
fi
{user_trap}
"#
            ),
        )
        .unwrap();
        let mut env: HashMap<String, String> = HashMap::from([
            ("HOME".into(), root.path().to_str().unwrap().into()),
            ("HISTFILE".into(), history.to_str().unwrap().into()),
            ("HISTCONTROL".into(), "ignoreboth".into()),
            ("HISTIGNORE".into(), "*skip-title*".into()),
            (
                "PROMPT_COMMAND".into(),
                r#"printf '%s:%s\n' "$?" "${PIPESTATUS[*]}" >> "$HOME/prompts"
if [[ -f "$HOME/import" ]]; then
    builtin history -n
    HISTTIMEFORMAT= builtin history 1 > "$HOME/imported"
    command rm "$HOME/import"
fi"#
                .into(),
            ),
            ("BASH_SILENCE_DEPRECATION_WARNING".into(), "1".into()),
        ]);
        env.insert("VAST_TEST_ORIGINAL".into(), env["PROMPT_COMMAND"].clone());
        configure(&mut env);
        configure(&mut env);
        let (sender, events) = mpsc::channel();
        let mut backend = TerminalBackend::new(
            eframe::egui::Context::default(),
            sender,
            BackendSettings {
                shell: Some("bash".into()),
                args: ["--noprofile", "--rcfile", rc.to_str().unwrap(), "-i"]
                    .map(str::to_owned)
                    .into(),
                working_directory: Some(root.path().into()),
                env,
            },
        )
        .unwrap();
        fn send(backend: &mut TerminalBackend, bytes: &[u8]) {
            backend.process_command(BackendCommand::Write(bytes.to_vec()));
        }
        wait_for_prompt(&prompts, 1);
        send(&mut backend, b"false | true\r");
        let reference = wait_for_prompt(&prompts, 2);
        let pipeline_status = reference.lines().last().unwrap();
        send(&mut backend, b"PROMPT_COMMAND=$__test_vast_prompt\r");
        wait_for_prompt(&prompts, 3);
        let accepted = "printf '%s;%3B&' 中文 >/dev/null";
        send(&mut backend, format!("{accepted}\r").as_bytes());
        wait_for_prompt(&prompts, 4);
        send(&mut backend, b" : private\r");
        wait_for_prompt(&prompts, 5);
        send(&mut backend, b": skip-title\r");
        wait_for_prompt(&prompts, 6);
        send(&mut backend, b"\r");
        wait_for_prompt(&prompts, 7);
        // 只有 Readline 真正开始读取后才会展开该绑定；单看 PS1 的文件标记会提前发出 Ctrl+C。
        send(&mut backend, b": cancel@");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let screen = backend.sync();
            let text: String = screen.cells.iter().map(|cell| cell.c).collect();
            if text.contains(": cancelled") {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "Readline 尚未接收草稿，网格 {:?}，屏幕 {}",
                screen.terminal_size,
                text.trim()
            );
            thread::sleep(Duration::from_millis(5));
        }
        send(&mut backend, &[3]);
        wait_for_prompt(&prompts, 8);
        send(&mut backend, b"false\r");
        let records = wait_for_prompt(&prompts, 9);
        assert_eq!(
            records.lines().last(),
            Some("1:1"),
            "用户提示符应看到 false 的退出码"
        );
        let check_status = r#"printf %s "$?" > exit-status"#;
        send(&mut backend, format!("{check_status}\r").as_bytes());
        wait_for_prompt(&prompts, 10);
        assert_eq!(
            fs::read_to_string(root.path().join("exit-status")).unwrap(),
            "1"
        );
        assert_eq!(root.path().join("debug-seen").exists(), user_debug_trap);

        let foreign_command = ": other session";
        let mut history_file = fs::OpenOptions::new().append(true).open(&history).unwrap();
        writeln!(history_file, "{foreign_command}").unwrap();
        fs::write(root.path().join("import"), "").unwrap();
        send(&mut backend, b"false | true\r");
        let records = wait_for_prompt(&prompts, 11);
        assert_eq!(
            records.lines().last(),
            Some(pipeline_status),
            "DEBUG={user_debug_trap}"
        );
        send(&mut backend, b" : private after import\r");
        wait_for_prompt(&prompts, 12);
        let imported = fs::read_to_string(root.path().join("imported")).unwrap();
        assert!(
            imported.trim_end().ends_with(foreign_command),
            "{imported:?}"
        );
        let blocked = r#"printf ready | cat > ready; read -r answer"#;
        send(&mut backend, format!("{blocked}\r").as_bytes());
        let deadline = Instant::now() + Duration::from_secs(5);
        while !root.path().join("ready").exists() {
            assert!(Instant::now() < deadline, "Bash 未开始执行读取命令");
            thread::sleep(Duration::from_millis(5));
        }
        let mut titles = Vec::new();
        let has_ps0 = root.path().join("has-ps0").exists();
        assert_eq!(root.path().join("ps0-seen").exists(), has_ps0);
        let reports_before_execution = has_ps0 || !user_debug_trap;
        if reports_before_execution {
            while titles.last().map(String::as_str) != Some(blocked) {
                match events
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .unwrap()
                {
                    PtyEvent::CommandExecuted(title) => titles.push(title),
                    event => panic!("执行前不应收到其他事件：{event:?}"),
                }
            }
        }
        if reports_before_execution {
            assert!(
                backend.has_foreground_job().unwrap(),
                "在 Shell 本进程中阻塞的 read 也须受保护"
            );
        }
        send(&mut backend, b"input for read\r");
        wait_for_prompt(&prompts, 13);
        send(&mut backend, b"exit 0\r");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match events
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap()
            {
                PtyEvent::CommandExecuted(title) => titles.push(title),
                PtyEvent::ChildExit(0) => {}
                PtyEvent::Exit => break,
                event => panic!("测试 Bash 提前退出：{event:?}"),
            }
        }
        let mut expected = vec![accepted, "false", check_status, "false | true", blocked];
        if reports_before_execution {
            expected.push("exit 0");
        }
        assert_eq!(titles, expected, "只有 Bash 接受的当前会话命令可以改变标题");
    }
}
