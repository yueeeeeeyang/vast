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
    let mut pane = crate::ui::Workspace::new(&ctx, None);
    pane.documents
        .display_mut()
        .unwrap()
        .replace(0..0, "草稿")
        .unwrap();

    for chosen in [path.as_path(), directory.path()] {
        let mut launched = None;
        pane.open_with_launcher(
            &ctx,
            OpenTarget::NewWindow,
            Ok(Some(chosen.into())),
            |path| {
                launched = Some(path.to_owned());
                Ok(())
            },
        );
        assert_eq!(launched.as_deref(), Some(chosen));
    }
    assert!(!pane.files.has_dialog());
    assert!(pane.notifications.message.is_none());

    pane.open_with_launcher(
        &ctx,
        OpenTarget::CurrentWindow,
        Ok(Some(path.clone())),
        |_| panic!("在当前窗格打开文件时不能启动新窗口"),
    );
    assert!(matches!(&pane.files.pending, Some(Departure::Open(next)) if next == &path));
    let draft = pane.documents.display().unwrap();
    assert!(draft.path().is_none() && draft.is_dirty());
    assert_eq!(draft.read_text(0..draft.length().unwrap()).unwrap(), "草稿");
}

#[test]
fn cancelling_the_picker_or_failing_to_launch_keeps_the_current_document() {
    let ctx = egui::Context::default();
    let file = tempfile::NamedTempFile::new().unwrap();
    let mut pane = crate::ui::Workspace::new(&ctx, Some(file.path().into()));
    for target in [OpenTarget::CurrentWindow, OpenTarget::NewWindow] {
        pane.open_with_launcher(&ctx, target, Ok(None), |_| panic!("取消选取后不能启动窗口"));
        assert!(pane.notifications.message.is_none() && !pane.files.has_dialog());
        assert_eq!(pane.documents.display().unwrap().path(), Some(file.path()));
    }
    pane.accept_picker(
        &ctx,
        OpenTarget::CurrentWindow,
        Err(io::Error::other("面板异常")),
    );
    assert_eq!(
        pane.notifications.message.as_deref(),
        Some("无法选择文件或文件夹：面板异常")
    );
    assert_eq!(pane.documents.display().unwrap().path(), Some(file.path()));
    let path = Path::new("另一个文档.txt");
    pane.open_with_launcher(&ctx, OpenTarget::NewWindow, Ok(Some(path.into())), |_| {
        Err(std::io::Error::other("启动失败"))
    });
    assert_eq!(
        pane.notifications.message.as_deref(),
        Some("无法在新窗口打开 另一个文档.txt：启动失败")
    );
    assert_eq!(pane.documents.display().unwrap().path(), Some(file.path()));
    assert!(!pane.files.has_dialog());
}

#[test]
fn trash_waits_only_for_the_source_or_output_even_after_switching_documents() {
    let ctx = egui::Context::default();
    let directory = tempfile::tempdir().unwrap();
    let original = directory.path().join("源");
    let output = directory.path().join("输出");
    let copy_dir = directory.path().join("输出副本");
    for folder in [&original, &output, &copy_dir] {
        fs::create_dir(folder).unwrap();
    }
    let source = original.join("原文.txt");
    let target = output.join("另存.txt");
    let copy = copy_dir.join("编码.txt");
    let mut pane = Reader::default();
    pane.start_untitled(&ctx);
    pane.documents
        .source_mut()
        .unwrap()
        .replace(0..0, "正文")
        .unwrap();
    pane.save_with_dialog(&ctx, || Some(source.clone()));
    finish_tasks(&ctx, &mut pane);
    pane.save_as_with_dialog(&ctx, || Some(target.clone()));
    for path in [&original, &source, &output, &target] {
        assert!(pane.has_write_under(path), "另存读写 {}", path.display());
    }
    for path in [&copy_dir, &copy, &output.join("其他.txt")] {
        assert!(!pane.has_write_under(path), "无关目标 {}", path.display());
    }
    finish_tasks(&ctx, &mut pane);
    assert!(!pane.has_write_under(&original));
    pane.start_copy(&ctx, copy.clone(), vast::TextEncoding::Utf16Le, true);
    pane.open(&ctx, source.clone());
    assert_eq!(pane.documents.path(), Some(source.as_path()));
    for path in [&output, &target, &copy_dir, &copy] {
        assert!(
            pane.has_write_under(path),
            "副本任务仍使用 {}",
            path.display()
        );
    }
    assert!(
        !pane.has_write_under(&original),
        "新打开的文件与早先的副本任务无关"
    );
    finish_tasks(&ctx, &mut pane);
    assert!(!pane.has_write_under(directory.path()));
}

#[test]
fn pane_closes_only_after_save_and_encoded_copy_have_finished() {
    let ctx = egui::Context::default();
    let directory = tempfile::tempdir().unwrap();
    let saved = directory.path().join("文档.txt");
    let copy = directory.path().join("副本.txt");
    let mut pane = Reader::default();
    pane.start_untitled(&ctx);
    pane.documents
        .display_mut()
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
    pane.documents
        .display_mut()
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
    let session = pane.documents.display().unwrap();
    assert!(session.is_dirty());
    assert_eq!(
        session.read_text(0..session.length().unwrap()).unwrap(),
        "草稿"
    );
}

#[test]
fn terminal_uses_the_source_directory_and_waits_for_saving_an_untitled_draft() {
    let ctx = egui::Context::default();
    let mut pane = Reader::default();
    pane.start_untitled(&ctx);
    let home = std::env::home_dir().unwrap();
    assert_eq!(
        pane.terminal_directory(None).unwrap(),
        std::path::absolute(home).unwrap()
    );
    pane.request_terminal(&ctx);
    assert!(matches!(
        pane.pane_command.take(),
        Some(PaneCommand::OpenTerminal(OpenTarget::CurrentWindow))
    ));
    assert!(pane.documents.display().unwrap().path().is_none());

    pane.documents
        .display_mut()
        .unwrap()
        .replace(0..0, "草稿")
        .unwrap();
    pane.request_terminal(&ctx);
    assert!(pane.files.has_dialog() && pane.pane_command.is_none());
    let directory = tempfile::tempdir().unwrap();
    pane.save_with_dialog(&ctx, || Some(directory.path().join("尚未创建/文档.txt")));
    finish_tasks(&ctx, &mut pane);
    assert!(pane.files.failure.is_some() && pane.pane_command.is_none());
    pane.save_with_dialog(&ctx, || None);
    assert!(!pane.files.has_dialog() && pane.pane_command.is_none());
    assert!(pane.documents.display().unwrap().is_dirty());

    let folder = directory.path().join("带 空格与'引号的目录");
    fs::create_dir(&folder).unwrap();
    let saved = folder.join("已保存.txt");
    pane.request_terminal(&ctx);
    pane.save_with_dialog(&ctx, || Some(saved.clone()));
    assert!(pane.pane_command.is_none());
    finish_tasks(&ctx, &mut pane);
    assert_eq!(fs::read_to_string(saved).unwrap(), "草稿");
    assert_eq!(
        pane.terminal_directory(Some(directory.path())).unwrap(),
        folder
    );
    assert!(matches!(
        pane.pane_command.take(),
        Some(PaneCommand::OpenTerminal(OpenTarget::CurrentWindow))
    ));
    assert_eq!(pane.files.take_close_decision(), None);
}

#[test]
fn failed_encoded_copy_keeps_terminal_request_pending_and_the_document_open() {
    let ctx = egui::Context::default();
    let directory = tempfile::tempdir().unwrap();
    let mut pane = Reader::default();
    pane.start_untitled(&ctx);
    let (done, completed) = std::sync::mpsc::channel();
    // 等工作线程完成再请求离开，稳定覆盖副本写入失败与取消请求相遇的情形。
    pane.copy_job = Some(
        vast::TranscodeTask::start(
            pane.documents.display().unwrap(),
            directory.path().join("缺少目录/副本.txt"),
            vast::TextEncoding::Utf16Le,
            true,
            move || done.send(()).unwrap(),
        )
        .unwrap(),
    );
    completed.recv_timeout(Duration::from_secs(5)).unwrap();
    pane.request_terminal(&ctx);
    assert!(pane.files.has_dialog() && pane.pane_command.is_none());
    finish_tasks(&ctx, &mut pane);
    assert!(pane.files.failure.is_some());
    assert!(pane.files.has_dialog() && pane.pane_command.is_none());
    pane.files.cancel_departure();
    assert!(!pane.files.has_dialog() && pane.pane_command.is_none());
    assert!(pane.documents.display().is_some());
}
