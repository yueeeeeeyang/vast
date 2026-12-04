use super::*;
use crate::ui::{terminal::TerminalPane, workspace::Pane};
use std::path::Path;

// 子进程持有 PTY 前台组直到收到一行输入。随后 Shell 留在原窗格继续等候。
const FOREGROUND: &str = r#"set -m
/bin/sh -c ': > running; IFS= read -r answer; printf %s "$answer" > answer'
: > done
IFS= read -r finish"#;

fn await_condition(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready() {
        assert!(Instant::now() < deadline, "等待终端任务状态超时");
        thread::sleep(Duration::from_millis(5));
    }
}

fn start_job(ctx: &egui::Context, window: &mut Workspace, directory: &Path) {
    let terminal = TerminalPane::start_shell(
        ctx,
        directory,
        Some("/bin/sh".into()),
        vec!["-c".into(), FOREGROUND.into()],
    )
    .unwrap();
    await_condition(|| directory.join("running").exists());
    assert!(terminal.has_running_task().unwrap());
    window
        .panes
        .insert(window.active, Pane::Terminal(Box::new(terminal)));
    frame(ctx, window, egui::RawInput::default());
}

fn finish_job(ctx: &egui::Context, window: &mut Workspace, directory: &Path) {
    find_input(
        ctx,
        window,
        vec![
            Event::Text("继续运行".into()),
            key_event(Key::Enter, Modifiers::NONE),
        ],
    );
    await_condition(|| directory.join("done").exists());
    assert_eq!(
        std::fs::read_to_string(directory.join("answer")).unwrap(),
        "继续运行"
    );
    let Pane::Terminal(terminal) = &window.panes[&window.active] else {
        panic!("原终端应保留")
    };
    await_condition(|| !terminal.has_running_task().unwrap());
}

fn button(ctx: &egui::Context, window: &mut Workspace, label: &str) {
    let position = label_position(ctx, window, label);
    click(ctx, window, position, PointerButton::Primary);
    // 松开时结束模态，下一次刷新才把输入层交回正文。
    frame(ctx, window, egui::RawInput::default());
}

#[test]
fn busy_split_and_current_replacements_keep_the_session_on_cancel_or_failure() {
    let ctx = egui::Context::default();
    let root = tempfile::tempdir().unwrap();
    let mut window = Workspace::new(&ctx, None);
    ready(&ctx, &mut window);
    let left = egui::pos2(80.0, 50.0);
    let right = egui::pos2(600.0, 50.0);
    choose_split(&ctx, &mut window, left, "Right");
    start_job(&ctx, &mut window, root.path());
    choose_close(&ctx, &mut window, right);
    button(&ctx, &mut window, "取消");
    assert_eq!(window.panes.len(), 2);
    choose_current_terminal(&ctx, &mut window, right);
    button(&ctx, &mut window, "取消");
    let missing = root.path().join("已删除的文件");
    window.open_current_path(&ctx, missing);
    button(&ctx, &mut window, "关闭终端");
    await_condition(|| {
        painted_text(&ctx, &mut window)
            .iter()
            .any(|(label, _)| label == "关闭")
    });
    button(&ctx, &mut window, "关闭");
    finish_job(&ctx, &mut window, root.path());
    choose_close(&ctx, &mut window, right);
    assert_eq!(
        window.panes.len(),
        1,
        "外部命令已完成后，空闲 Shell 直接关闭"
    );
}

#[test]
fn a_busy_terminal_opens_the_selected_file_after_confirmation() {
    let ctx = egui::Context::default();
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("另一份文档.txt");
    std::fs::write(&path, "文件正文").unwrap();
    let mut window = Workspace::new(&ctx, None);
    ready(&ctx, &mut window);
    start_job(&ctx, &mut window, root.path());
    window.open_current_path(&ctx, path.clone());
    button(&ctx, &mut window, "取消");
    assert!(matches!(window.panes[&window.active], Pane::Terminal(_)));
    window.open_current_path(&ctx, path);
    button(&ctx, &mut window, "关闭终端");
    await_condition(|| {
        frame(&ctx, &mut window, egui::RawInput::default());
        matches!(window.panes[&window.active], Pane::Document(_))
    });
    assert_eq!(active_text(&window), "文件正文");
}

#[test]
fn opening_a_folder_alongside_a_running_terminal_keeps_the_job() {
    let ctx = egui::Context::default();
    let root = tempfile::tempdir().unwrap();
    let mut window = Workspace::new(&ctx, None);
    start_job(&ctx, &mut window, root.path());
    window.open_current_path(&ctx, root.path().to_owned());
    await_condition(|| {
        let labels = painted_text(&ctx, &mut window);
        assert!(labels.iter().all(|(label, _)| label != "关闭终端？"));
        labels.iter().any(|(label, _)| label == "running")
    });
    assert!(matches!(window.panes[&window.active], Pane::Terminal(_)));
    finish_job(&ctx, &mut window, root.path());
}

#[test]
fn quitting_waits_for_every_document_and_frontmost_job_before_destroying_any_pane() {
    let ctx = egui::Context::default();
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let mut window = Workspace::new(&ctx, None);
    ready(&ctx, &mut window);
    find_input(&ctx, &mut window, vec![Event::Text("未保存".into())]);
    choose_split(&ctx, &mut window, egui::pos2(80.0, 50.0), "Right");
    let first_id = window.active;
    choose_split(&ctx, &mut window, egui::pos2(600.0, 50.0), "Down");
    let second_id = window.active;
    start_job(&ctx, &mut window, second.path());
    click(
        &ctx,
        &mut window,
        egui::pos2(600.0, 50.0),
        PointerButton::Primary,
    );
    assert_eq!(window.active, first_id);
    start_job(&ctx, &mut window, first.path());

    let mut close = egui::RawInput::default();
    close
        .viewports
        .get_mut(&egui::ViewportId::ROOT)
        .unwrap()
        .events
        .push(egui::ViewportEvent::Close);
    frame(&ctx, &mut window, close);
    button(&ctx, &mut window, "关闭终端");
    assert_eq!(active_text(&window), "未保存");
    button(&ctx, &mut window, "Discard Changes");
    assert_eq!(window.active, second_id);
    button(&ctx, &mut window, "取消");
    assert_eq!(window.panes.len(), 3);
    finish_job(&ctx, &mut window, second.path());
    click(
        &ctx,
        &mut window,
        egui::pos2(600.0, 50.0),
        PointerButton::Primary,
    );
    finish_job(&ctx, &mut window, first.path());
    click(
        &ctx,
        &mut window,
        egui::pos2(80.0, 50.0),
        PointerButton::Primary,
    );
    assert!(window.documents.display().unwrap().is_dirty());
    assert_eq!(active_text(&window), "未保存");
}

#[test]
fn approving_a_running_job_applies_only_the_requested_replacement_or_close() {
    let ctx = egui::Context::default();
    let root = tempfile::tempdir().unwrap();
    let replacement = tempfile::tempdir().unwrap();
    let file = root.path().join("新文档");
    std::fs::write(&file, "打开成功").unwrap();
    let mut window = Workspace::new(&ctx, None);
    ready(&ctx, &mut window);
    let left = egui::pos2(80.0, 50.0);
    let right = egui::pos2(600.0, 50.0);
    choose_split(&ctx, &mut window, left, "Right");

    let start = |window: &mut Workspace, directory: &str| {
        let directory = root.path().join(directory);
        std::fs::create_dir(&directory).unwrap();
        start_job(&ctx, window, &directory);
    };
    start(&mut window, "替换终端");
    window.start_terminal(&ctx, replacement.path().into());
    button(&ctx, &mut window, "关闭终端");
    let Pane::Terminal(terminal) = &window.panes[&window.active] else {
        panic!("应换为新终端")
    };
    assert_eq!(terminal.directory(), replacement.path());

    start(&mut window, "替换文件");
    window.open_current_path(&ctx, file);
    button(&ctx, &mut window, "关闭终端");
    await_condition(|| {
        frame(&ctx, &mut window, egui::RawInput::default());
        matches!(window.panes[&window.active], Pane::Document(_))
    });
    ready(&ctx, &mut window);
    assert_eq!(active_text(&window), "打开成功");

    start(&mut window, "关闭窗格");
    choose_close(&ctx, &mut window, right);
    button(&ctx, &mut window, "关闭终端");
    assert_eq!(window.panes.len(), 1);
    assert_eq!(active_text(&window), "", "相邻窗格一直保留");
}
