use super::*;
use crate::ui::terminal::TerminalPane;
use egui_term::{BackendCommand, PtyEvent};
use std::time::{Duration, Instant};

/// 用真正的 PTY 和解析器验证启动脚本、控制字符编码以及 Shell 命令重定向。
fn check_command(root: &Path, settings: BackendSettings, files: Option<TempDir>) {
    let mut terminal =
        TerminalPane::start_configured(&eframe::egui::Context::default(), root, settings, files)
            .unwrap();
    let deadline = Instant::now() + Duration::from_secs(6);
    let reader = "read response; echo \"$response\" > answer";
    terminal
        .backend
        .process_command(BackendCommand::Write(format!("{reader}\n").into_bytes()));
    // read 会阻塞；此时收到完整标题，说明事件在执行前发出。
    let event = terminal
        .events
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .unwrap();
    assert!(
        matches!(&event, PtyEvent::CommandExecuted(line) if line == reader),
        "{event:?}"
    );
    assert!(!root.join("answer").exists());
    terminal
        .backend
        .process_command(BackendCommand::Write("程序的回答\n".as_bytes().to_vec()));
    while !fs::read_to_string(root.join("answer")).is_ok_and(|s| s == "程序的回答\n") {
        assert!(Instant::now() < deadline, "Shell 没有收到程序的回答");
        std::thread::sleep(Duration::from_millis(5));
    }
    let line = "echo '中文 %3B %25 ;;;;;;;;;;;;;;;' > result";
    // Ctrl+U 清除已编辑的命令行，再提交空行和真正的下一条命令。
    terminal.backend.process_command(BackendCommand::Write(
        format!("echo cancelled\x15\n{line}\nexit\n").into_bytes(),
    ));
    let mut titles = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match terminal.events.recv_timeout(remaining).unwrap() {
            PtyEvent::CommandExecuted(line) => titles.push(line),
            PtyEvent::Exit => break,
            PtyEvent::ChildExit(code) => assert_eq!(code, 0),
            PtyEvent::Error(message) => panic!("{message}"),
            PtyEvent::WorkingDirectory(_) => {}
        }
    }
    assert_eq!(titles, [line, "exit"]);
    assert_eq!(
        fs::read_to_string(root.join("result")).unwrap(),
        "中文 %3B %25 ;;;;;;;;;;;;;;;\n"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn zsh_keeps_user_startup_order_and_reports_only_executed_commands() {
    let root = tempfile::tempdir().unwrap();
    let user_files = root.path().join("配置 '带空格'\n");
    let profiles = root.path().join("profiles");
    fs::create_dir(&user_files).unwrap();
    fs::create_dir(&profiles).unwrap();
    fs::write(
        user_files.join(".zshenv"),
        "print -r env >> startup\nexport ZDOTDIR=$HOME/profiles\n",
    )
    .unwrap();
    for (name, phase) in [
        (".zprofile", "profile"),
        (".zshrc", "rc"),
        (".zlogin", "login"),
    ] {
        fs::write(
            profiles.join(name),
            format!("print -r {phase} >> startup\n"),
        )
        .unwrap();
    }
    let mut settings = BackendSettings {
        shell: Some("/bin/zsh".into()),
        args: vec!["-il".into()],
        ..Default::default()
    };
    settings
        .env
        .insert("HOME".into(), unicode_path(root.path()).unwrap().into());
    let files = configure_zsh(&mut settings, Some(user_files.as_os_str())).unwrap();
    let temporary_path = files.path().to_owned();
    assert_eq!(
        files.path().metadata().unwrap().permissions().mode() & 0o777,
        0o700
    );
    check_command(root.path(), settings, Some(files));
    assert_eq!(
        fs::read_to_string(root.path().join("startup")).unwrap(),
        "env\nprofile\nrc\nlogin\n"
    );
    assert!(!temporary_path.exists());
}

#[test]
fn default_fish_preserves_search_order_and_restores_unset_or_custom_data_dirs() {
    for original in [None, Some(OsStr::new("/one path:/two"))] {
        let mut settings = BackendSettings::default();
        let files =
            configure_default_fish(&mut settings, Path::new("/opt/fish/bin/fish"), original)
                .unwrap();
        let mut dirs = env::split_paths(&settings.env["XDG_DATA_DIRS"]);
        assert_eq!(dirs.next().unwrap(), files.path());
        let script =
            fs::read_to_string(files.path().join("fish/vendor_conf.d/vast-command.fish")).unwrap();
        assert!(script.contains(FISH_PREEXEC));
        if let Some(original) = original {
            assert!(dirs.eq(env::split_paths(original)));
            assert_eq!(
                OsStr::new(&settings.env["VAST_FISH_XDG_DATA_DIRS"]),
                original
            );
        } else {
            assert!(dirs.any(|path| path == Path::new("/opt/fish/share")));
            assert!(script.contains("set -eg XDG_DATA_DIRS\n"));
        }
    }
}

#[test]
#[ignore = "需要 fish 可执行文件；可通过 VAST_TEST_FISH 指定路径"]
fn fish_reports_executed_commands_after_its_user_configuration() {
    let shell = env::var("VAST_TEST_FISH").unwrap_or_else(|_| "fish".into());
    for (login, custom_path) in [(false, false), (true, false), (true, true)] {
        let root = tempfile::tempdir().unwrap();
        let user_files = root.path().join("fish");
        fs::create_dir(&user_files).unwrap();
        let data_dirs = root.path().join("share with spaces");
        let profile_dirs = if custom_path {
            fs::create_dir(user_files.join("conf.d")).unwrap();
            fs::write(
                user_files.join("conf.d/custom.fish"),
                "set -gx XDG_DATA_DIRS \"$HOME/custom\"\n",
            )
            .unwrap();
            root.path().join("custom")
        } else {
            data_dirs.clone()
        };
        fs::write(
            user_files.join("config.fish"),
            "builtin printf '%s' \"$XDG_DATA_DIRS\" > profile\n",
        )
        .unwrap();
        let mut settings = BackendSettings {
            shell: Some(shell.clone()),
            args: vec!["-i".into()],
            ..Default::default()
        };
        for key in ["HOME", "XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_DATA_HOME"] {
            settings
                .env
                .insert(key.into(), unicode_path(root.path()).unwrap().into());
        }
        let files = if login {
            Some(
                configure_default_fish(
                    &mut settings,
                    Path::new(&shell),
                    Some(data_dirs.as_os_str()),
                )
                .unwrap(),
            )
        } else {
            settings.env.insert(
                "XDG_DATA_DIRS".into(),
                unicode_path(&data_dirs).unwrap().into(),
            );
            settings.args.extend(["-C".into(), FISH_PREEXEC.into()]);
            None
        };
        check_command(root.path(), settings, files);
        assert_eq!(
            fs::read_to_string(root.path().join("profile")).unwrap(),
            unicode_path(&profile_dirs).unwrap()
        );
    }
}
