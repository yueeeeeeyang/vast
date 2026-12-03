use super::*;
use egui::{Event, ImeEvent, Key};
use std::{
    collections::BTreeMap,
    fs,
    path::Path,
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

fn wait_for(
    ctx: &egui::Context,
    terminal: &mut TerminalPane,
    directory: &Path,
    stage: &str,
    mut ready: impl FnMut(&egui::FullOutput) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let output = frame(ctx, terminal, vec![]);
        if ready(&output) {
            return;
        }
        if Instant::now() >= deadline {
            let mut screen = BTreeMap::<i32, String>::new();
            for shape in &output.shapes {
                if let egui::Shape::Text(text) = &shape.shape {
                    screen
                        .entry(text.pos.y.round() as i32)
                        .or_default()
                        .push_str(text.galley.text());
                }
            }
            panic!(
                "{stage}超时；终端状态 {:?}，locale {:?}，结果字节 {:?}，可见行 {:?}",
                terminal.status(),
                fs::read_to_string(directory.join(".locale")),
                fs::read(directory.join("result")),
                screen.values().collect::<Vec<_>>(),
            );
        }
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
    let cases: &[(&[(&str, &str)], &str)] = &[
        (&[], "|UTF-8||"),
        (
            &[("LANG", "zh_CN.UTF-8"), ("LC_ALL", "C")],
            "zh_CN.UTF-8|UTF-8||C",
        ),
        (&[("LANG", "en_US")], "en_US|||"),
        (
            &[("LANG", "zh_CN.UTF-8"), ("LC_CTYPE", "UTF-8")],
            "zh_CN.UTF-8|UTF-8||",
        ),
        (
            &[
                ("LANG", "missing_VAST.locale"),
                ("LC_ALL", "missing_VAST.locale"),
            ],
            "C|UTF-8||",
        ),
    ];
    #[cfg(target_os = "linux")]
    let cases: &[(&[(&str, &str)], &str)] = &[
        (&[], "|*|||*"),
        (&[("LANG", "C"), ("LC_ALL", "C")], "C|*|*|C|C"),
        (&[("LANG", "C"), ("LC_CTYPE", "POSIX")], "C|*|||*"),
        (
            &[
                ("LANG", "C"),
                ("LC_COLLATE", "C.utf8"),
                ("LC_TIME", "POSIX"),
            ],
            "C|*||POSIX|C.utf8",
        ),
        (
            &[("LANG", "C"), ("LC_ALL", ""), ("LC_TIME", "POSIX")],
            "C|*|*|POSIX|*",
        ),
        (
            &[
                ("LANG", "missing_VAST.locale"),
                ("LC_ALL", "missing_VAST.locale"),
                ("LC_COLLATE", "C.utf8"),
                ("LC_TIME", "POSIX"),
            ],
            "C|*|*|POSIX|C.utf8",
        ),
    ];

    // 在独立测试进程中模拟图形入口，避免修改并行测试共享的进程变量。
    for &(variables, expected) in cases {
        let profile = tempfile::tempdir().unwrap();
        #[cfg(target_os = "macos")]
        let snapshot = r#"printf '%s\n' "$LANG|$LC_CTYPE|$LC_ALL|$LC_TIME" > .locale"#;
        let ready = "stty -a > .tty\n: > .ready\n";
        #[cfg(target_os = "macos")]
        {
            // 系统登录配置可以继续补充 LANG；在该配置执行前记录 PTY 的初始环境。
            fs::write(profile.path().join(".zshenv"), snapshot).unwrap();
            fs::write(profile.path().join(".zshrc"), ready).unwrap();
        }
        #[cfg(target_os = "linux")]
        {
            let snapshot =
                r#"printf '%s\n' "$LANG|$LC_CTYPE|$LC_ALL|$LC_TIME|$LC_COLLATE" > .locale"#;
            fs::write(
                profile.path().join(".shrc"),
                format!("{snapshot}\nlocale charmap > .charmap\n{ready}"),
            )
            .unwrap();
        }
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
        run.envs(variables.iter().copied());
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
    wait_for(
        &ctx,
        &mut terminal,
        temp.path(),
        "等待 Shell 读取启动配置",
        |_| temp.path().join(".ready").exists(),
    );
    let observed = fs::read_to_string(temp.path().join(".locale")).unwrap();
    assert_eq!(
        observed.trim().split('|').count(),
        expected.split('|').count()
    );
    for (actual, required) in observed.trim().split('|').zip(expected.split('|')) {
        if required == "*" {
            assert!(!actual.is_empty());
        } else {
            assert_eq!(actual, required);
        }
    }
    let tty = fs::read_to_string(temp.path().join(".tty")).unwrap();
    #[cfg(target_os = "linux")]
    {
        let charmap = fs::read_to_string(temp.path().join(".charmap")).unwrap();
        assert_eq!(charmap.trim().replace('-', "").to_ascii_uppercase(), "UTF8");
    }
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
    wait_for(
        &ctx,
        &mut terminal,
        temp.path(),
        "等待绘制 ls 的中文文件名",
        |output| {
            assert!(
                ctx.fonts_mut(|fonts| fonts.has_glyphs(&egui::FontId::monospace(14.0), "中文"))
            );
            let mut rows = BTreeMap::<i32, String>::new();
            for shape in &output.shapes {
                if let egui::Shape::Text(text) = &shape.shape {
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
        },
    );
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
    wait_for(
        &ctx,
        &mut terminal,
        temp.path(),
        "等待输入、退格及输入法提交写入结果",
        |_| fs::read_to_string(temp.path().join("result")).is_ok_and(|text| text == "输入真"),
    );
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
fn invalid_global_locale_keeps_regional_posix_and_gnu_categories_effective() {
    let ctx = egui::Context::default();
    let locales = Command::new("locale")
        .arg("-a")
        .env("LC_ALL", "C")
        .output()
        .unwrap();
    assert!(locales.status.success());
    let locales = String::from_utf8(locales.stdout).unwrap();
    // 只有中性 locale 的 glibc 系统仍可解析带修饰符的类别名。
    let regional = locales
        .lines()
        .find(|name| name.contains('_') && name.to_ascii_lowercase().contains("utf"))
        .unwrap_or("C.UTF-8@regional");
    for (category, keyword) in [
        ("LANG", "d_fmt"),
        ("LC_CTYPE", "charmap"),
        ("LC_COLLATE", "collate-codeset"),
        ("LC_TIME", "d_fmt"),
        ("LC_MEASUREMENT", "measurement"),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let mut settings = BackendSettings {
            shell: Some("/bin/sh".into()),
            args: vec![
                "-c".into(),
                format!(
                    r#"printf '%s|%s\n' "$LC_ALL" "${category}" > .locale; locale -k "$1" >> .locale && : > .ready"#
                ),
                "shell".into(),
                keyword.into(),
            ],
            ..Default::default()
        };
        settings.env.insert("LANG".into(), "C".into());
        settings
            .env
            .insert("LC_ALL".into(), "missing_VAST.locale".into());
        settings.env.insert(category.into(), regional.into());
        let reference = Command::new("locale")
            .args(["-k", keyword])
            .envs(&settings.env)
            .env_remove("LC_ALL")
            .output()
            .unwrap();
        assert!(
            reference.status.success() && reference.stderr.is_empty(),
            "{reference:?}"
        );
        let mut terminal =
            TerminalPane::start_configured(&ctx, directory.path(), settings, None).unwrap();
        wait_for(
            &ctx,
            &mut terminal,
            directory.path(),
            "等待 Shell 记录地区类别",
            |_| directory.path().join(".ready").exists(),
        );
        assert_eq!(
            fs::read_to_string(directory.path().join(".locale")).unwrap(),
            format!(
                "|{regional}\n{}",
                String::from_utf8(reference.stdout).unwrap()
            )
        );
    }
}
