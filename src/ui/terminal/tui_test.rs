use super::*;
use egui::{Event, ImeEvent, Key, Modifiers, MouseWheelUnit, PointerButton, Pos2, Rect};
use std::{
    fs, thread,
    time::{Duration, Instant},
};

fn frame(ctx: &egui::Context, pane: &mut TerminalPane, events: Vec<Event>) -> egui::FullOutput {
    let modifiers = events
        .iter()
        .find_map(|event| match event {
            Event::Key { modifiers, .. } => Some(*modifiers),
            _ => None,
        })
        .unwrap_or_default();
    ctx.run(
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(900., 540.))),
            events,
            modifiers,
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ctx, |ui| pane.show(ui, true));
        },
    )
}

fn key(key: Key, modifiers: Modifiers) -> Event {
    Event::Key {
        key,
        modifiers,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
    }
}

fn pointer(pos: Pos2, pressed: bool) -> Event {
    Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    }
}

fn cell_position(pane: &TerminalPane, col: usize, row: usize) -> Pos2 {
    let size = pane.backend.last_content().terminal_size;
    egui::pos2(
        (col as f32 + 0.5) * f32::from(size.cell_width),
        (row as f32 + 0.5) * f32::from(size.cell_height),
    )
}

fn rows(pane: &TerminalPane) -> Vec<String> {
    let mut lines = Vec::<String>::new();
    for cell in &pane.backend.last_content().cells {
        if cell.point.column.0 == 0 {
            lines.push(String::new());
        }
        lines.last_mut().unwrap().push(cell.c);
    }
    lines
}

fn wait(ctx: &egui::Context, pane: &mut TerminalPane, check: impl Fn(&TerminalPane) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        frame(ctx, pane, vec![]);
        if check(pane) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "终端界面等待超时，状态 {:?}，画面\n{}",
            pane.status(),
            rows(pane).join("\n")
        );
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
#[ignore = "需要 PATH 中可用的 pi、Node.js 与伪终端"]
fn pi_offline_fullscreen_accepts_mouse_word_motion_shift_enter_and_chinese() {
    let temp = tempfile::tempdir().unwrap();
    let ctx = egui::Context::default();
    // 清空继承环境并使用临时主目录，确保测试无法使用真实账号、扩展、工具或会话。
    let args = vec![
        "-i".into(),
        format!("PATH={}", std::env::var("PATH").unwrap()),
        format!("HOME={}", temp.path().display()),
        "TERM=xterm-256color".into(),
        "LANG=en_US.UTF-8".into(),
        "pi".into(),
        "--offline".into(),
        "--no-session".into(),
        "--no-tools".into(),
        "--no-extensions".into(),
        "--no-mcp".into(),
        "--no-context-files".into(),
        "--no-approve".into(),
        "--no-skills".into(),
        "--no-prompt-templates".into(),
        "--no-themes".into(),
    ];
    let mut pane =
        TerminalPane::start_shell(&ctx, temp.path(), Some("/usr/bin/env".into()), args).unwrap();
    wait(&ctx, &mut pane, |p| {
        p.backend
            .last_content()
            .terminal_mode
            .intersects(egui_term::TerminalMode::MOUSE_MODE)
    });
    // /hotkeys 是 pi 的本地命令，可离线生成超过一屏的真实输出。
    frame(&ctx, &mut pane, vec![Event::Text("/hotkeys".into())]);
    frame(&ctx, &mut pane, vec![key(Key::Enter, Modifiers::NONE)]);
    wait(&ctx, &mut pane, |p| {
        rows(p).iter().any(|row| row.contains("Slash commands"))
    });
    let output = cell_position(&pane, 12, 8);
    frame(
        &ctx,
        &mut pane,
        vec![
            Event::PointerMoved(output),
            Event::MouseWheel {
                unit: MouseWheelUnit::Line,
                delta: egui::vec2(0., 20.),
                modifiers: Modifiers::NONE,
            },
        ],
    );
    wait(&ctx, &mut pane, |p| {
        let screen = rows(p);
        screen.iter().any(|row| row.contains("Jump to latest"))
            && screen.iter().all(|row| !row.contains("Slash commands"))
    });
    frame(&ctx, &mut pane, vec![Event::Text("alpha beta".into())]);
    wait(&ctx, &mut pane, |p| {
        rows(p).iter().any(|s| s.contains("alpha beta"))
    });
    frame(
        &ctx,
        &mut pane,
        vec![key(Key::B, Modifiers::ALT), Event::Text("b".into())],
    );
    frame(&ctx, &mut pane, vec![Event::Text("Z".into())]);
    wait(&ctx, &mut pane, |p| {
        rows(p).iter().any(|s| s.contains("alpha Zbeta"))
    });
    let (row, col) = rows(&pane)
        .into_iter()
        .enumerate()
        .find_map(|(r, s)| {
            s.find("alpha Zbeta")
                .map(|pos| (r, s[..pos].chars().count()))
        })
        .unwrap();
    let pos = cell_position(&pane, col + 2, row);
    frame(
        &ctx,
        &mut pane,
        vec![
            Event::PointerMoved(pos),
            pointer(pos, true),
            pointer(pos, false),
        ],
    );
    frame(&ctx, &mut pane, vec![Event::Text("X".into())]);
    wait(&ctx, &mut pane, |p| {
        rows(p).iter().any(|s| s.contains("alXpha Zbeta"))
    });
    frame(&ctx, &mut pane, vec![key(Key::Enter, Modifiers::SHIFT)]);
    frame(
        &ctx,
        &mut pane,
        vec![
            Event::Ime(ImeEvent::Enabled),
            Event::Ime(ImeEvent::Preedit("zhong".into())),
            Event::Ime(ImeEvent::Commit("中".into())),
            Event::Ime(ImeEvent::Disabled),
        ],
    );
    wait(&ctx, &mut pane, |p| {
        rows(p)
            .windows(2)
            .any(|w| w[0].contains("alX") && w[1].contains('中') && w[1].contains("pha Zbeta"))
    });
}

#[test]
#[ignore = "需要本机 Vim 和伪终端"]
fn vim_receives_drag_wheel_and_modified_arrow_in_screen_coordinates() {
    let temp = tempfile::tempdir().unwrap();
    let ctx = egui::Context::default();
    let script = temp.path().join("test.vim");
    fs::write(
        &script,
        r#"set mouse=a ttymouse=sgr
call setline(1, map(range(1, 80), 'string(v:val)'))
nnoremap <LeftMouse> <Cmd>call writefile([string(getmousepos().screenrow)], 'click')<CR>
nnoremap <LeftDrag> <Cmd>call writefile([string(getmousepos().screenrow)], 'drag')<CR>
nnoremap <ScrollWheelDown> <Cmd>call writefile([string(getmousepos().screenrow)], 'wheel')<CR>
nnoremap <C-Left> <Cmd>call writefile(['ok'], 'ctrl-left')<CR>
"#,
    )
    .unwrap();
    let mut pane = TerminalPane::start_shell(
        &ctx,
        temp.path(),
        Some("vim".into()),
        [
            "-Nu",
            "NONE",
            "-U",
            "NONE",
            "-i",
            "NONE",
            "-n",
            "--noplugin",
            "-S",
            script.to_str().unwrap(),
        ]
        .map(String::from)
        .to_vec(),
    )
    .unwrap();
    wait(&ctx, &mut pane, |p| {
        p.backend
            .last_content()
            .terminal_mode
            .intersects(egui_term::TerminalMode::MOUSE_DRAG)
    });
    let start = cell_position(&pane, 3, 2);
    let end = cell_position(&pane, 7, 5);
    frame(
        &ctx,
        &mut pane,
        vec![Event::PointerMoved(start), pointer(start, true)],
    );
    frame(
        &ctx,
        &mut pane,
        vec![Event::PointerMoved(end), pointer(end, false)],
    );
    frame(
        &ctx,
        &mut pane,
        vec![Event::MouseWheel {
            unit: MouseWheelUnit::Line,
            delta: egui::vec2(0., -1.),
            modifiers: Modifiers::NONE,
        }],
    );
    frame(&ctx, &mut pane, vec![key(Key::ArrowLeft, Modifiers::CTRL)]);
    wait(&ctx, &mut pane, |_| {
        ["click", "drag", "wheel", "ctrl-left"].iter().all(|file| {
            fs::read(temp.path().join(file)).is_ok_and(|contents| contents.ends_with(b"\n"))
        })
    });
    for (file, expected) in [
        ("click", "3"),
        ("drag", "6"),
        ("wheel", "6"),
        ("ctrl-left", "ok"),
    ] {
        assert_eq!(
            fs::read_to_string(temp.path().join(file)).unwrap().trim(),
            expected
        );
    }
    frame(
        &ctx,
        &mut pane,
        vec![
            Event::Text(":enew!".into()),
            key(Key::Enter, Modifiers::NONE),
            Event::Text("ileft".into()),
            key(Key::Enter, Modifiers::SHIFT),
            Event::Text("right".into()),
            key(Key::Escape, Modifiers::NONE),
            Event::Text(":w! insert-lines".into()),
            key(Key::Enter, Modifiers::NONE),
        ],
    );
    let saved = temp.path().join("insert-lines");
    wait(&ctx, &mut pane, |_| {
        fs::read(&saved).is_ok_and(|contents| contents.ends_with(b"right\n"))
    });
    assert_eq!(fs::read_to_string(saved).unwrap(), "left\nright\n");
}

#[test]
fn terminal_paints_sgr_text_attributes_without_exposing_hidden_glyphs() {
    let temp = tempfile::tempdir().unwrap();
    let ctx = egui::Context::default();
    let mut pane = TerminalPane::start_shell(
        &ctx,
        temp.path(),
        Some("/bin/sh".into()),
        vec![
            "-c".into(),
            r"printf 'N\033[1mB\033[0;3mI\033[0;4mU\033[0;9mS\033[0;8mH\033[0mE'".into(),
        ],
    )
    .unwrap();
    wait(&ctx, &mut pane, |p| {
        rows(p).iter().any(|line| line.contains("NBIUSHE"))
    });
    let output = frame(&ctx, &mut pane, vec![]);
    let text = |letter| {
        output
            .shapes
            .iter()
            .filter_map(move |shape| match &shape.shape {
                egui::Shape::Text(shape) if shape.galley.text() == letter => Some(shape),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let normal = text("N");
    let bold = text("B");
    assert_eq!(normal.len(), 1);
    assert_eq!(bold.len(), 2);
    assert_ne!(bold[0].pos.x, bold[1].pos.x);
    assert_eq!(
        bold[0].galley.job.sections[0].format.color,
        normal[0].galley.job.sections[0].format.color
    );
    assert!(text("I")[0].galley.job.sections[0].format.italics);
    assert!(text("H").is_empty());
    let size = pane.backend.last_content().terminal_size;
    for (col, y) in [
        (3, f32::from(size.cell_height) - 1.),
        (4, f32::from(size.cell_height) * 0.5),
    ] {
        let x = f32::from(size.cell_width) * col as f32;
        assert!(output.shapes.iter().any(|s|matches!(&s.shape, egui::Shape::LineSegment{points:[start,end],..} if *start == egui::pos2(x,y) && *end==egui::pos2(x+f32::from(size.cell_width),y))));
    }
}

#[test]
fn alternate_screen_only_encodes_modified_return_when_the_program_requests_it() {
    let temp = tempfile::tempdir().unwrap();
    let ctx = egui::Context::default();
    let script = r"stty raw -echo || exit 1
printf '\033[?1049hplain'
dd bs=1 count=1 of=plain 2>/dev/null || exit 2
printf '\033[>4;2menabled'
dd bs=1 count=10 of=enabled 2>/dev/null || exit 3
printf '\033[>4;0mreset'
dd bs=1 count=1 of=reset 2>/dev/null || exit 4
printf 'finished'";
    let mut pane = TerminalPane::start_shell(
        &ctx,
        temp.path(),
        Some("/bin/sh".into()),
        vec!["-c".into(), script.into()],
    )
    .unwrap();
    for label in ["plain", "enabled", "reset"] {
        wait(&ctx, &mut pane, |p| {
            rows(p).iter().any(|row| row.contains(label))
        });
        frame(&ctx, &mut pane, vec![key(Key::Enter, Modifiers::SHIFT)]);
    }
    wait(&ctx, &mut pane, |p| {
        rows(p).iter().any(|row| row.contains("finished"))
    });
    assert_eq!(fs::read(temp.path().join("plain")).unwrap(), b"\r");
    assert_eq!(
        fs::read(temp.path().join("enabled")).unwrap(),
        b"\x1b[27;2;13~"
    );
    assert_eq!(fs::read(temp.path().join("reset")).unwrap(), b"\r");
}
