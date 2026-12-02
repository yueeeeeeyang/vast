use super::*;
use egui::{Event, ImeEvent, Key, Modifiers, Pos2, Rect, Vec2};
use std::{
    fs, thread,
    time::{Duration, Instant},
};

fn draw(ctx: &egui::Context, terminal: &mut TerminalPane, size: Vec2, events: Vec<Event>) {
    let _ = ctx.run(
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
            events,
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| terminal.show(ui, true));
        },
    );
}

fn press(key: Key) -> Event {
    Event::Key {
        key,
        pressed: true,
        repeat: false,
        physical_key: Some(key),
        modifiers: Modifiers::NONE,
    }
}

/// 等待真实 Vim 写出标记，超时后带出最后一次终端状态。
fn wait(
    ctx: &egui::Context,
    terminal: &mut TerminalPane,
    size: Vec2,
    condition: impl Fn() -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while !condition() {
        draw(ctx, terminal, size, vec![]);
        assert!(
            Instant::now() < deadline,
            "Vim 未完成操作，{}",
            terminal.status().unwrap_or("运行中")
        );
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
#[ignore = "需要本机 /usr/bin/vim 和可用的伪终端"]
fn vim_receives_resize_and_writes_committed_chinese_input() {
    let directory = tempfile::tempdir().unwrap();
    let ctx = egui::Context::default();
    let args = [
        "-Nu",
        "NONE",
        "-U",
        "NONE",
        "-i",
        "NONE",
        "-n",
        "--noplugin",
        "--cmd",
        "set encoding=utf-8 fileencoding=utf-8",
        "-c",
        "autocmd VimResized * call writefile([string(&columns), string(&lines)], 'size')",
        "-c",
        "call writefile(['ok'], 'ready')",
        "文档.txt",
    ];
    let mut terminal = TerminalPane::start_shell(
        &ctx,
        directory.path(),
        Some("/usr/bin/vim".into()),
        args.map(String::from).to_vec(),
    )
    .unwrap();
    let large = egui::vec2(760.0, 480.0);
    let small = egui::vec2(340.0, 190.0);
    wait(&ctx, &mut terminal, large, || {
        directory.path().join("ready").exists()
    });
    let initial = directory.path().join("initial");
    draw(
        &ctx,
        &mut terminal,
        large,
        vec![
            Event::Text(":call writefile([string(&columns), string(&lines)], 'initial')".into()),
            press(Key::Enter),
        ],
    );
    let read_size = |path: &Path| -> Option<(u16, u16)> {
        let data = fs::read_to_string(path).ok()?;
        let mut lines = data.lines();
        Some((lines.next()?.parse().ok()?, lines.next()?.parse().ok()?))
    };
    wait(&ctx, &mut terminal, large, || read_size(&initial).is_some());
    let before = read_size(&initial).unwrap();
    wait(&ctx, &mut terminal, small, || {
        read_size(&directory.path().join("size"))
            .is_some_and(|(cols, rows)| cols < before.0 && rows < before.1)
    });
    draw(
        &ctx,
        &mut terminal,
        small,
        vec![
            Event::Text("i".into()),
            Event::Ime(ImeEvent::Enabled),
            Event::Ime(ImeEvent::Preedit("zhongwen".into())),
            Event::Ime(ImeEvent::Commit("中文".into())),
            Event::Ime(ImeEvent::Disabled),
            press(Key::Escape),
            Event::Text(":wq".into()),
            press(Key::Enter),
        ],
    );
    let saved = directory.path().join("文档.txt");
    wait(&ctx, &mut terminal, small, || {
        fs::read_to_string(&saved).is_ok_and(|text| text == "中文\n")
    });
}
