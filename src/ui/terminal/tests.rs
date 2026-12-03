use super::*;

mod progress;

#[cfg(target_os = "macos")]
#[path = "login_test.rs"]
mod login;

#[test]
fn status_bar_shows_only_the_directory_until_an_error_or_exit() {
    use crate::ui::{STATUS_BAR_HEIGHT, Workspace, workspace::Pane};

    let root = tempfile::tempdir().unwrap();
    let ctx = egui::Context::default();
    let mut workspace =
        Workspace::new_terminal_window(&ctx, root.path().into(), Default::default());
    let Pane::Terminal(terminal) = workspace.panes.get_mut(&workspace.active).unwrap() else {
        panic!("应创建终端窗格");
    };
    // 注入 PTY 通知，使运行、通信失败和退出三个状态均通过工作区的实际绘制入口。
    let (sender, events) = mpsc::channel();
    terminal.events = events;
    let size = egui::vec2(1400.0, 400.0);
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
    let bar = screen.with_min_y(screen.bottom() - STATUS_BAR_HEIGHT);
    let directory = root.path().to_str().unwrap();
    for (events, expected) in [
        (vec![], None),
        (
            vec![PtyEvent::Error("终端通信失败".into())],
            Some("终端通信失败"),
        ),
        (
            vec![PtyEvent::ChildExit(7), PtyEvent::Exit],
            Some("终端 · 已退出（退出码 7）"),
        ),
    ] {
        for event in events {
            sender.send(event).unwrap();
        }
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ctx| workspace.show(ctx),
        );
        let mut fields: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|item| {
                let egui::Shape::Text(text) = &item.shape else {
                    return None;
                };
                let at = text.visual_bounding_rect().center();
                (bar.contains(at) && item.clip_rect.contains(at))
                    .then(|| (at.x, text.galley.text()))
            })
            .collect();
        fields.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut expected_labels = vec![directory];
        expected_labels.extend(expected);
        assert_eq!(
            fields.iter().map(|(_, text)| *text).collect::<Vec<_>>(),
            expected_labels
        );
        assert!(fields[0].0 < bar.center().x);
        if expected.is_some() {
            assert!(fields[1].0 > bar.center().x);
        }
    }
}

#[test]
fn missing_directory_and_missing_shell_report_startup_failure() {
    let ctx = egui::Context::default();
    let temp = tempfile::tempdir().unwrap();
    let absent = temp.path().join("不存在");
    let error = TerminalPane::start(&ctx, &absent).err().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    let file = tempfile::NamedTempFile::new().unwrap();
    assert_eq!(
        TerminalPane::start(&ctx, file.path()).err().unwrap().kind(),
        io::ErrorKind::NotADirectory
    );
    assert!(
        TerminalPane::start_shell(
            &ctx,
            temp.path(),
            Some(absent.to_string_lossy().into_owned()),
            Vec::new()
        )
        .is_err()
    );
}

#[cfg(unix)]
mod unix {
    use super::*;
    use egui::{Event, ImeEvent, Pos2, Rect, Vec2};
    use std::{
        fs, thread,
        time::{Duration, Instant},
    };

    fn start(ctx: &egui::Context, directory: &Path, command: &str) -> TerminalPane {
        TerminalPane::start_shell(
            ctx,
            directory,
            Some("/bin/sh".into()),
            vec!["-c".into(), command.into()],
        )
        .unwrap()
    }

    fn frame(
        ctx: &egui::Context,
        terminal: &mut TerminalPane,
        size: Vec2,
        active: bool,
        events: Vec<Event>,
    ) -> egui::FullOutput {
        ctx.run(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| {
                        terminal.show(ui, active);
                    });
            },
        )
    }

    fn wait_for(mut condition: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(6);
        while !condition() {
            assert!(Instant::now() < deadline, "等待本机 PTY 响应超时");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn real_shell_receives_active_keyboard_ime_paste_and_window_size_in_its_directory() {
        let temp = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut terminal = start(
            &ctx,
            temp.path(),
            "stty -echo && : > ready && IFS= read -r line && printf '%s' \"$line\" > result && stty size > size && printf finished && exit 7",
        );
        let size = egui::vec2(480.0, 260.0);
        wait_for(|| temp.path().join("ready").exists());
        frame(
            &ctx,
            &mut terminal,
            size,
            false,
            vec![Event::Text("未激活".into())],
        );
        frame(
            &ctx,
            &mut terminal,
            size,
            true,
            vec![
                Event::PointerMoved(Pos2::new(750.0, 300.0)),
                Event::Paste(String::new()),
                Event::Text("A".into()),
            ],
        );
        let preedit = frame(
            &ctx,
            &mut terminal,
            size,
            true,
            vec![
                Event::Ime(ImeEvent::Enabled),
                Event::Ime(ImeEvent::Preedit("ni".into())),
            ],
        );
        assert!(preedit.platform_output.ime.is_some());
        assert!(
            preedit
                .shapes
                .iter()
                .any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == "ni"))
        );
        frame(
            &ctx,
            &mut terminal,
            size,
            true,
            vec![
                Event::Ime(ImeEvent::Commit("你".into())),
                Event::Ime(ImeEvent::Disabled),
                Event::Paste("好\n".into()),
            ],
        );
        wait_for(|| {
            frame(&ctx, &mut terminal, size, true, vec![]);
            terminal.status() == Some("终端 · 已退出（退出码 7）")
        });
        let screen: String = terminal
            .backend
            .last_content()
            .cells
            .iter()
            .map(|cell| cell.c)
            .collect();
        assert!(screen.contains("finished"), "{screen}");
        assert_eq!(
            fs::read_to_string(temp.path().join("result")).unwrap(),
            "A你好"
        );
        let dimensions = fs::read_to_string(temp.path().join("size")).unwrap();
        let actual: Vec<usize> = dimensions
            .split_whitespace()
            .map(|s| s.parse().unwrap())
            .collect();
        let cell = terminal.backend.last_content().terminal_size;
        assert_eq!(
            actual,
            [
                (size.y / cell.cell_height as f32) as usize,
                (size.x / cell.cell_width as f32) as usize
            ]
        );
    }

    #[test]
    fn tiny_terminal_accepts_wide_characters_and_multiline_selection_copies_original_text() {
        let temp = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut terminal = start(
            &ctx,
            temp.path(),
            r"stty -echo && read -r line && stty size > tiny && printf '界' && : > written && read -r again && printf '\033[2J\033[H界\n甲é乙' && read -r done",
        );
        frame(&ctx, &mut terminal, egui::vec2(1.0, 1.0), true, vec![]);
        terminal
            .backend
            .process_command(egui_term::BackendCommand::Write(b"\r".to_vec()));
        wait_for(|| temp.path().join("written").exists());
        assert_eq!(
            fs::read_to_string(temp.path().join("tiny")).unwrap().trim(),
            "1 2"
        );
        let size = egui::vec2(280.0, 160.0);
        frame(&ctx, &mut terminal, size, true, vec![]);
        // 重新定位光标后在同一终端绘制两行，选区不受先前窄窗口回卷影响。
        terminal
            .backend
            .process_command(egui_term::BackendCommand::Write(b"\r".to_vec()));
        wait_for(|| {
            frame(&ctx, &mut terminal, size, true, vec![]);
            terminal
                .backend
                .last_content()
                .cells
                .iter()
                .any(|cell| cell.c == '乙')
        });
        let cell = terminal.backend.last_content().terminal_size;
        let h = cell.cell_height as f32;
        let w = cell.cell_width as f32;
        let buttons = |pos, pressed| Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let from = egui::pos2(w * 0.1, h * 0.5);
        let to = egui::pos2(w * 5.1, h * 1.5);
        frame(
            &ctx,
            &mut terminal,
            size,
            true,
            vec![Event::PointerMoved(from), buttons(from, true)],
        );
        let copied = frame(
            &ctx,
            &mut terminal,
            size,
            true,
            vec![Event::PointerMoved(to), buttons(to, false), Event::Copy],
        );
        assert!(copied.platform_output.commands.iter().any(
            |command| matches!(command, egui::OutputCommand::CopyText(text) if text == "界\n甲é乙")
        ));
    }

    fn pid_exists(pid: i32) -> bool {
        let result = unsafe { libc::kill(pid, 0) };
        result == 0 || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    }

    #[test]
    fn dropping_terminal_reaps_shell_and_its_foreground_job() {
        let temp = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        // 前台作业使用独立进程组。Shell 收到挂断后写出足以填满 PTY 的尾部输出，
        // 即使读循环已经停止，窗格关闭仍须释放主端，让 Shell 能退出。
        let terminal = start(
            &ctx,
            temp.path(),
            r#"trap 'printf "%65536s" 完; exit 0' HUP; set -m; /bin/sh -c 'printf "%s" "$$" > child; exec sleep 30'; IFS= read -r pending"#,
        );
        let shell = i32::try_from(terminal.backend.pty_id()).unwrap();
        let mut child = String::new();
        wait_for(|| {
            child = fs::read_to_string(temp.path().join("child")).unwrap_or_default();
            !child.is_empty()
        });
        let child: i32 = child.parse().unwrap();
        assert!(pid_exists(shell) && pid_exists(child));
        drop(terminal);
        let deadline = Instant::now() + Duration::from_secs(6);
        while pid_exists(shell) || pid_exists(child) {
            assert!(
                Instant::now() < deadline,
                "Shell {shell} 存活 {}，前台作业 {child} 存活 {}",
                pid_exists(shell),
                pid_exists(child)
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn control_c_interrupts_the_running_program() {
        let temp = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut terminal = start(
            &ctx,
            temp.path(),
            r#"trap 'printf interrupted > result; exit 0' INT; : > ready; read -r ignored"#,
        );
        wait_for(|| temp.path().join("ready").exists());
        let ctrl = egui::Modifiers {
            ctrl: true,
            command: !cfg!(target_os = "macos"),
            ..Default::default()
        };
        let event = if cfg!(target_os = "macos") {
            Event::Key {
                key: egui::Key::C,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: ctrl,
            }
        } else {
            Event::Copy
        };
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(480.0, 260.0))),
                modifiers: ctrl,
                events: vec![event],
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    terminal.show(ui, true);
                });
            },
        );
        wait_for(|| {
            fs::read_to_string(temp.path().join("result")).is_ok_and(|s| s == "interrupted")
        });
    }
}

#[cfg(windows)]
#[test]
fn system_powershell_inherits_the_terminal_directory_and_reports_exit() {
    use std::time::{Duration, Instant};
    let temp = tempfile::Builder::new()
        .prefix("终端 测试")
        .tempdir()
        .unwrap();
    let ctx = egui::Context::default();
    let program = system_powershell().unwrap();
    assert!(Path::new(&program).is_absolute());

    let command = r#"Set-Content -LiteralPath 'result' -Value 'ready' -Encoding ASCII; exit 7"#;
    let mut terminal = TerminalPane::start_shell(
        &ctx,
        temp.path(),
        Some(program),
        ["-NoLogo", "-NoProfile", "-Command", command]
            .map(str::to_owned)
            .into(),
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while terminal.status() != Some("终端 · 已退出（退出码 7）") {
        assert!(
            Instant::now() < deadline,
            "等待系统 PowerShell 退出超时：{}",
            terminal.status().unwrap_or("运行中")
        );
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(380.0, 180.0),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    terminal.show(ui, true);
                });
            },
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        std::fs::read_to_string(temp.path().join("result"))
            .unwrap()
            .trim(),
        "ready"
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn real_shell_only_announces_directory_changes_and_keeps_its_initial_alias() {
    use std::{os::unix::fs::symlink, sync::mpsc::RecvTimeoutError, time::Duration};

    let root = tempfile::tempdir().unwrap();
    let initial = root.path().join("初始目录");
    let alias = root.path().join("目录链接");
    let target = root
        .path()
        .canonicalize()
        .unwrap()
        .join("新目录 '含空格'\n");
    std::fs::create_dir(&initial).unwrap();
    std::fs::create_dir(&target).unwrap();
    symlink(&initial, &alias).unwrap();
    let mut terminal = TerminalPane::start_shell(
        &egui::Context::default(),
        &alias,
        Some("/bin/sh".into()),
        vec![
            "-c".into(),
            r#"read -r start && cd "$1" && read -r back && cd "$2" && read -r finish"#.into(),
            "sh".into(),
            target.to_str().unwrap().into(),
            alias.to_str().unwrap().into(),
        ],
    )
    .unwrap();
    let quiet = Duration::from_millis(500);
    let deadline = Duration::from_secs(5);
    assert!(
        matches!(
            terminal.events.recv_timeout(quiet),
            Err(RecvTimeoutError::Timeout)
        ),
        "空闲 Shell 应沿用启动时的目录名，不发送刷新事件"
    );
    for (command, expected) in [
        (b"start\n".as_slice(), target),
        (b"back\n".as_slice(), alias),
    ] {
        terminal
            .backend
            .process_command(egui_term::BackendCommand::Write(command.into()));
        let event = terminal.events.recv_timeout(deadline).unwrap();
        assert!(
            matches!(&event, PtyEvent::WorkingDirectory(path) if path == &expected),
            "目录切换后应收到 {expected:?}，实际是 {event:?}"
        );
        assert!(
            matches!(
                terminal.events.recv_timeout(quiet),
                Err(RecvTimeoutError::Timeout)
            ),
            "目录未变时不应重复发送刷新事件"
        );
    }
    terminal
        .backend
        .process_command(egui_term::BackendCommand::Write(b"finish\n".to_vec()));
    let exited = terminal.events.recv_timeout(deadline).unwrap();
    assert!(matches!(exited, PtyEvent::ChildExit(0)), "{exited:?}");
    assert!(matches!(
        terminal.events.recv_timeout(deadline).unwrap(),
        PtyEvent::Exit
    ));
}
