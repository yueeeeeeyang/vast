use super::*;
use egui::{Event, ImeEvent, Key};
use std::{
    collections::BTreeMap,
    fs,
    process::Command,
    thread,
    time::{Duration, Instant},
};

const SCENARIO: &str = "VAST_TEST_TERMINAL_LOCALE";

fn frame(ctx: &egui::Context, terminal: &mut TerminalPane, events: Vec<Event>) -> egui::FullOutput {
    ctx.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(680.0, 320.0),
            )),
            events,
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| terminal.show(ui, true));
        },
    )
}

fn press(key: Key) -> Event {
    Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }
}

fn wait_for(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready() {
        assert!(Instant::now() < deadline, "等待交互式终端的中文输出超时");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn interactive_shell_displays_and_edits_chinese_in_gui_locales() {
    if let Ok(expected) = std::env::var(SCENARIO) {
        check_live_shell(&expected);
        return;
    }

    #[cfg(target_os = "macos")]
    let cases = [
        (None, None, None, "|UTF-8||"),
        (Some("zh_CN.UTF-8"), Some("C"), None, "zh_CN.UTF-8|UTF-8||C"),
        (Some("en_US"), None, None, "en_US|||"),
        (
            Some("zh_CN.UTF-8"),
            None,
            Some("UTF-8"),
            "zh_CN.UTF-8|UTF-8||",
        ),
        (
            Some("missing_VAST.locale"),
            Some("missing_VAST.locale"),
            None,
            "C|UTF-8||",
        ),
    ];
    #[cfg(target_os = "linux")]
    let cases = [
        (None, None, None, "|*||"),
        (Some("C"), Some("C"), None, "C|*||C"),
        (Some("C"), None, Some("POSIX"), "C|*||"),
    ];

    // 在独立测试进程中模拟图形入口，避免修改并行测试共享的进程变量。
    for (lang, all, ctype, expected) in cases {
        let profile = tempfile::tempdir().unwrap();
        let snapshot = r#"printf '%s\n' "$LANG|$LC_CTYPE|$LC_ALL|$LC_TIME" > .locale"#;
        let ready = "stty -a > .tty\n: > .ready\n";
        #[cfg(target_os = "macos")]
        {
            // 系统登录配置可以继续补充 LANG；在该配置执行前记录 PTY 的初始环境。
            fs::write(profile.path().join(".zshenv"), snapshot).unwrap();
            fs::write(profile.path().join(".zshrc"), ready).unwrap();
        }
        #[cfg(target_os = "linux")]
        fs::write(profile.path().join(".shrc"), format!("{snapshot}\n{ready}")).unwrap();
        let thread = thread::current();
        let mut run = Command::new(std::env::current_exe().unwrap());
        run.args(["--exact", thread.name().unwrap(), "--nocapture"])
            .env(SCENARIO, expected)
            .env_remove("VAST_CJK_FONT");
        #[cfg(target_os = "macos")]
        run.env("SHELL", "/bin/zsh").env("ZDOTDIR", profile.path());
        #[cfg(target_os = "linux")]
        run.env("SHELL", "/bin/sh")
            .env("ENV", profile.path().join(".shrc"));
        for (name, _) in std::env::vars_os() {
            if name == "LANG" || name.to_string_lossy().starts_with("LC_") {
                run.env_remove(name);
            }
        }
        for (name, value) in [("LANG", lang), ("LC_ALL", all), ("LC_CTYPE", ctype)] {
            if let Some(value) = value {
                run.env(name, value);
            }
        }
        let output = run.output().unwrap();
        assert!(
            output.status.success(),
            "环境 {expected}：{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

fn check_live_shell(expected: &str) {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("中文.txt"), "").unwrap();
    let ctx = egui::Context::default();
    crate::ui::fonts::install_fonts(&ctx).unwrap();
    let mut terminal = TerminalPane::start(&ctx, temp.path()).unwrap();
    wait_for(|| temp.path().join(".ready").exists());
    let observed = fs::read_to_string(temp.path().join(".locale")).unwrap();
    assert_eq!(observed.trim().split('|').count(), 4);
    for (actual, required) in observed.trim().split('|').zip(expected.split('|')) {
        if required == "*" {
            assert!(!actual.is_empty());
        } else {
            assert_eq!(actual, required);
        }
    }
    let tty = fs::read_to_string(temp.path().join(".tty")).unwrap();
    assert!(
        tty.split_whitespace()
            .any(|flag| flag.trim_end_matches(';') == "iutf8"),
        "{tty}"
    );
    frame(
        &ctx,
        &mut terminal,
        vec![Event::Text("/bin/ls -1".into()), press(Key::Enter)],
    );
    wait_for(|| {
        let output = frame(&ctx, &mut terminal, vec![]);
        assert!(ctx.fonts_mut(|fonts| fonts.has_glyphs(&egui::FontId::monospace(14.0), "中文")));
        let mut rows = BTreeMap::<i32, String>::new();
        for shape in output.shapes {
            if let egui::Shape::Text(text) = shape.shape {
                let value = text.galley.text();
                if value == "中" || value == "文" {
                    assert!(!text.galley.rows[0].glyphs[0].uv_rect.is_nothing());
                }
                rows.entry(text.pos.y.round() as i32)
                    .or_default()
                    .push_str(value);
            }
        }
        rows.values().any(|row| row == "中文.txt")
    });
    frame(
        &ctx,
        &mut terminal,
        vec![
            Event::Text("printf '%s' ".into()),
            Event::Ime(ImeEvent::Commit("输入误".into())),
            press(Key::Backspace),
            Event::Ime(ImeEvent::Commit("真".into())),
            Event::Text(" > result".into()),
            press(Key::Enter),
        ],
    );
    wait_for(|| fs::read_to_string(temp.path().join("result")).is_ok_and(|text| text == "输入真"));
}
