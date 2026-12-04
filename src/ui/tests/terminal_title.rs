use super::editing::{expect_title, title_command};
use super::*;
use egui::Event;
use split::{Direction, PaneId};
use terminal::TerminalPane;
use workspace::Pane;

#[test]
fn native_title_follows_the_active_pane_and_ignores_program_titles() {
    let ctx = egui::Context::default();
    let directory = tempfile::tempdir().unwrap();
    let document = directory.path().join("文档.txt");
    std::fs::write(&document, "正文").unwrap();
    let mut workspace = Workspace::new(&ctx, Some(document));
    ready(&ctx, &mut workspace);
    let add_terminal = |workspace: &mut Workspace, target, script: &str| {
        let id = workspace.layout.split(target, Direction::Right).unwrap();
        let pane = TerminalPane::start_shell(
            &ctx,
            directory.path(),
            Some("/bin/sh".into()),
            vec!["-c".into(), script.into()],
        )
        .unwrap();
        workspace.panes.insert(id, Pane::Terminal(Box::new(pane)));
        id
    };
    // 输出通过真实 PTY 到达；第一个终端在切走之后才产生第二条命令通知。
    let first = add_terminal(
        &mut workspace,
        PaneId::ROOT,
        r"
        read -r next
        printf '\033]2;vast-command:echo 中文%%3B echo %%253B\007'
        printf '\033]2;程序标题\007\033]2;vast-command:   \007'
        while [ ! -f release ]; do sleep 0.02; done
        printf '\033]2;vast-command:pwd\007'
        read -r next
    ",
    );
    let second = add_terminal(
        &mut workspace,
        first,
        r"
        printf '\033]2;vast-command:cd Documents\007'
        while [ ! -f folder-open ]; do sleep 0.02; done
        printf '\033]2;vast-command:ls\007'
        read -r next
    ",
    );
    let size = egui::vec2(900.0, 600.0);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !matches!(&workspace.panes[&second], Pane::Terminal(pane) if pane.title() == "cd Documents")
    {
        scroll_frame(&ctx, &mut workspace, size, vec![]);
        assert!(Instant::now() < deadline, "第二个终端未就绪");
        thread::sleep(Duration::from_millis(5));
    }
    let activate = |workspace: &mut Workspace, pane, expected| {
        let point = workspace
            .layout
            .rects(Rect::from_min_size(Pos2::ZERO, size))
            .panes
            .into_iter()
            .find(|(id, _)| *id == pane)
            .unwrap()
            .1
            .center();
        let button = |pressed| Event::PointerButton {
            pos: point,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        expect_title(
            &ctx,
            workspace,
            vec![Event::PointerMoved(point), button(true)],
            expected,
        );
        scroll_frame(&ctx, workspace, size, vec![button(false)]);
    };
    activate(&mut workspace, first, "Terminal");
    expect_title(
        &ctx,
        &mut workspace,
        vec![key_event(Key::Enter, Modifiers::NONE)],
        "echo 中文; echo %3B",
    );
    activate(&mut workspace, second, "cd Documents");
    std::fs::write(directory.path().join("release"), []).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let frame = scroll_frame(&ctx, &mut workspace, size, vec![]);
        assert!(
            title_command(&frame).is_none(),
            "后台命令覆盖了活动窗格的标题"
        );
        if matches!(&workspace.panes[&first], Pane::Terminal(pane) if pane.title() == "pwd") {
            break;
        }
        assert!(Instant::now() < deadline, "未收到后台终端的命令通知");
        thread::sleep(Duration::from_millis(5));
    }
    activate(&mut workspace, first, "pwd");
    activate(&mut workspace, PaneId::ROOT, "文档.txt");
    activate(&mut workspace, second, "cd Documents");

    workspace.open_current_path(&ctx, directory.path().into());
    expect_title(
        &ctx,
        &mut workspace,
        vec![],
        directory.path().to_str().unwrap(),
    );
    std::fs::write(directory.path().join("folder-open"), []).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let frame = scroll_frame(&ctx, &mut workspace, size, vec![]);
        assert!(title_command(&frame).is_none(), "活动终端不应覆盖目录标题");
        if matches!(&workspace.panes[&workspace.active], Pane::Terminal(pane) if pane.title() == "ls")
        {
            break;
        }
        assert!(Instant::now() < deadline, "未收到活动终端的新命令");
        thread::sleep(Duration::from_millis(5));
    }
}
