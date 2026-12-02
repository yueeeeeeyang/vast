#[path = "support/mod.rs"]
mod test_support;

use std::{
    fs::{self, File},
    io::{self, Write},
    path::Path,
    thread,
    time::{Duration, Instant},
};

use tempfile::tempdir;
use vast::{
    EDIT_LIMIT_BYTES, FileFormat, LineEnding, SaveTask, Session, TextEncoding, TranscodeTask,
};

fn open(path: &Path) -> Session {
    let consumer = thread::current();
    ready(Session::open(path.to_owned(), move || consumer.unpark()).unwrap())
}

fn open_as(path: &Path, encoding: TextEncoding) -> Session {
    let consumer = thread::current();
    ready(
        Session::open_with_encoding(path.to_owned(), Some(encoding), move || consumer.unpark())
            .unwrap(),
    )
}

fn ready(mut session: Session) -> Session {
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

fn utf16_file(text: &str, little: bool) -> Vec<u8> {
    std::iter::once(0xfeff)
        .chain(text.encode_utf16())
        .flat_map(|unit| {
            if little {
                unit.to_le_bytes()
            } else {
                unit.to_be_bytes()
            }
        })
        .collect()
}

#[test]
fn utf16_edits_use_encoded_offsets_and_save_original_endianness() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("原始端序.txt");
    for (encoding, little) in [
        (TextEncoding::Utf16Le, true),
        (TextEncoding::Utf16Be, false),
    ] {
        let original = "A中😀\r\nX\r尾\n";
        let bytes = utf16_file(original, little);
        fs::write(&path, &bytes).unwrap();
        let mut session = open(&path);
        assert!(session.is_editable());
        let format = FileFormat {
            encoding,
            has_bom: true,
            has_invalid_encoding: false,
            line_ending: LineEnding::Mixed,
            complete: true,
        };
        assert_eq!(session.file_format(), Some(format));
        assert_eq!(session.length(), Some((bytes.len() - 2) as u64));
        assert_eq!(session.line_start(2).unwrap(), Some(12));
        assert_eq!(session.line_number(11).unwrap(), Some(1));
        assert_eq!(session.read_text(2..8).unwrap(), "中😀");
        assert!(session.read_text(5..7).is_err());
        assert!(session.read_text(4..6).is_err());
        let original_snapshot = session.edit_snapshot().unwrap();
        assert!(original_snapshot.utf8_chunk(u64::MAX).is_err());
        for position in 4..8 {
            assert_eq!(original_snapshot.utf8_offset(position).unwrap(), 4);
            assert_eq!(original_snapshot.document_offset(position).unwrap(), 4);
        }
        assert_eq!(original_snapshot.document_offset(10).unwrap(), 12);
        assert!(
            original_snapshot
                .utf8_offset(original_snapshot.len() + 1)
                .is_err()
        );
        for range in [1..2, 6..8, 4..6] {
            assert!(session.replace(range, "甲").is_err());
        }
        assert!(!session.is_dirty());
        assert_eq!(session.replace(2..8, "𝄞乐").unwrap(), 8);
        assert_eq!(session.read_text(0..8).unwrap(), "A𝄞乐");
        assert_eq!(session.undo().unwrap(), Some(8));
        assert_eq!(session.read_text(0..8).unwrap(), "A中😀");
        assert_eq!(session.redo().unwrap(), Some(8));
        let expected = utf16_file("A𝄞乐\r\nX\r尾\n", little);
        // 低层分页读可以从代理对、甚至从单个字节中间开始。
        assert_eq!(session.read_bytes(3..7).unwrap(), expected[5..9]);
        let task = start_save(&session);
        session.replace(0..2, "B").unwrap();
        finish_save(task, &mut session).unwrap();
        assert!(session.is_dirty());
        assert_eq!(fs::read(&path).unwrap(), expected);
        finish_save(start_save(&session), &mut session).unwrap();
        assert_eq!(
            fs::read(&path).unwrap(),
            utf16_file("B𝄞乐\r\nX\r尾\n", little)
        );
        let reopened = open(&path);
        assert_eq!(reopened.file_format(), Some(format));
        assert_eq!(reopened.read_text(0..8).unwrap(), "B𝄞乐");
    }
}

#[test]
fn malformed_utf16_stays_read_only_and_selection_exposes_decoding_errors() {
    let dir = tempdir().unwrap();
    for (encoding, little) in [
        (TextEncoding::Utf16Le, true),
        (TextEncoding::Utf16Be, false),
    ] {
        let path = dir.path().join("残缺.txt");
        let mut bytes = utf16_file("A", little);
        bytes.extend(if little {
            0xd800u16.to_le_bytes()
        } else {
            0xd800u16.to_be_bytes()
        });
        bytes.push(0x11);
        fs::write(&path, &bytes).unwrap();
        let mut session = open(&path);
        assert!(!session.is_editable());
        let format = session.file_format().unwrap();
        assert_eq!(format.encoding, encoding);
        assert!(format.has_invalid_encoding);
        assert_eq!(session.read_text(0..2).unwrap(), "A");
        assert!(session.read_text(0..5).is_err());
        assert_eq!(session.read_display_text(0..5).unwrap(), "A��");
        assert!(session.replace(0..2, "").is_err());
        assert!(SaveTask::start(&session, || {}).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
}

#[test]
fn explicitly_selected_utf16_saves_without_adding_a_bom() {
    let directory = tempdir().unwrap();
    for (encoding, little) in [
        (TextEncoding::Utf16Le, true),
        (TextEncoding::Utf16Be, false),
    ] {
        let path = directory.path().join("without-bom.txt");
        fs::write(&path, &utf16_file("窗", little)[2..]).unwrap();
        let consumer = thread::current();
        let mut session = ready(
            Session::open_with_encoding(path.clone(), Some(encoding), move || consumer.unpark())
                .unwrap(),
        );
        assert!(!session.file_format().unwrap().has_bom);
        session.replace(2..2, "🌊").unwrap();
        finish_save(start_save(&session), &mut session).unwrap();
        assert_eq!(fs::read(path).unwrap(), &utf16_file("窗🌊", little)[2..]);
    }
}

#[test]
fn utf16_edit_limit_accounts_for_its_bom_and_encoded_paste_length() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("上限.txt");
    fs::write(&path, utf16_file("", false)).unwrap();
    let mut session = open(&path);
    let input = "a".repeat((EDIT_LIMIT_BYTES / 2) as usize);
    assert!(session.replace(0..0, &input).is_err());
    assert!(!session.is_dirty());
    assert_eq!(session.length(), Some(0));
}

#[test]
fn gb_edits_preserve_alternate_original_bytes_and_undo_raw_coordinates() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("source.txt");
    for encoding in [TextEncoding::Gbk, TextEncoding::Gb18030] {
        // 欧元有单字节、双字节两种原始写法。最后一个字符的尾字节本身也能作为 ASCII 解码。
        let original = b"\x80\xa2\xe3\r\nX\r\x81\x40\n";
        fs::write(&path, original).unwrap();
        let mut session = open_as(&path, encoding);
        assert!(session.is_editable());
        assert_eq!(session.line_start(2).unwrap(), Some(5));
        assert_eq!(session.read_text(0..3).unwrap(), "€€");
        assert!(session.read_text(8..9).is_err());
        let initial = session.edit_snapshot().unwrap();
        assert_eq!(initial.utf8_offset(2).unwrap(), 3);
        assert_eq!(initial.document_offset(6).unwrap(), 3);
        assert_eq!(session.replace(1..3, "€").unwrap(), 3);
        assert_eq!(session.replace(0..1, "€").unwrap(), 1);
        assert!(!session.is_dirty());
        assert!(session.replace(2..3, "x").is_err());
        assert_eq!(session.replace(5..6, "海").unwrap(), 7);
        let saving = start_save(&session);
        session.replace(7..7, "A").unwrap();
        finish_save(saving, &mut session).unwrap();
        let mut expected = original.to_vec();
        expected.splice(5..6, [0xba, 0xa3]);
        assert_eq!(fs::read(&path).unwrap(), expected);
        assert!(session.is_dirty());
        assert_eq!(session.undo().unwrap(), Some(7));
        assert!(!session.is_dirty());
        assert_eq!(session.undo().unwrap(), Some(6));
        assert_eq!(session.read_bytes(0..10).unwrap(), original);
        let is_gbk = encoding == TextEncoding::Gbk;
        if is_gbk {
            let error = session.replace(5..6, "海🌊洋").unwrap_err();
            assert!(error.to_string().contains("GBK"));
            assert_eq!(session.redo().unwrap(), Some(7));
            assert!(!session.is_dirty());
            assert!(
                matches!(SaveTask::start(&session, || {}), Err(error) if error.kind() == io::ErrorKind::InvalidInput)
            );
        } else {
            assert_eq!(session.replace(5..6, "🌊").unwrap(), 9);
            assert_eq!(session.line_start(3).unwrap(), Some(10));
            for inside in 6..9 {
                assert!(session.replace(inside..inside, "x").is_err());
            }
            expected.splice(5..7, [0x94, 0x39, 0xb0, 0x38]);
            finish_save(start_save(&session), &mut session).unwrap();
        }
        assert_eq!(fs::read(&path).unwrap(), expected);
        let reopened = open_as(&path, encoding);
        assert_eq!(
            reopened.file_format().unwrap().line_ending,
            LineEnding::Mixed
        );
        assert_eq!(
            reopened.read_text(5..if is_gbk { 7 } else { 9 }).unwrap(),
            if is_gbk { "海" } else { "🌊" }
        );
    }
}

#[test]
fn editable_auto_detection_checks_characters_outside_large_file_samples_and_saves_original_bytes() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("shared.txt");
    // 首、中、尾都是 ASCII，只有四分之一处的字节能够区分编码。
    for (encoded, encoding, text) in [
        (b"\xd6\xd0".as_slice(), TextEncoding::Gbk, "中"),
        (b"\x94\x39\xb0\x38", TextEncoding::Gb18030, "🌊"),
    ] {
        let mut bytes = b"text record\n".repeat(16 * 1024);
        let at = bytes.len() / 4;
        bytes[at..at + encoded.len()].copy_from_slice(encoded);
        fs::write(&path, &bytes).unwrap();
        let mut session = open(&path);
        assert_eq!(session.file_format().unwrap().encoding, encoding);
        let start = at as u64;
        assert_eq!(
            session
                .read_text(start..start + encoded.len() as u64)
                .unwrap(),
            text
        );
        session.replace(0..1, text).unwrap();
        finish_save(start_save(&session), &mut session).unwrap();
        assert_eq!(fs::read(&path).unwrap(), [encoded, &bytes[1..]].concat());
    }
}

#[test]
fn incomplete_gb_sequence_opens_read_only_and_preserves_input() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("truncated.txt");
    for (encoding, input) in [
        (TextEncoding::Gbk, b"x\x81".as_slice()),
        (TextEncoding::Gb18030, b"x\x81\x30\x81"),
    ] {
        fs::write(&path, input).unwrap();
        let mut session = open_as(&path, encoding);
        assert!(!session.is_editable());
        assert!(session.file_format().unwrap().has_invalid_encoding);
        assert!(session.read_text(0..input.len() as u64).is_err());
        assert!(session.replace(0..1, "x").is_err());
        assert_eq!(fs::read(&path).unwrap(), input);
    }
}

#[test]
fn conversion_uses_the_requested_edit_snapshot_and_keeps_the_original() {
    let directory = tempdir().unwrap();
    let source = directory.path().join("source.txt");
    let destination = directory.path().join("copy.txt");
    let original = utf16_file("海", false);
    fs::write(&source, &original).unwrap();
    let mut session = open(&source);
    assert!(matches!(
        TranscodeTask::start(&session, source.clone(), TextEncoding::Utf8, false, || {}),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists
    ));
    session.replace(2..2, "浪").unwrap();
    let consumer = thread::current();
    let task = TranscodeTask::start(
        &session,
        destination.clone(),
        TextEncoding::Utf8,
        false,
        move || consumer.unpark(),
    )
    .unwrap();
    session.replace(4..4, "🌊").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(result) = task.poll() {
            result.unwrap();
            break;
        }
        assert!(Instant::now() < deadline, "等待转换副本超时");
        thread::park_timeout(Duration::from_millis(10));
    }
    assert_eq!(fs::read_to_string(destination).unwrap(), "海浪");
    assert_eq!(fs::read(source).unwrap(), original);
    assert_eq!(session.read_text(0..8).unwrap(), "海浪🌊");
    assert!(session.is_dirty());
}

#[test]
fn cancelling_a_large_conversion_cleans_up_before_reporting_completion() {
    let directory = tempdir().unwrap();
    let source = directory.path().join("large.txt");
    let target = directory.path().join("copy.txt");
    let file = File::create(&source).unwrap();
    crate::test_support::mark_sparse(&file);
    file.set_len(2 << 30).unwrap();
    drop(file);
    let session = open(&source);
    let consumer = thread::current();
    let task = TranscodeTask::start(
        &session,
        target.clone(),
        TextEncoding::Utf16Le,
        true,
        move || consumer.unpark(),
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    // 等待临时文件实际出现，覆盖已经开始写入时关闭窗口的路径。
    while fs::read_dir(directory.path()).unwrap().count() == 1 {
        assert!(Instant::now() < deadline, "未创建转码临时文件");
        thread::yield_now();
    }
    task.cancel();
    while let Some(wait) = deadline.checked_duration_since(Instant::now()) {
        if let Some(result) = task.poll() {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
            assert!(!target.exists());
            assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
            return;
        }
        thread::park_timeout(wait.min(Duration::from_millis(10)));
    }
    panic!("转码取消后未在时限内清理");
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
                encoding: TextEncoding::Utf8,
                has_bom: true,
                has_invalid_encoding: false,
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
