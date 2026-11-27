use std::{
    fs::{self, File},
    io::{self, Write},
    path::Path,
    thread,
    time::{Duration, Instant},
};

use tempfile::tempdir;
use vast::{EDIT_LIMIT_BYTES, FileFormat, LineEnding, SaveTask, Session};

fn open(path: &Path) -> Session {
    let consumer = thread::current();
    let mut session = Session::open(path.to_owned(), move || consumer.unpark()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while session.is_loading() {
        session.poll();
        assert!(Instant::now() < deadline, "等待文档打开超时");
        if session.is_loading() {
            thread::park_timeout(Duration::from_millis(10));
        }
    }
    assert!(session.error().is_none(), "{:?}", session.error());
    session
}

fn start_save(session: &Session) -> SaveTask {
    let consumer = thread::current();
    SaveTask::start(session, move || consumer.unpark()).unwrap()
}

fn finish_save(task: SaveTask, session: &mut Session) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(result) = task.poll(session) {
            return result;
        }
        assert!(Instant::now() < deadline, "等待后台保存超时");
        thread::park_timeout(Duration::from_millis(10));
    }
}

#[test]
fn saving_a_snapshot_preserves_bom_line_endings_and_subsequent_edits() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("文档.txt");
    fs::write(&path, "\u{feff}甲\r\nB\rC\nD").unwrap();
    let mut session = open(&path);
    session.replace(0..3, "乙").unwrap();
    let first = start_save(&session);
    assert!(
        matches!(SaveTask::start(&session, || {}), Err(e) if e.kind() == io::ErrorKind::WouldBlock)
    );
    session.replace(5..6, "第二版").unwrap();
    finish_save(first, &mut session).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "\u{feff}乙\r\nB\rC\nD");
    assert!(session.is_dirty());
    assert!(session.undo().unwrap().is_some());
    assert!(!session.is_dirty());
    assert!(session.redo().unwrap().is_some());
    assert!(session.is_dirty());
    finish_save(start_save(&session), &mut session).unwrap();
    assert!(!session.is_dirty());
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "\u{feff}乙\r\n第二版\rC\nD"
    );
    let reopened = open(&path);
    assert_eq!(
        reopened.read_text(0..reopened.length().unwrap()).unwrap(),
        "乙\r\n第二版\rC\nD"
    );
}

#[test]
fn an_external_replacement_while_dirty_preserves_both_versions() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("文档.txt");
    fs::write(&path, "原文件").unwrap();
    let mut session = open(&path);
    session.replace(0..9, "本地").unwrap();
    let mut outside = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
    outside.write_all("新文件".as_bytes()).unwrap();
    fs::rename(outside.into_temp_path(), &path).unwrap();
    let error = finish_save(start_save(&session), &mut session).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert_eq!(
        error.to_string(),
        "The file changed on disk. Reopen it to continue."
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), "新文件");
    assert_eq!(session.read_text(0..6).unwrap(), "本地");
    assert!(session.is_dirty());
    session.replace(6..6, "修改").unwrap();
    assert_eq!(session.read_text(0..12).unwrap(), "本地修改");
}

#[test]
fn exactly_64_mib_including_bom_is_editable_and_rejects_growth_atomically() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("边界.txt");
    let mut file = File::create(&path).unwrap();
    file.write_all(b"\xef\xbb\xbf").unwrap();
    file.set_len(EDIT_LIMIT_BYTES).unwrap();
    drop(file);
    let mut session = open(&path);
    assert!(session.is_editable());
    let length = EDIT_LIMIT_BYTES - 3;
    assert_eq!(session.length(), Some(length));
    session.replace(length - 1..length, "x").unwrap();
    let revision = session.revision();
    assert!(session.replace(length - 1..length, "中文").is_err());
    assert_eq!(session.revision(), revision);
    assert_eq!(session.read_text(length - 1..length).unwrap(), "x");
    assert!(session.is_dirty());
    assert!(session.undo().unwrap().is_some());
    assert!(!session.is_dirty());
    assert_eq!(fs::metadata(&path).unwrap().len(), EDIT_LIMIT_BYTES);
}

#[test]
fn empty_documents_round_trip_with_their_original_bom_policy() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("空文档.txt");
    for header in [b"".as_slice(), b"\xef\xbb\xbf".as_slice()] {
        fs::write(&path, header).unwrap();
        let mut session = open(&path);
        assert_eq!(session.length(), Some(0));
        session.replace(0..0, "第一行").unwrap();
        finish_save(start_save(&session), &mut session).unwrap();
        assert_eq!(
            fs::read(&path).unwrap(),
            [header, "第一行".as_bytes()].concat()
        );
        session.replace(0..9, "").unwrap();
        finish_save(start_save(&session), &mut session).unwrap();
        assert_eq!(fs::read(&path).unwrap(), header);
        assert_eq!(session.line_count(), Some(1));
    }
}

#[test]
fn above_limit_and_invalid_utf8_files_stay_read_only() {
    let dir = tempdir().unwrap();
    let large = dir.path().join("超限.txt");
    File::create(&large)
        .unwrap()
        .set_len(EDIT_LIMIT_BYTES + 1)
        .unwrap();
    let invalid = dir.path().join("非法编码.txt");
    fs::write(&invalid, b"abc\xff\n").unwrap();
    for (path, reason) in [
        (large, "File exceeds 64 MiB"),
        (invalid, "File contains invalid UTF-8"),
    ] {
        let mut session = open(&path);
        assert!(session.view().is_some());
        assert!(!session.is_editable());
        assert_eq!(session.read_only_reason(), Some(reason));
        assert!(session.replace(0..0, "改").is_err());
        assert!(SaveTask::start(&session, || {}).is_err());
        assert!(!session.is_dirty());
    }
}

#[test]
fn read_only_selection_rejects_a_changed_source() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("只读.txt");
    fs::write(&path, b"old\xff").unwrap();
    let session = open(&path);
    assert!(!session.is_editable());
    assert_eq!(session.read_bytes(0..3).unwrap(), b"old");
    fs::write(&path, b"changed").unwrap();
    assert!(session.read_bytes(0..3).is_err());
}

#[test]
fn format_tracks_edits_across_crlf_boundaries_and_history() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("格式.txt");
    fs::write(&path, "\u{feff}\rX\n").unwrap();
    let mut session = open(&path);
    let format = |session: &Session, line_ending| {
        assert_eq!(
            session.file_format(),
            Some(FileFormat {
                has_utf8_bom: true,
                has_invalid_utf8: false,
                line_ending,
                complete: true,
            })
        );
    };
    format(&session, LineEnding::Mixed);
    session.replace(1..2, "").unwrap();
    format(&session, LineEnding::CrLf);
    session.replace(0..1, "").unwrap();
    format(&session, LineEnding::Lf);
    session.replace(0..1, "\r").unwrap();
    format(&session, LineEnding::Cr);
    session.replace(0..1, "").unwrap();
    format(&session, LineEnding::None);
    session.undo().unwrap();
    format(&session, LineEnding::Cr);
    session.redo().unwrap();
    format(&session, LineEnding::None);
}
