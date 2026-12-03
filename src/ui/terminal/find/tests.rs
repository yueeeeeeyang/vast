use super::*;
use crate::ui::{
    Workspace,
    split::{Direction, PaneId},
    workspace::Pane,
};
use egui::{Event, PointerButton, Pos2, Rect, Vec2};
use std::{fs, path::Path, thread, time::Instant};

fn frame(
    ctx: &egui::Context,
    workspace: &mut Workspace,
    events: Vec<Event>,
    modifiers: Modifiers,
) -> egui::FullOutput {
    ctx.run(
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(960.0, 380.0))),
            events,
            modifiers,
            ..Default::default()
        },
        |ctx| workspace.show(ctx),
    )
}

fn key(key: Key, modifiers: Modifiers) -> Event {
    Event::Key {
        key,
        physical_key: None,
        modifiers,
        pressed: true,
        repeat: false,
    }
}

fn pane(workspace: &Workspace, id: PaneId) -> &TerminalPane {
    let Pane::Terminal(terminal) = &workspace.panes[&id] else {
        panic!("应为终端")
    };
    terminal
}

fn terminal(ctx: &egui::Context, root: &Path) -> TerminalPane {
    let script = r#"stty raw -echo
printf '最早 A[1] a[1]\r\n'
i=0
while [ "$i" -lt 80 ]; do printf '补行\r\n'; i=$((i+1)); done
printf '最后 a[1]\r\n'
: > ready
dd bs=1 count=1 of=received 2>/dev/null"#;
    TerminalPane::start_shell(
        ctx,
        root,
        Some("/bin/sh".into()),
        vec!["-c".into(), script.into()],
    )
    .unwrap()
}

fn click(ctx: &egui::Context, workspace: &mut Workspace, pos: Pos2, button: PointerButton) {
    for pressed in [true, false] {
        frame(
            ctx,
            workspace,
            vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers: Modifiers::NONE,
                },
            ],
            Modifiers::NONE,
        );
    }
}

fn label(ctx: &egui::Context, workspace: &mut Workspace, label: &str) -> Pos2 {
    for _ in 0..4 {
        let output = frame(ctx, workspace, vec![], Modifiers::NONE);
        for shape in output.shapes {
            if let egui::Shape::Text(text) = shape.shape
                && text.galley.text() == label
            {
                let rect = text.visual_bounding_rect().intersect(shape.clip_rect);
                if rect.is_positive() {
                    return rect.center();
                }
            }
        }
    }
    panic!("没有找到 {label}");
}

#[test]
fn terminal_find_searches_scrollback_wraps_and_keeps_input_out_of_both_ptys() {
    let ctx = egui::Context::default();
    let root = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let mut workspace = Workspace::new(&ctx, None);
    let first = PaneId::ROOT;
    let second = workspace.layout.split(first, Direction::Right).unwrap();
    workspace
        .panes
        .insert(first, Pane::Terminal(Box::new(terminal(&ctx, root.path()))));
    workspace.panes.insert(
        second,
        Pane::Terminal(Box::new(terminal(&ctx, other.path()))),
    );
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        frame(&ctx, &mut workspace, vec![], Modifiers::NONE);
        if pane(&workspace, first).backend.scrollback().history_rows > 40
            && pane(&workspace, second).backend.scrollback().history_rows > 40
        {
            break;
        }
        assert!(Instant::now() < deadline, "测试终端没有写出历史");
        thread::sleep(Duration::from_millis(5));
    }
    // 菜单只能查本窗格。当前屏有一处，回绕后有两处，在同屏验证两种高亮。
    click(
        &ctx,
        &mut workspace,
        egui::pos2(130., 110.),
        PointerButton::Secondary,
    );
    let find = label(&ctx, &mut workspace, "Find…");
    click(&ctx, &mut workspace, find, PointerButton::Primary);
    frame(
        &ctx,
        &mut workspace,
        vec![Event::Text("a[1]".into())],
        Modifiers::NONE,
    );
    for _ in 0..32 {
        frame(&ctx, &mut workspace, vec![], Modifiers::NONE);
    }
    let found = pane(&workspace, first);
    assert_eq!(found.find.as_ref().unwrap().query, "a[1]");
    assert!(found.backend.has_search_match());
    assert_eq!(found.backend.scrollback().display_offset, 0);
    frame(
        &ctx,
        &mut workspace,
        vec![key(Key::Enter, Modifiers::NONE)],
        Modifiers::NONE,
    );
    assert!(pane(&workspace, first).backend.scrollback().display_offset > 40);
    let result = frame(&ctx, &mut workspace, vec![], Modifiers::NONE);
    let painted = |color| {
        result
            .shapes
            .iter()
            .any(|item| matches!(&item.shape, egui::Shape::Rect(rect) if rect.fill == color))
    };
    assert!(painted(egui::Color32::from_rgb(245, 192, 83)));
    assert!(painted(egui::Color32::from_rgb(110, 84, 40)));
    frame(
        &ctx,
        &mut workspace,
        vec![key(Key::Enter, Modifiers::SHIFT)],
        Modifiers::SHIFT,
    );
    assert!(pane(&workspace, first).backend.scrollback().display_offset < 10);
    assert_eq!(
        pane(&workspace, second).backend.scrollback().display_offset,
        0
    );
    click(
        &ctx,
        &mut workspace,
        egui::pos2(710., 180.),
        PointerButton::Primary,
    );
    assert!(pane(&workspace, first).find.is_none());
    assert!(!pane(&workspace, first).backend.has_search_match());
    let shortcut = if cfg!(target_os = "macos") {
        Modifiers::COMMAND
    } else {
        Modifiers::CTRL | Modifiers::SHIFT
    };
    frame(
        &ctx,
        &mut workspace,
        vec![key(Key::F, shortcut), Event::Text("没有此文字".into())],
        shortcut,
    );
    assert_eq!(
        pane(&workspace, second).find.as_ref().unwrap().query,
        "没有此文字"
    );
    for _ in 0..32 {
        frame(&ctx, &mut workspace, vec![], Modifiers::NONE);
    }
    label(&ctx, &mut workspace, "无匹配");
    // 模态禁用窗格时，即使搜索框上一帧持有焦点，也不能截获输入或 Esc。
    let Pane::Terminal(terminal) = workspace.panes.get_mut(&second).unwrap() else {
        unreachable!()
    };
    let narrow = Vec2::new(92.0, 120.0);
    let output = ctx.run(
        egui::RawInput {
            events: vec![
                Event::Text("弹框输入".into()),
                key(Key::Escape, Modifiers::NONE),
            ],
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, narrow)),
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                terminal.show(ui, false);
            });
        },
    );
    assert_eq!(terminal.find.as_ref().unwrap().query, "没有此文字");
    let field = output
        .shapes
        .iter()
        .find(|item| {
            matches!(
                &item.shape, egui::Shape::Text(text) if text.galley.text() == "没有此文字"
            )
        })
        .expect("极窄的禁用窗格仍应显示输入框");
    assert!(field.clip_rect.is_positive() && field.clip_rect.right() <= narrow.x);

    frame(
        &ctx,
        &mut workspace,
        vec![key(Key::Escape, Modifiers::NONE)],
        Modifiers::NONE,
    );
    assert!(pane(&workspace, second).find.is_none());
    frame(
        &ctx,
        &mut workspace,
        vec![key(Key::F, Modifiers::CTRL)],
        Modifiers::CTRL,
    );
    while fs::read(other.path().join("received"))
        .unwrap_or_default()
        .is_empty()
    {
        assert!(Instant::now() < deadline, "Ctrl+F 没有送到 Shell");
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(fs::read(other.path().join("received")).unwrap(), [0x06]);
    assert!(
        fs::read(root.path().join("received"))
            .unwrap_or_default()
            .is_empty(),
        "查找操作泄漏到了前一个 PTY"
    );
}

#[test]
fn waiting_find_matches_later_output_beyond_the_viewport_and_preserves_search_mode() {
    let ctx = egui::Context::default();
    let root = tempfile::tempdir().unwrap();
    let mut workspace = Workspace::new(&ctx, None);
    let script = r#"while [ ! -f release ]; do sleep 0.02; done
printf '历史中文32\n'
i=0
while [ "$i" -lt 340 ]; do printf '输出\n'; i=$((i+1)); done
: > finished
read -r reply"#;
    let terminal = TerminalPane::start_shell(
        &ctx,
        root.path(),
        Some("/bin/sh".into()),
        vec!["-c".into(), script.into()],
    )
    .unwrap();
    let id = workspace.active;
    workspace
        .panes
        .insert(id, Pane::Terminal(Box::new(terminal)));
    frame(&ctx, &mut workspace, vec![], Modifiers::NONE);
    let shortcut = if cfg!(target_os = "macos") {
        Modifiers::COMMAND
    } else {
        Modifiers::CTRL | Modifiers::SHIFT
    };
    frame(&ctx, &mut workspace, vec![key(Key::F, shortcut)], shortcut);
    let input = label(&ctx, &mut workspace, "Find");
    assert!(input.x > 500., "查找栏应在终端右上");
    let mode = label(&ctx, &mut workspace, ".*");
    click(&ctx, &mut workspace, mode, PointerButton::Primary);
    frame(
        &ctx,
        &mut workspace,
        vec![Event::Text("中文[0-9]+".into())],
        Modifiers::NONE,
    );
    for _ in 0..32 {
        frame(&ctx, &mut workspace, vec![], Modifiers::NONE);
    }
    label(&ctx, &mut workspace, "无匹配");
    fs::write(root.path().join("release"), []).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !root.path().join("finished").exists() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
    while !pane(&workspace, id).backend.has_search_match()
        || pane(&workspace, id).backend.scrollback().display_offset < 300
    {
        frame(&ctx, &mut workspace, vec![], Modifiers::NONE);
        assert!(Instant::now() < deadline, "搜索没有发现新写入历史的命中");
    }
    frame(
        &ctx,
        &mut workspace,
        vec![key(Key::A, Modifiers::COMMAND)],
        Modifiers::COMMAND,
    );
    frame(
        &ctx,
        &mut workspace,
        vec![Event::Text("[".into())],
        Modifiers::NONE,
    );
    for _ in 0..32 {
        frame(&ctx, &mut workspace, vec![], Modifiers::NONE);
    }
    let terminal = pane(&workspace, id);
    assert!(terminal.find.as_ref().unwrap().error.is_some());
    assert!(!terminal.backend.has_search_match());
}

/// 直接检查已提交到可见网格的字符，避免以 Shell 写完或历史行数代替 PTY 消费完成。
fn visible_grid_text(backend: &mut TerminalBackend) -> String {
    backend.sync().cells.iter().map(|cell| cell.c).collect()
}

#[test]
fn current_match_stays_highlighted_across_hundreds_of_soft_wrapped_rows() {
    let root = tempfile::tempdir().unwrap();
    let ctx = egui::Context::default();
    let mut workspace = Workspace::new(&ctx, None);
    let script = r#"while [ ! -f release ]; do sleep 0.02; done
printf 'BEGIN%024000d' 0
while [ ! -f finish ]; do sleep 0.02; done
printf 'END\n'
read -r line"#;
    let terminal = TerminalPane::start_shell(
        &ctx,
        root.path(),
        Some("/bin/sh".into()),
        vec!["-c".into(), script.into()],
    )
    .unwrap();
    let id = workspace.active;
    workspace
        .panes
        .insert(id, Pane::Terminal(Box::new(terminal)));
    frame(&ctx, &mut workspace, vec![], Modifiers::NONE);
    fs::write(root.path().join("release"), []).unwrap();
    let Pane::Terminal(terminal) = workspace.panes.get_mut(&id).unwrap() else {
        unreachable!()
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    while terminal.backend.scrollback().history_rows < 150 {
        assert!(Instant::now() < deadline, "终端未产生足够多的折行");
        thread::sleep(Duration::from_millis(5));
    }
    terminal.backend.scroll_to_offset(usize::MAX);
    assert!(visible_grid_text(&mut terminal.backend).contains("BEGIN0"));
    // 150 行历史只证明前缀已入网格。暂缓发送末尾，确定缺少 END 时不会误报完整命中。
    assert!(!terminal.backend.set_search("BEGIN0+END").unwrap());
    terminal.backend.clear_search();
    terminal.backend.scroll_to_offset(0);
    fs::write(root.path().join("finish"), []).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !visible_grid_text(&mut terminal.backend).contains("END") {
        assert!(Instant::now() < deadline, "PTY 输出的 END 未进入尾部网格");
        thread::sleep(Duration::from_millis(5));
    }
    assert!(terminal.backend.set_search("BEGIN0+END").unwrap());
    let output = frame(&ctx, &mut workspace, vec![], Modifiers::NONE);
    assert!(pane(&workspace, id).backend.has_search_match());
    assert!(output.shapes.iter().any(|item| matches!(&item.shape, egui::Shape::Rect(rect) if rect.fill == egui::Color32::from_rgb(245, 192, 83))));
}
