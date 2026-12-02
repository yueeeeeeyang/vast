use super::*;
use std::{
    fs, thread,
    time::{Duration, Instant},
};

/// 等待真实文件写入或取消完成，确保测试也覆盖清理临时文件后的状态交付。
fn finish_tasks(ctx: &egui::Context, pane: &mut Reader) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while pane.files.task.is_some() || pane.copy_job.is_some() {
        pane.poll_file_tasks(ctx);
        assert!(Instant::now() < deadline, "窗格后台文件操作未完成");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn opening_in_a_new_window_preserves_the_draft_while_replacing_it_requires_confirmation() {
    let ctx = egui::Context::default();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("选中的 文档.txt");
    fs::write(&path, "其他文件").unwrap();
    let mut pane = Reader::default();
    pane.start_untitled(&ctx);
    pane.session
        .as_mut()
        .unwrap()
        .replace(0..0, "草稿")
        .unwrap();

    let mut launched = None;
    pane.open_chosen_file(&ctx, OpenTarget::NewWindow, Some(path.clone()), |file| {
        launched = Some(file.to_owned());
        Ok(())
    });
    assert_eq!(launched.as_ref(), Some(&path));
    assert!(!pane.files.has_dialog());
    assert!(pane.notice.is_none());

    pane.open_chosen_file(&ctx, OpenTarget::CurrentWindow, Some(path.clone()), |_| {
        panic!("在当前窗格打开文件时不能启动新窗口")
    });
    assert!(matches!(&pane.files.pending, Some(Departure::Open(next)) if next == &path));
    let draft = pane.session.as_ref().unwrap();
    assert!(draft.path().is_none() && draft.is_dirty());
    assert_eq!(draft.read_text(0..draft.length().unwrap()).unwrap(), "草稿");
}

#[test]
fn cancelling_the_picker_or_failing_to_launch_keeps_the_current_document() {
    let ctx = egui::Context::default();
    let file = tempfile::NamedTempFile::new().unwrap();
    let mut pane = Reader::new(&ctx, Some(file.path().into()));
    for target in [OpenTarget::CurrentWindow, OpenTarget::NewWindow] {
        pane.open_chosen_file(&ctx, target, None, |_| panic!("取消选取后不能启动窗口"));
        assert!(pane.notice.is_none() && !pane.files.has_dialog());
        assert_eq!(pane.session.as_ref().unwrap().path(), Some(file.path()));
    }
    let path = Path::new("另一个文档.txt");
    pane.open_chosen_file(&ctx, OpenTarget::NewWindow, Some(path.into()), |_| {
        Err(std::io::Error::other("启动失败"))
    });
    assert_eq!(
        pane.notice.as_deref(),
        Some("无法在新窗口打开 另一个文档.txt：启动失败")
    );
    assert_eq!(pane.session.as_ref().unwrap().path(), Some(file.path()));
    assert!(!pane.files.has_dialog());
}

#[test]
fn pane_closes_only_after_save_and_encoded_copy_have_finished() {
    let ctx = egui::Context::default();
    let directory = tempfile::tempdir().unwrap();
    let saved = directory.path().join("文档.txt");
    let copy = directory.path().join("副本.txt");
    let mut pane = Reader::default();
    pane.start_untitled(&ctx);
    pane.session
        .as_mut()
        .unwrap()
        .replace(0..0, "正文")
        .unwrap();
    pane.start_copy(&ctx, copy, vast::TextEncoding::Utf16Le, true);
    pane.save_as_with_dialog(&ctx, || Some(saved.clone()));
    assert!(pane.copy_job.is_some() && pane.files.task.is_some());

    pane.request_close(&ctx);
    assert!(pane.files.has_dialog());
    assert_eq!(pane.files.take_close_decision(), None);
    finish_tasks(&ctx, &mut pane);
    assert_eq!(fs::read_to_string(saved).unwrap(), "正文");
    assert!(!pane.needs_close_confirmation());
    assert_eq!(pane.files.take_close_decision(), Some(true));
    assert_eq!(pane.files.take_close_decision(), None);
}

#[test]
fn failed_save_and_cancelled_path_leave_the_pane_open_with_its_draft() {
    let ctx = egui::Context::default();
    let directory = tempfile::tempdir().unwrap();
    let mut pane = Reader::default();
    pane.start_untitled(&ctx);
    pane.session
        .as_mut()
        .unwrap()
        .replace(0..0, "草稿")
        .unwrap();
    pane.request_close(&ctx);
    pane.save_with_dialog(&ctx, || Some(directory.path().join("缺少目录/草稿.txt")));
    finish_tasks(&ctx, &mut pane);
    assert!(pane.files.has_dialog() && pane.files.failure.is_some());
    assert_eq!(pane.files.take_close_decision(), None);

    pane.save_with_dialog(&ctx, || None);
    assert!(!pane.files.has_dialog());
    assert_eq!(pane.files.take_close_decision(), Some(false));
    let session = pane.session.as_ref().unwrap();
    assert!(session.is_dirty());
    assert_eq!(
        session.read_text(0..session.length().unwrap()).unwrap(),
        "草稿"
    );
}
