#[path = "support/mod.rs"]
mod test_support;

use std::{
    fs::{self, File},
    io::{Seek, SeekFrom, Write},
    path::Path,
    thread,
    time::{Duration, Instant},
};

use tempfile::NamedTempFile;
use vast::{Navigation, Session};

#[cfg(windows)]
#[test]
fn extending_a_sparse_fixture_only_allocates_the_written_ranges() {
    use std::os::windows::{ffi::OsStrExt, fs::MetadataExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_SPARSE_FILE, GetCompressedFileSizeW,
    };

    const LENGTH: u64 = 8 << 20;
    let mut file = NamedTempFile::new().unwrap();
    crate::test_support::mark_sparse(file.as_file());
    file.as_file().set_len(LENGTH).unwrap();
    file.seek(SeekFrom::Start(LENGTH - 1)).unwrap();
    file.write_all(b"x").unwrap();
    file.as_file().sync_all().unwrap();

    let metadata = file.as_file().metadata().unwrap();
    assert_eq!(metadata.len(), LENGTH);
    assert_ne!(metadata.file_attributes() & FILE_ATTRIBUTE_SPARSE_FILE, 0);
    let path: Vec<u16> = file.path().as_os_str().encode_wide().chain([0]).collect();
    let mut high = 0;
    // 路径以空字符结尾，high 在调用期间可写；返回值包含稀疏文件的实际磁盘占用。
    let low = unsafe { GetCompressedFileSizeW(path.as_ptr(), &mut high) };
    assert_ne!(
        low,
        u32::MAX,
        "无法读取稀疏文件占用：{}",
        std::io::Error::last_os_error()
    );
    let allocated = (u64::from(high) << 32) | u64::from(low);
    assert!(
        allocated <= LENGTH / 4,
        "稀疏样本实际占用了 {allocated} 字节"
    );
}

#[test]
fn new_gb_navigation_supersedes_a_seek_into_an_unindexed_ambiguous_run() {
    let mut file = NamedTempFile::new().unwrap();
    crate::test_support::mark_sparse(file.as_file());
    file.write_all(b"first\nsecond\n").unwrap();
    let far = 99u64 << 30;
    file.seek(SeekFrom::Start(far - (2 << 20))).unwrap();
    file.write_all(&[0xb0, 0xa1].repeat((1 << 20) + 8)).unwrap();
    let consumer = thread::current();
    let mut session = Session::open_with_encoding(
        file.path().to_owned(),
        Some(vast::TextEncoding::Gb18030),
        move || consumer.unpark(),
    )
    .unwrap();
    go(&mut session, Navigation::Byte(0));
    session.navigate(Navigation::Byte(far), 2, 64);
    // 目标之前有未索引的连续高位字节；后来的导航应当能立即返回开头。
    go(&mut session, Navigation::ScrollToLine(2));
    assert_eq!(session.view().unwrap().rows[0].text, "second");
    assert!(session.progress().scanned < far);
}

#[test]
fn gb_jump_into_a_long_chinese_record_resolves_before_the_prefix_is_indexed() {
    let mut file = NamedTempFile::new().unwrap();
    crate::test_support::mark_sparse(file.as_file());
    let far = 70_u64 << 30;
    file.seek(SeekFrom::Start(far)).unwrap();
    file.write_all(b"\n").unwrap();
    file.write_all(&[0xb0, 0xa1].repeat(120 * 1024)).unwrap();
    file.write_all(b"\r\nend").unwrap();
    let consumer = thread::current();
    let mut session = Session::open_with_encoding(
        file.path().to_owned(),
        Some(vast::TextEncoding::Gbk),
        move || consumer.unpark(),
    )
    .unwrap();
    let target = far + (200 << 10);
    go(&mut session, Navigation::Byte(target));
    let view = session.view().unwrap();
    assert_eq!(view.anchor, target - 1);
    assert!(view.rows[0].text.starts_with('啊'));
    assert!(session.progress().scanned < far);
}

fn open(path: &Path) -> Session {
    let consumer = thread::current();
    Session::open(path.to_owned(), move || consumer.unpark()).unwrap()
}

fn settle(session: &mut Session) {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        session.poll();
        if !session.is_loading() {
            break;
        }
        assert!(Instant::now() < until, "等待视口超时");
        thread::park_timeout(Duration::from_millis(20));
    }
}

fn go(session: &mut Session, navigation: Navigation) {
    session.navigate(navigation, 36, 100);
    settle(session);
    assert!(session.error().is_none(), "{:?}", session.error());
}

#[test]
fn an_open_failure_keeps_its_stage_path_and_original_io_cause() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("不存在的文件.txt");
    let mut session = open(&path);
    settle(&mut session);
    let message = session.error().unwrap().to_owned();
    assert!(message.contains("打开文档") && message.contains("不存在的文件.txt"));
    let error = session
        .start_search("x", 0, Default::default())
        .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    assert_eq!(error.to_string(), message);
    let cause = error
        .get_ref()
        .unwrap()
        .source()
        .unwrap()
        .downcast_ref::<std::io::Error>()
        .unwrap();
    assert!(cause.raw_os_error().is_some());
}

#[test]
fn word_wrap_scrolls_by_display_rows_and_keeps_edits_and_physical_lines() {
    let consumer = thread::current();
    let mut session = Session::untitled(move || consumer.unpark()).unwrap();
    let text = "abcd1234efgh\r\nend";
    session.replace(0..0, text).unwrap();
    session.set_word_wrap(true);
    session.navigate(Navigation::Byte(0), 4, 4);
    settle(&mut session);
    let view = session.view().unwrap();
    assert_eq!(
        view.rows
            .iter()
            .map(|row| row.text.as_str())
            .collect::<Vec<_>>(),
        ["abcd", "1234", "efgh", "end"]
    );
    assert_eq!(view.logical_line_offset(2), 0);
    assert_eq!(view.logical_line_offset(3), 1);
    let revision = session.revision();
    session.navigate(Navigation::Rows(1), 4, 4);
    settle(&mut session);
    assert_eq!(session.view().unwrap().anchor, 4);
    session.navigate(Navigation::Rows(-1), 4, 4);
    settle(&mut session);
    assert_eq!(session.view().unwrap().anchor, 0);
    session.navigate(Navigation::Refresh, 4, 6);
    settle(&mut session);
    assert_eq!(session.view().unwrap().rows[0].text, "abcd12");
    session.replace(0..4, "xy").unwrap();
    settle(&mut session);
    assert_eq!(session.view().unwrap().rows[0].text, "xy1234");
    session.undo().unwrap();
    settle(&mut session);
    assert_eq!(session.view().unwrap().rows[0].text, "abcd12");
    session.set_word_wrap(false);
    settle(&mut session);
    assert_eq!(session.view().unwrap().rows.len(), 2);
    assert_eq!(session.revision(), revision);
    assert_eq!(session.read_text(0..text.len() as u64).unwrap(), text);
    session.undo().unwrap();
    assert_eq!(session.length(), Some(0));
}

#[test]
fn wrapped_navigation_recovers_from_an_invalid_target_and_cancels_a_large_scroll() {
    let mut file = NamedTempFile::new().unwrap();
    crate::test_support::mark_sparse(file.as_file());
    file.write_all(b"top\r\n").unwrap();
    let far = 10_u64 << 30;
    file.seek(SeekFrom::Start(far)).unwrap();
    file.write_all(b"\r\nend").unwrap();
    let mut session = open(file.path());
    session.set_word_wrap(true);
    session.navigate(Navigation::Byte(far + 10), 5, 20);
    settle(&mut session);
    assert!(session.error().is_some());
    session.navigate(Navigation::CenterByte(far + 2), 5, 20);
    settle(&mut session);
    assert!(session.error().is_none());
    assert!(
        session
            .view()
            .unwrap()
            .rows
            .iter()
            .any(|row| row.text == "end")
    );
    session.navigate(Navigation::Rows(i32::MIN), 5, 20);
    session.navigate(Navigation::Byte(0), 5, 20);
    settle(&mut session);
    let view = session.view().unwrap();
    assert_eq!(view.anchor, 0);
    assert_eq!(view.rows[0].text, "top");
}

#[test]
fn a_far_read_only_view_reports_invalid_utf8_before_the_index_reaches_it() {
    let mut file = NamedTempFile::new().unwrap();
    crate::test_support::mark_sparse(file.as_file());
    file.write_all(b"\xef\xbb\xbf").unwrap();
    let offset = 100u64 << 30;
    file.seek(SeekFrom::Start(3 + offset - 1)).unwrap();
    file.write_all(b"\nabc\xff\r\n").unwrap();
    let mut session = open(file.path());
    go(&mut session, Navigation::Byte(offset));
    assert!(!session.view().unwrap().rows[0].invalid.is_empty());
    let format = session.file_format().unwrap();
    assert!(format.has_bom && format.has_invalid_encoding);
    assert!(!format.complete);
}

#[test]
fn centered_navigation_uses_visible_lines_and_fills_the_last_page() {
    let mut file = NamedTempFile::new().unwrap();
    let text = (1..=90).map(|n| format!("第{n}行\r\n")).collect::<String>();
    file.write_all(text.as_bytes()).unwrap();
    let mut session = open(file.path());
    // go 请求 36 行，其中 35 行可见，第 36 行用于预读。
    for (target, top, row, text) in [
        (Navigation::CenterLine(60), 43, 17, "第60行"),
        (
            Navigation::CenterByte(text.find("第4行").unwrap() as u64 + 1),
            1,
            3,
            "第4行",
        ),
        (Navigation::CenterLine(89), 57, 32, "第89行"),
        (Navigation::CenterByte(text.len() as u64), 57, 34, ""),
    ] {
        go(&mut session, target);
        let view = session.view().unwrap();
        assert_eq!(view.first_line_number, Some(top));
        assert_eq!(view.rows[row].text, text);
    }
    for invalid in [
        Navigation::CenterLine(0),
        Navigation::CenterByte(text.len() as u64 + 1),
    ] {
        session.navigate(invalid, 36, 100);
        settle(&mut session);
        assert!(session.error().is_some());
    }
}

#[test]
fn centered_match_keeps_a_visible_column_and_reveals_a_distant_byte_on_a_middle_row() {
    let mut file = NamedTempFile::new().unwrap();
    let prefix = "a".repeat(160);
    let before = format!("{prefix}\n").repeat(30);
    let long = "b".repeat(128 * 1024);
    write!(file, "{before}{long}目标{prefix}\n{before}").unwrap();
    let mut session = open(file.path());
    go(&mut session, Navigation::HorizontalTo(40));
    go(&mut session, Navigation::CenterByte(20 * 161 + 77));
    assert_eq!(session.view().unwrap().horizontal_offset, 40);

    let target = (before.len() + long.len()) as u64;
    go(&mut session, Navigation::CenterByte(target + 1));
    for _ in 0..2 {
        let view = session.view().unwrap();
        assert_eq!(view.first_line_number, Some(14));
        let row = &view.rows[17];
        assert!(row.text.contains("目标"));
        assert!(row.project_range(&(target..target + 6)).is_some());
        go(&mut session, Navigation::Refresh);
    }
    let first_byte = session.view().unwrap().rows[17].start;
    go(&mut session, Navigation::CenterByte(target + 30));
    assert_eq!(session.view().unwrap().rows[17].start, first_byte);
}

#[test]
fn centered_match_after_an_indexed_giant_line_uses_the_correct_logical_row() {
    let mut file = NamedTempFile::new().unwrap();
    let before = "第一段\n".repeat(60);
    let after = "后一段\n".repeat(60);
    let giant = "x".repeat(4 * 1024 * 1024);
    write!(file, "{before}{giant}\r\n中间\r\n命中\n{after}").unwrap();
    let mut session = open(file.path());
    // 等待按行导航抵达巨行之后，保证同一文档的稀疏索引已经就绪。
    go(&mut session, Navigation::Line(90));
    let before_jump = session.viewport_bytes_read();
    let target = (before.len() + giant.len() + "\r\n中间\r\n".len()) as u64;
    go(&mut session, Navigation::CenterByte(target));
    let view = session.view().unwrap();
    assert_eq!(view.first_line_number, Some(46));
    assert_eq!(view.rows[16].text, "中间");
    assert_eq!(view.rows[17].text, "命中");
    assert_eq!(view.rows[17].start, target);
    assert!(session.viewport_bytes_read() - before_jump < 1024 * 1024);
}

#[test]
fn sparse_200_gib_seek_scroll_and_page_cache_are_independent_of_index() {
    const OFFSET: u64 = 160 << 30;
    let mut file = NamedTempFile::new().unwrap();
    crate::test_support::mark_sparse(file.as_file());
    file.as_file().set_len(200 << 30).unwrap();
    file.seek(SeekFrom::Start(OFFSET)).unwrap();
    file.write_all("\n前一行\r\n目标\n下一行\n".as_bytes())
        .unwrap();
    let mut session = open(file.path());
    settle(&mut session);
    assert_eq!(session.length(), Some(200 << 30));
    assert!(session.viewport_bytes_read() <= 3 * 65536);
    let target = OFFSET + "\n前一行\r\n".len() as u64;
    go(&mut session, Navigation::Byte(target + 1));
    assert_eq!(session.view().unwrap().rows[0].text, "目标");
    let loaded = session.viewport_bytes_read();
    go(&mut session, Navigation::Rows(-1));
    assert_eq!(session.view().unwrap().anchor, OFFSET + 1);
    assert_eq!(session.view().unwrap().rows[0].text, "前一行");
    go(&mut session, Navigation::Rows(1));
    assert_eq!(session.view().unwrap().anchor, target);
    assert!(session.viewport_bytes_read() <= loaded + 65536);
    assert!(session.viewport_bytes_read() < 1024 * 1024);
    assert!(!session.progress().complete);
    go(&mut session, Navigation::CenterByte(target + 1));
    let view = session.view().unwrap();
    assert_eq!(view.rows[0].text, "前一行");
    assert_eq!(view.rows[1].text, "目标");
    assert!(session.viewport_bytes_read() < 1024 * 1024);
    assert!(!session.progress().complete);
}

#[test]
fn superseded_line_seek_and_reopened_document_cannot_replace_current_view() {
    let huge = NamedTempFile::new().unwrap();
    crate::test_support::mark_sparse(huge.as_file());
    huge.as_file().set_len(160 << 30).unwrap();
    let mut session = open(huge.path());
    settle(&mut session);
    session.navigate(Navigation::Line(u64::MAX), 4, 20);
    session.navigate(Navigation::Refresh, 8, 32);
    go(&mut session, Navigation::Byte(16 << 30));
    assert_eq!(session.view().unwrap().anchor, 16 << 30);
    drop(session);

    let mut other = NamedTempFile::new().unwrap();
    other.write_all(b"\xef\xbb\xbfa\r\n\nend").unwrap();
    let mut replacement = open(other.path());
    go(&mut replacement, Navigation::Line(3));
    assert_eq!(replacement.view().unwrap().anchor, 4);
    assert_eq!(replacement.view().unwrap().rows[0].text, "end");
    replacement.navigate(Navigation::Line(4), 1, 80);
    settle(&mut replacement);
    assert!(replacement.error().is_some());
    go(&mut replacement, Navigation::Byte(0));
}

#[test]
fn source_replacement_and_unsupported_encoding_are_reported() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample.txt");
    fs::write(&path, b"original").unwrap();
    let mut session = open(&path);
    settle(&mut session);
    fs::rename(&path, dir.path().join("old.txt")).unwrap();
    fs::write(&path, b"replaced").unwrap();
    session.navigate(Navigation::Refresh, 4, 20);
    settle(&mut session);
    assert!(session.error().is_some());
    assert!(session.view().is_none());
    File::create(&path)
        .unwrap()
        .write_all(b"\xff\xfe\0\0A\0\0\0")
        .unwrap();
    let mut unsupported = open(&path);
    settle(&mut unsupported);
    assert!(unsupported.error().unwrap().contains("UTF-32LE"));
}

#[test]
fn long_rows_fill_the_screen_when_the_index_reaches_the_next_break() {
    let mut file = NamedTempFile::new().unwrap();
    let long = vec![b'x'; 3 * 1024 * 1024];
    file.write_all(&long).unwrap();
    file.write_all(b"\r\nsecond\nthird").unwrap();
    let mut session = open(file.path());
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        session.poll();
        assert!(session.error().is_none(), "{:?}", session.error());
        if session.view().is_some_and(|view| view.rows.len() == 3) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "行索引就绪后未补齐长行下方的视口"
        );
        thread::park_timeout(Duration::from_millis(10));
    }
    assert_eq!(session.view().unwrap().rows[2].text, "third");
    go(&mut session, Navigation::Rows(1));
    assert_eq!(session.view().unwrap().rows[0].text, "second");
    go(&mut session, Navigation::Rows(-1));
    assert_eq!(session.view().unwrap().anchor, 0);
}

#[test]
fn resize_keeps_a_navigation_error_until_the_next_user_action() {
    let mut file = NamedTempFile::new().unwrap();
    file.write_all(b"abc").unwrap();
    let mut session = open(file.path());
    settle(&mut session);
    session.navigate(Navigation::Line(100), 10, 100);
    settle(&mut session);
    let error = session.error().unwrap().to_owned();
    session.navigate(Navigation::Refresh, 8, 100);
    settle(&mut session);
    assert_eq!(session.error(), Some(error.as_str()));
    go(&mut session, Navigation::Byte(1));
}

#[test]
fn scrolling_down_inside_a_final_long_row_preserves_its_horizontal_position() {
    let mut file = NamedTempFile::new().unwrap();
    file.write_all(&vec![b'x'; 256 * 1024]).unwrap();
    let mut session = open(file.path());
    go(&mut session, Navigation::Byte(100_000));
    let anchor = session.view().unwrap().anchor;
    go(&mut session, Navigation::Rows(1));
    assert_eq!(session.view().unwrap().anchor, anchor);
}

#[test]
fn vertical_byte_and_line_navigation_keep_the_horizontal_axis_independent() {
    let mut file = NamedTempFile::new().unwrap();
    let long = "abcdefghij".repeat(240);
    write!(file, "{long}\ns\n{long}\n{long}").unwrap();
    let mut session = open(file.path());
    let seek = |s: &mut Session, action| {
        s.navigate(action, 1, 20);
        settle(s);
        assert!(s.error().is_none(), "{:?}", s.error());
    };
    let third = long.len() as u64 + 3;
    seek(&mut session, Navigation::HorizontalTo(37));
    for navigation in [
        Navigation::ScrollToLine(2),
        Navigation::ScrollToByte(third + 800),
        Navigation::ScrollToLine(4),
    ] {
        seek(&mut session, navigation);
        let view = session.view().unwrap();
        assert_eq!((view.horizontal_offset, view.horizontal_max), (37, 2380));
        if view.first_line_number == Some(2) {
            assert!(view.rows[0].text.is_empty());
        } else {
            assert_eq!(view.rows[0].text, long[37..57]);
        }
        if matches!(navigation, Navigation::ScrollToByte(_)) {
            assert_eq!(view.anchor, third);
        }
    }
    seek(&mut session, Navigation::Byte(third + 800));
    assert_eq!(session.view().unwrap().rows[0].start, third + 800);
    assert_eq!(session.view().unwrap().horizontal_offset, 800);
    for invalid in [
        Navigation::ScrollToLine(0),
        Navigation::ScrollToByte(u64::MAX),
    ] {
        session.navigate(invalid, 1, 20);
        settle(&mut session);
        assert!(session.error().is_some());
    }
}

#[test]
fn vertical_seek_in_an_unindexed_giant_line_keeps_column_zero_with_bounded_reads() {
    let file = NamedTempFile::new().unwrap();
    crate::test_support::mark_sparse(file.as_file());
    file.as_file().set_len(200 << 30).unwrap();
    let mut session = open(file.path());
    let target = 160 << 30;
    go(&mut session, Navigation::ScrollToByte(target));
    let view = session.view().unwrap();
    assert_eq!(view.anchor, target);
    assert_eq!(view.horizontal_offset, 0);
    assert!(view.rows[0].start.abs_diff(target) <= 65536);
    assert!(session.viewport_bytes_read() < 1024 * 1024);
    assert!(!session.progress().complete);
}

#[test]
fn horizontal_position_is_shared_by_rows_and_clamps_after_a_resize() {
    let mut file = NamedTempFile::new().unwrap();
    let line = "abcdef".repeat(50);
    write!(file, "x\n{line}\n{line}\nend").unwrap();
    let mut session = open(file.path());
    go(&mut session, Navigation::HorizontalTo(123));
    let view = session.view().unwrap();
    assert_eq!(view.anchor, 0);
    assert_eq!(view.horizontal_offset, 123);
    assert_eq!(view.horizontal_max, 200);
    assert!(view.rows[0].text.is_empty());
    assert_eq!(view.rows[1].text, line[123..223]);
    assert_eq!(view.rows[2].text, view.rows[1].text);
    go(&mut session, Navigation::Rows(1));
    assert_eq!(session.view().unwrap().anchor, 2);
    assert_eq!(session.view().unwrap().horizontal_offset, 123);
    go(&mut session, Navigation::HorizontalTo(u64::MAX));
    assert_eq!(session.view().unwrap().rows[0].text, line[200..]);
    session.navigate(Navigation::Refresh, 10, 350);
    settle(&mut session);
    let view = session.view().unwrap();
    assert_eq!((view.horizontal_offset, view.horizontal_max), (0, 0));
    assert_eq!(view.rows[0].text, line);
}

/// 通过纵条跳到目标字节并验证精确行号能定位回原行，返回首帧绝对行号和最终行号。
fn drag_to_byte_and_verify_line(
    session: &mut Session,
    target: u64,
    timeout: Duration,
) -> (Option<u64>, u64) {
    let dragged = Instant::now();
    go(session, Navigation::ScrollToByte(target));
    let view = session.view().unwrap();
    let shown_after = dragged.elapsed();
    let anchor = view.anchor;
    let is_line_start = !view.rows[0].continues_left;
    let initial = view.first_line_number;
    let estimate = view.estimated_first_line_number;

    let line = loop {
        session.poll();
        assert!(session.error().is_none(), "{:?}", session.error());
        let view = session.view().unwrap();
        assert_eq!(view.anchor, anchor);
        if let Some(line) = view.first_line_number {
            assert_eq!(view.estimated_first_line_number, None);
            break line;
        }
        assert!(dragged.elapsed() < timeout, "索引未在时限内到达目标位置");
        thread::park_timeout(Duration::from_millis(20));
    };
    let exact_after = dragged.elapsed();
    go(session, Navigation::Line(line));
    let line_start = session.view().unwrap().anchor;
    if is_line_start {
        assert_eq!(line_start, anchor);
    } else {
        // 超长行中部的字节导航可以返回局部片段，按行号定位则落到该行的真实起点。
        assert!(line_start <= anchor);
    }
    println!(
        "纵条定位到字节 {target}，首帧耗时 {shown_after:?}（精确 {initial:?}，估算 {estimate:?}），第 {line} 行的精确行号耗时 {exact_after:?}"
    );
    (initial.or(estimate), line)
}

#[test]
fn scrollbar_drag_past_ten_million_lines_delivers_a_number_with_the_first_view() {
    const ROWS: u64 = 10_000_000;
    const ROWS_PER_BATCH: usize = 8192;
    let mut file = NamedTempFile::new().unwrap();
    let batch = b"x\n".repeat(ROWS_PER_BATCH);
    for _ in 0..ROWS / ROWS_PER_BATCH as u64 {
        file.write_all(&batch).unwrap();
    }
    file.write_all(&batch[..(ROWS as usize % ROWS_PER_BATCH) * 2])
        .unwrap();
    file.write_all(b"destination\n").unwrap();
    let mut session = open(file.path());
    settle(&mut session);
    let (first, line) =
        drag_to_byte_and_verify_line(&mut session, ROWS * 2, Duration::from_secs(10));
    assert!(first.is_some(), "纵条远跳返回的第一帧缺少行号");
    assert_eq!(line, ROWS + 1);
    assert_eq!(session.view().unwrap().rows[0].text, "destination");
}

#[test]
#[ignore = "读取环境变量 VAST_SAMPLE_FILE 指定的实际大文件，单独运行"]
fn measure_local_file_navigation() {
    let path = std::env::var_os("VAST_SAMPLE_FILE").expect("请提供 UTF-8 样本文件");
    let started = Instant::now();
    let mut session = open(Path::new(&path));
    settle(&mut session);
    let first = started.elapsed();
    assert!(session.error().is_none(), "{:?}", session.error());
    let length = session.length().unwrap();
    assert!(length >= 100 << 30, "样本应至少为 100 GiB");
    // 每行 512 字节的测试日志在这里跨过一千万行，其他格式由行号反向定位核验。
    drag_to_byte_and_verify_line(&mut session, 5 << 30, Duration::from_secs(180));
    let mut jumps = Vec::new();
    for fraction in [80, 10, 99, 50, 20, 95] {
        let target = (u128::from(length) * fraction / 100) as u64;
        let started = Instant::now();
        go(&mut session, Navigation::Byte(target));
        jumps.push(started.elapsed());
        let row = &session.view().unwrap().rows[0];
        assert!(row.start <= target && target - row.start < 4096);
    }
    assert!(session.viewport_bytes_read() < 4 * 1024 * 1024);
    println!(
        "正文 {length} 字节，内核首屏 {first:?}，六次远跳 {jumps:?}，视口缺页读取 {} 字节",
        session.viewport_bytes_read()
    );
}
