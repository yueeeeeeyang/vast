use super::*;
use std::time::{Duration, Instant};

#[test]
fn escape_on_the_frame_a_split_file_becomes_ready_keeps_the_original_pane() {
    let directory = tempfile::tempdir().unwrap();
    let selected = directory.path().join("所选文件.txt");
    std::fs::write(&selected, "新文件").unwrap();
    let ctx = egui::Context::default();
    let mut window = Workspace::new(&ctx, None);
    let source = window.active;
    window
        .documents
        .source_mut()
        .unwrap()
        .replace(0..0, "原草稿")
        .unwrap();
    window.accept_picker(
        &ctx,
        OpenTarget::Split(Direction::Right),
        Ok(Some(selected)),
    );

    // 先绘制等待框，再交付已就绪的首屏和 Escape，避免用文件大小猜测后台完成的时机。
    let _ = ctx.run(Default::default(), |ctx| {
        assert!(!PendingFile::cancel_requested(ctx, true));
    });
    let session = window
        .pending_file
        .as_mut()
        .unwrap()
        .reader
        .documents
        .source_mut()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while session.view().is_none() {
        session.poll();
        assert!(session.error().is_none(), "{:?}", session.error());
        assert!(Instant::now() < deadline, "等待读取首屏超时");
        std::thread::yield_now();
    }
    let input = egui::RawInput {
        events: vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }],
        ..Default::default()
    };
    let _ = ctx.run(input, |ctx| window.show(ctx));

    assert!(window.pending_file.is_none());
    assert_eq!(window.active, source);
    assert_eq!(window.panes.len(), 1);
    let draft = window.documents.source().unwrap();
    assert!(draft.is_dirty());
    assert_eq!(
        draft.read_text(0..draft.length().unwrap()).unwrap(),
        "原草稿"
    );
}
