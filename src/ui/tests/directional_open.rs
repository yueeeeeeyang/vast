use super::*;
use egui::{Event, PointerButton};
use file_actions::OpenTarget;
use markdown_modes::await_label;
use split::{Direction, PaneId};
use workspace::Pane;

fn open_terminal_menu(ctx: &egui::Context, window: &mut Workspace, target: &str) {
    click(
        ctx,
        window,
        egui::pos2(ctx.content_rect().center().x, 50.0),
        PointerButton::Secondary,
    );
    let menu = await_label(ctx, window, "Open Terminal");
    find_input(ctx, window, vec![Event::PointerMoved(menu)]);
    let item = await_label(ctx, window, target);
    click(ctx, window, item, PointerButton::Primary);
}

#[test]
fn terminal_menu_from_a_folder_draft_uses_the_open_root() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    for (target, directory, panes) in [("Current", first.path(), 1), ("Down", second.path(), 2)] {
        let ctx = egui::Context::default();
        let mut window = Workspace::new(&ctx, Some(first.path().into()));
        ready(&ctx, &mut window);
        if directory == second.path() {
            window.accept_picker(&ctx, OpenTarget::CurrentWindow, Ok(Some(directory.into())));
        }
        assert!(window.documents.source().unwrap().path().is_none());
        open_terminal_menu(&ctx, &mut window, target);
        assert_eq!(window.panes.len(), panes);
        let Pane::Terminal(terminal) = &window.panes[&window.active] else {
            panic!("从空白文档打开终端后，应激活终端窗格");
        };
        assert_eq!(terminal.directory(), directory);
        assert_eq!(terminal.launch_directory().unwrap(), directory);
    }
}

#[test]
fn terminal_menu_from_a_removed_folder_keeps_the_draft_and_reports_the_root() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().to_owned();
    let ctx = egui::Context::default();
    let mut window = Workspace::new(&ctx, Some(root.clone()));
    ready(&ctx, &mut window);
    await_label(&ctx, &mut window, "空文件夹");
    directory.close().unwrap();
    open_terminal_menu(&ctx, &mut window, "Down");
    assert_eq!(window.panes.len(), 1);
    assert!(matches!(&window.panes[&window.active], Pane::Document(_)));
    let message = window.notifications.message.as_deref().unwrap();
    assert!(message.contains(root.to_str().unwrap()), "{message}");
}

fn assert_active_neighbor(
    ctx: &egui::Context,
    window: &Workspace,
    source: PaneId,
    side: Direction,
) {
    let layout = window.layout.rects(ctx.content_rect());
    assert_eq!(layout.neighbor(source, side), Some(window.active));
}

#[test]
fn terminal_menu_and_file_picker_open_in_the_requested_direction_and_keep_both_sources() {
    let directory = tempfile::tempdir().unwrap();
    let original = directory.path().join("原文.txt");
    let selected = directory.path().join("选中文件.txt");
    std::fs::write(&original, "原文").unwrap();
    std::fs::write(&selected, "所选文件正文").unwrap();

    for (label, side) in [
        ("Right", Direction::Right),
        ("Left", Direction::Left),
        ("Down", Direction::Down),
        ("Up", Direction::Up),
    ] {
        let ctx = egui::Context::default();
        let mut window = Workspace::new(&ctx, Some(original.clone()));
        ready(&ctx, &mut window);
        let source = window.active;
        window
            .documents
            .source_mut()
            .unwrap()
            .replace(0..0, "编辑")
            .unwrap();
        open_terminal_menu(&ctx, &mut window, label);
        assert_eq!(window.panes.len(), 2, "{label}");
        assert_active_neighbor(&ctx, &window, source, side);
        let shell = window.active;
        assert!(
            matches!(&window.panes[&shell], Pane::Terminal(terminal) if terminal.directory() == directory.path())
        );

        window.accept_picker(&ctx, OpenTarget::Split(side), Ok(Some(selected.clone())));
        let deadline = Instant::now() + Duration::from_secs(5);
        while window.panes.len() == 2 {
            assert!(Instant::now() < deadline, "等待 {label} 的文件分屏超时");
            frame(&ctx, &mut window, Default::default());
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(window.panes.len(), 3);
        assert_active_neighbor(&ctx, &window, shell, side);
        ready(&ctx, &mut window);
        let document = window.documents.source().unwrap();
        assert_eq!(document.path(), Some(selected.as_path()));
        assert_eq!(
            document.read_text(0..document.length().unwrap()).unwrap(),
            "所选文件正文"
        );
        assert!(matches!(window.panes[&shell], Pane::Terminal(_)));
        let Pane::Document(reader) = &window.panes[&source] else {
            panic!("原窗格应保留未保存的文档");
        };
        let original = reader.documents.source().unwrap();
        assert!(original.is_dirty());
        assert_eq!(
            original.read_text(0..original.length().unwrap()).unwrap(),
            "编辑原文"
        );
    }
}

#[test]
fn folder_picker_opens_a_draft_on_the_requested_side_and_tree_files_use_it() {
    let directory = tempfile::tempdir().unwrap();
    let selected = directory.path().join("目录树文件.txt");
    std::fs::write(&selected, "侧栏正文").unwrap();
    let ctx = egui::Context::default();
    let mut window = Workspace::new(&ctx, None);
    ready(&ctx, &mut window);
    let source = window.active;
    find_input(&ctx, &mut window, vec![Event::Text("原草稿".into())]);
    window.accept_picker(
        &ctx,
        OpenTarget::Split(Direction::Left),
        Ok(Some(directory.path().into())),
    );
    let row = await_label(&ctx, &mut window, "目录树文件.txt");
    assert_eq!(window.panes.len(), 2);
    assert_active_neighbor(&ctx, &window, source, Direction::Left);
    let target = window.active;
    let draft = window.documents.source().unwrap();
    assert!(draft.path().is_none() && !draft.is_dirty() && draft.is_editable());
    click(&ctx, &mut window, row, PointerButton::Primary);
    ready(&ctx, &mut window);
    assert_eq!(window.active, target);
    assert_eq!(
        window.documents.source().unwrap().path(),
        Some(selected.as_path())
    );
    let Pane::Document(reader) = &window.panes[&source] else {
        panic!("原草稿窗格应保留");
    };
    assert!(reader.documents.source().unwrap().is_dirty());
}

#[cfg(unix)]
#[test]
fn terminal_split_with_a_removed_directory_reports_the_error_and_keeps_the_dirty_document() {
    let directory = tempfile::tempdir().unwrap();
    let parent = directory.path().to_owned();
    let path = parent.join("原文.txt");
    std::fs::write(&path, "原文").unwrap();
    let ctx = egui::Context::default();
    let mut window = Workspace::new(&ctx, Some(path.clone()));
    ready(&ctx, &mut window);
    let source = window.active;
    window
        .documents
        .source_mut()
        .unwrap()
        .replace(0..0, "编辑")
        .unwrap();
    directory.close().unwrap();

    open_terminal_menu(&ctx, &mut window, "Up");
    assert_eq!(window.active, source);
    assert_eq!(window.panes.len(), 1);
    assert!(!window.layout.is_split());
    let message = window.notifications.message.as_deref().unwrap();
    assert!(
        message.contains("终端") && message.contains(parent.to_str().unwrap()),
        "{message}"
    );
    let document = window.documents.source().unwrap();
    assert!(document.is_dirty());
    assert_eq!(document.path(), Some(path.as_path()));
    assert_eq!(
        document.read_text(0..document.length().unwrap()).unwrap(),
        "编辑原文"
    );
}

#[test]
fn cancelled_and_failed_file_picks_leave_the_dirty_pane_in_place() {
    let ctx = egui::Context::default();
    let mut window = Workspace::new(&ctx, None);
    ready(&ctx, &mut window);
    let source = window.active;
    find_input(&ctx, &mut window, vec![Event::Text("保留草稿".into())]);
    window.accept_picker(&ctx, OpenTarget::Split(Direction::Down), Ok(None));
    assert!(window.notifications.message.is_none());
    let directory = tempfile::tempdir().unwrap();
    let missing = directory.path().join("已移除的文件.txt");
    let broken = directory.path().join("损坏.class");
    std::fs::write(&broken, b"invalid").unwrap();
    for (result, diagnostic) in [
        (Err(std::io::Error::other("面板错误")), "面板错误"),
        (Ok(Some(missing)), "已移除的文件.txt"),
        (Ok(Some(broken)), "损坏.class"),
    ] {
        window.accept_picker(&ctx, OpenTarget::Split(Direction::Down), result);
        let deadline = Instant::now() + Duration::from_secs(5);
        while window.notifications.message.is_none() {
            assert!(Instant::now() < deadline, "等待打开错误超时：{diagnostic}");
            frame(&ctx, &mut window, Default::default());
            thread::sleep(Duration::from_millis(1));
        }
        assert!(
            window
                .notifications
                .message
                .take()
                .unwrap()
                .contains(diagnostic)
        );
        assert_eq!(window.active, source);
        assert_eq!(window.panes.len(), 1);
        assert!(!window.layout.is_split());
        let document = window.documents.source().unwrap();
        assert!(document.is_dirty());
        assert_eq!(
            document.read_text(0..document.length().unwrap()).unwrap(),
            "保留草稿"
        );
    }
}
