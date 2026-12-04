use super::*;
use crate::{SaveTask, SyntaxKind};
use std::{fs, io::Write};

const JAVA: &str = "public class Sample {\n    int answer() { return 42; }\n}\n";

/// 使用已生成的源码快照检验会话层，字节码解析与子进程协议由独立的端到端测试覆盖。
fn open_preview(path: &Path) -> Session {
    let mut output = tempfile::tempfile().unwrap();
    output.write_all(JAVA.as_bytes()).unwrap();
    let preview = Source::open(path)
        .unwrap()
        .with_decompiled_text(output)
        .unwrap();
    let mut session = Session::start(
        Some(path.to_owned()),
        Some(TextEncoding::Utf16Be),
        Some(Arc::new(preview)),
        Arc::new(|| {}),
    )
    .unwrap();
    super::tests::wait_for_scroll(&mut session);
    session
}

fn save_as(session: &mut Session, path: &Path) {
    let save = SaveTask::start_as(session, path.to_owned(), || {}).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(result) = save.poll(session) {
            result.unwrap();
            break;
        }
        assert!(Instant::now() < deadline, "等待源码另存超时");
        thread::sleep(Duration::from_millis(1));
    }
    super::tests::wait_for_scroll(session);
}

#[test]
fn decompiled_views_search_and_highlight_java_in_utf8_and_reject_edits() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Sample.CLASS");
    fs::write(&path, b"original").unwrap();
    let mut session = open_preview(&path);
    assert!(session.is_decompiled());
    assert!(!session.is_editable() && !session.is_dirty());
    assert_eq!(session.path(), Some(path.as_path()));
    assert_eq!(session.file_format().unwrap().encoding, TextEncoding::Utf8);
    assert_eq!(
        session.view().unwrap().rows[0].text,
        "public class Sample {"
    );
    assert_eq!(session.line_start(2).unwrap(), Some(22));
    assert_eq!(session.highlight_language(), Some(SyntaxLanguage::Java));
    session.request_highlight(3);
    session
        .start_search("answer", 0, SearchOptions::default())
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while session.highlight_spans().is_empty()
        || matches!(session.search_status(), SearchStatus::Running { .. })
    {
        assert!(Instant::now() < deadline, "等待查找及高亮超时");
        thread::sleep(Duration::from_millis(1));
    }
    let SearchStatus::Found(range) = session.search_status() else {
        panic!("反编译源码应能查到方法名");
    };
    assert_eq!(session.read_text(range).unwrap(), "answer");
    assert!(
        session
            .highlight_spans()
            .iter()
            .any(|span| span.kind == SyntaxKind::Keyword && span.range == (0..6))
    );
    assert!(session.replace(0..0, "x").is_err());
    assert!(SaveTask::start(&session, || {}).is_err());
    assert_eq!(fs::read(path).unwrap(), b"original");
}

#[test]
fn save_as_exports_java_and_protects_original_class_even_through_file_aliases() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Sample.class");
    fs::write(&path, b"original").unwrap();
    let mut session = open_preview(&path);
    assert!(SaveTask::start_as(&session, path.clone(), || {}).is_err());
    let alias = dir.path().join("alias.java");
    fs::hard_link(&path, &alias).unwrap();
    assert!(SaveTask::start_as(&session, alias.clone(), || {}).is_err());
    #[cfg(unix)]
    {
        let symlink = dir.path().join("link.java");
        std::os::unix::fs::symlink(&path, &symlink).unwrap();
        assert!(SaveTask::start_as(&session, symlink, || {}).is_err());
    }
    let renamed = dir.path().join("renamed.java");
    fs::rename(&path, &renamed).unwrap();
    assert!(SaveTask::start_as(&session, alias, || {}).is_err());
    let target = dir.path().join("Sample.java");
    fs::write(&target, "previous").unwrap();
    save_as(&mut session, &target);
    assert!(!session.is_decompiled() && session.is_editable());
    assert_eq!(session.path(), Some(target.as_path()));
    assert_eq!(fs::read_to_string(target).unwrap(), JAVA);
    assert_eq!(fs::read(renamed).unwrap(), b"original");
}

#[test]
fn changing_an_editable_documents_extension_does_not_mark_it_as_decompiled() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("text.class");
    let mut session = Session::untitled(|| {}).unwrap();
    session.replace(0..0, "普通文本").unwrap();
    save_as(&mut session, &path);
    assert_eq!(session.path(), Some(path.as_path()));
    assert!(session.is_editable() && !session.is_decompiled());
    assert_eq!(fs::read_to_string(path).unwrap(), "普通文本");
}
