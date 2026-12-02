use super::*;
use std::{
    fs,
    process::Command,
    sync::mpsc::RecvTimeoutError,
    thread,
    time::{Duration, Instant},
};

const LOGIN_ROOT: &str = "VAST_TEST_LOGIN_ROOT";

/// 子进程独占测试环境，避免修改并行 Rust 测试的 SHELL 或加载用户的终端配置。
#[test]
#[ignore = "需要 macOS 允许 /usr/bin/login 创建真实登录会话"]
fn login_without_shell_env_tracks_cd_and_ignores_foreground_program_directory() {
    let Some(directory) = std::env::var_os(LOGIN_ROOT) else {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join(".hushlogin"), []).unwrap();
        // 记录账户实际选择的 zsh/fish，使同一测试也能在使用其他 Shell 的机器上运行。
        fs::write(root.path().join(".zshrc"), ": > preexec-enabled").unwrap();
        fs::create_dir(root.path().join("fish")).unwrap();
        fs::write(
            root.path().join("fish/config.fish"),
            "true > preexec-enabled",
        )
        .unwrap();
        let mut test = Command::new(std::env::current_exe().unwrap());
        test.args([
            "login_without_shell_env_tracks_cd_and_ignores_foreground_program_directory",
            "--ignored",
        ])
        .env_remove("SHELL")
        .env(LOGIN_ROOT, root.path())
        .env("HOME", root.path())
        .env("ZDOTDIR", root.path())
        .env("XDG_CONFIG_HOME", root.path());
        run_isolated(&mut test);
        return;
    };

    assert!(std::env::var_os("SHELL").is_none());
    let root = PathBuf::from(directory).canonicalize().unwrap();
    let target = root.join("changed");
    let nested = target.join("nested");
    std::fs::create_dir_all(&nested).unwrap();
    let mut terminal = TerminalPane::start(&egui::Context::default(), &root).unwrap();
    let send = |backend: &mut TerminalBackend, command: &[u8]| {
        backend.process_command(egui_term::BackendCommand::Write(command.to_vec()));
    };
    // 命令标题和目录独立发布；只跳过标题，整个等待仍共用同一期限。
    let saw_cd_title = std::cell::Cell::new(false);
    let next_session_event = |timeout| {
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .ok_or(RecvTimeoutError::Timeout)?;
            match terminal.events.recv_timeout(remaining)? {
                PtyEvent::CommandExecuted(line) => {
                    if line == "cd changed" {
                        saw_cd_title.set(true);
                    }
                }
                event => return Ok(event),
            }
        }
    };
    send(&mut terminal.backend, b"cd changed\n");
    let timeout = Duration::from_secs(5);
    let event = next_session_event(timeout).unwrap();
    assert!(
        matches!(&event, PtyEvent::WorkingDirectory(path) if path == &target),
        "{event:?}"
    );

    let deadline = Instant::now() + timeout;
    while terminal.backend.has_foreground_job().unwrap() {
        assert!(
            Instant::now() < deadline,
            "login 与空闲账户 Shell 不应触发关闭确认"
        );
        thread::sleep(Duration::from_millis(5));
    }
    send(
        &mut terminal.backend,
        b"/bin/sh -c 'cd nested && : > started && read -r finish'\n",
    );
    let deadline = Instant::now() + timeout;
    while !nested.join("started").exists() {
        assert!(Instant::now() < deadline, "前台程序未进入自己的目录");
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        terminal.backend.has_foreground_job().unwrap(),
        "login 下的前台作业必须受到保护"
    );
    assert!(
        matches!(
            next_session_event(Duration::from_millis(500)),
            Err(RecvTimeoutError::Timeout)
        ),
        "前台程序的目录不应覆盖 Shell 目录"
    );
    send(&mut terminal.backend, b"finish\nexit\n");
    let event = next_session_event(timeout).unwrap();
    assert!(matches!(event, PtyEvent::ChildExit(0)), "{event:?}");
    assert!(matches!(
        next_session_event(timeout).unwrap(),
        PtyEvent::Exit
    ));
    if root.join("preexec-enabled").exists() {
        assert!(saw_cd_title.get(), "系统登录 Shell 应报告实际执行的 cd");
    }
}

/// 等待隔离进程，真实终端未在期限内退出时回收进程并报告失败。
fn run_isolated(command: &mut Command) {
    let mut test = command.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = test.try_wait().unwrap() {
            assert!(status.success(), "隔离的登录 Shell 测试失败：{status}");
            return;
        }
        if Instant::now() >= deadline {
            test.kill().unwrap();
            test.wait().unwrap();
            panic!("隔离的登录 Shell 未按时结束");
        }
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn configured_login_shell_finds_a_script_interpreter_on_the_profile_path() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    const ROOT: &str = "VAST_TEST_LOGIN_PROFILE_ROOT";
    const SHELL_NAME: &str = "test shell; literal";
    let Some(root) = std::env::var_os(ROOT).map(PathBuf::from) else {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        symlink("/bin/zsh", root.join(SHELL_NAME)).unwrap();
        fs::create_dir(root.join("bin")).unwrap();
        fs::create_dir(root.join("work")).unwrap();
        fs::write(
            root.join(".zprofile"),
            r#"export PATH="$ZDOTDIR/bin:$PATH""#,
        )
        .unwrap();
        fs::write(
            root.join(".zshrc"),
            "[[ -o login && -o interactive ]] && : > ready",
        )
        .unwrap();
        fs::write(root.join("client"), "#!/usr/bin/env node\n").unwrap();
        fs::write(
            root.join("bin/node"),
            r#"#!/bin/sh
printf '%s' "$1" > interpreted
"#,
        )
        .unwrap();
        for program in ["client", "bin/node"] {
            fs::set_permissions(root.join(program), fs::Permissions::from_mode(0o755)).unwrap();
        }
        let thread = thread::current();
        for shell in [SHELL_NAME, "missing shell"] {
            let mut test = Command::new(std::env::current_exe().unwrap());
            test.args(["--exact", thread.name().unwrap()])
                .env(ROOT, root)
                .env("HOME", root)
                .env("ZDOTDIR", root)
                .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
                .env("SHELL", root.join(shell));
            run_isolated(&mut test);
        }
        return;
    };

    let work = root.join("work");
    let result = TerminalPane::start(&egui::Context::default(), &work);
    if std::env::var_os("SHELL") == Some(root.join("missing shell").into_os_string()) {
        assert_eq!(result.err().unwrap().kind(), io::ErrorKind::NotFound);
        return;
    }
    let mut terminal = result.unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !work.join("ready").exists() {
        assert!(Instant::now() < deadline, "登录或交互配置未在指定目录加载");
        thread::sleep(Duration::from_millis(5));
    }
    terminal
        .backend
        .process_command(egui_term::BackendCommand::Write(
        b"if [[ \"$(command -v node)\" == \"$ZDOTDIR/bin/node\" ]]; then \"$ZDOTDIR/client\"; fi\n"
            .to_vec(),
    ));
    let client = root.join("client");
    while !fs::read_to_string(work.join("interpreted")).is_ok_and(|path| Path::new(&path) == client)
    {
        assert!(
            Instant::now() < deadline,
            "/usr/bin/env 无法从登录 PATH 启动测试解释器"
        );
        thread::sleep(Duration::from_millis(5));
    }
}
