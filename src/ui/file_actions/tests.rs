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
