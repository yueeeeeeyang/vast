use std::{
    io::{Seek, SeekFrom, Write},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, Thread},
    time::{Duration, Instant},
};

use tempfile::NamedTempFile;
use vast::{Navigation, SearchOptions, SearchStatus, Session};

const TEST_TIMEOUT: Duration = Duration::from_secs(5);

/// 在独立索引线程首次通知时暂停扫描，测试可确定性地控制索引落后于视口的窗口。
fn pause_initial_index(
    path: &Path,
    on_view: impl Fn() + Send + Sync + 'static,
) -> (Session, Thread) {
    let consumer = thread::current();
    let (started, index_thread) = mpsc::channel();
    let initial = AtomicBool::new(true);
    let session = Session::open(path.to_owned(), move || {
        let worker = thread::current();
        consumer.unpark();
        if worker.name() == Some("vast-index") {
            if initial.swap(false, Ordering::AcqRel) && started.send(worker).is_ok() {
                thread::park_timeout(TEST_TIMEOUT);
            }
        } else {
            on_view();
        }
    })
    .unwrap();
    (
        session,
        index_thread
            .recv_timeout(TEST_TIMEOUT)
            .expect("索引线程没有启动"),
    )
}

fn wait_until(session: &mut Session, condition: impl Fn(&Session) -> bool) {
    let deadline = Instant::now() + TEST_TIMEOUT;
    loop {
        session.poll();
        assert!(session.error().is_none(), "{:?}", session.error());
        if condition(session) {
            return;
        }
        assert!(Instant::now() < deadline, "等待视口或索引进度超时");
        thread::park_timeout(Duration::from_millis(10));
    }
}

#[test]
fn distant_view_receives_its_line_number_without_rebuilding_rows() {
    const DESTINATION: u64 = 8 * 1024 * 1024;
    let mut file = NamedTempFile::new().unwrap();
    file.write_all(b"first\r\n\n").unwrap();
    file.seek(SeekFrom::Start(DESTINATION - 1)).unwrap();
    file.write_all(b"\nthere\n").unwrap();

    let (mut session, scanner) = pause_initial_index(file.path(), || {});
    session.navigate(Navigation::Byte(DESTINATION), 1, 20);
    wait_until(&mut session, |s| !s.is_loading());
    let view = session.view().unwrap();
    assert_eq!(view.anchor, DESTINATION);
    assert_eq!(view.rows[0].text, "there");
    assert_eq!(view.first_line_number, None);
    // 目标只展示一行，仍能用首屏行距给出明确标记的估计值。
    assert!(view.estimated_first_line_number.is_some());
    assert_eq!(session.line_number_digits(), Some(7));
    let text_address = view.rows[0].text.as_ptr();
    scanner.unpark();
    wait_until(&mut session, |s| {
        s.view().unwrap().first_line_number.is_some()
    });
    let view = session.view().unwrap();
    assert_eq!(view.first_line_number, Some(4));
    assert!(view.estimated_first_line_number.is_none());
    assert_eq!(session.line_number_digits(), Some(7));
    assert_eq!(view.rows[0].text.as_ptr(), text_address);
}

#[test]
fn queued_navigation_and_a_busy_reader_do_not_starve_the_index() {
    let mut file = NamedTempFile::new().unwrap();
    file.write_all(b"one\ntwo\n").unwrap();
    file.as_file().set_len(8 << 20).unwrap();
    let (held, blocked) = mpsc::channel();
    let hold = Arc::new(AtomicBool::new(false));
    let worker_hold = hold.clone();
    let (mut session, scanner) = pause_initial_index(file.path(), move || {
        if worker_hold.swap(false, Ordering::AcqRel) && held.send(thread::current()).is_ok() {
            thread::park_timeout(TEST_TIMEOUT);
        }
    });
    hold.store(true, Ordering::Release);
    session.navigate(Navigation::Refresh, 1, 20);
    let reader = blocked
        .recv_timeout(TEST_TIMEOUT)
        .expect("视口线程未处理刷新");
    session.navigate(Navigation::Line(2), 1, 20);
    scanner.unpark();
    // 读线程仍在交付上一次结果，同时队列中有下一次导航。索引必须能独自走到 EOF。
    wait_until(&mut session, |s| s.progress().complete);
    assert_eq!(session.line_count(), Some(3));
    assert!(session.is_loading());
    reader.unpark();
    wait_until(&mut session, |s| !s.is_loading());
    assert_eq!(session.view().unwrap().rows[0].text, "two");
}

#[test]
fn truncating_during_independent_indexing_invalidates_the_idle_view() {
    let file = NamedTempFile::new().unwrap();
    file.as_file().set_len(8 << 20).unwrap();
    let (mut session, scanner) = pause_initial_index(file.path(), || {});
    wait_until(&mut session, |s| !s.is_loading());
    assert!(session.view().is_some());
    file.as_file().set_len(1).unwrap();
    scanner.unpark();
    let deadline = Instant::now() + TEST_TIMEOUT;
    loop {
        session.poll();
        if session.error().is_some() {
            assert!(session.view().is_none());
            assert!(!session.is_loading());
            break;
        }
        assert!(Instant::now() < deadline, "后台索引未上报快照截断");
        thread::park_timeout(Duration::from_millis(10));
    }
}

#[test]
fn old_index_and_query_cannot_invalidate_an_edited_snapshot() {
    let mut file = NamedTempFile::new().unwrap();
    file.write_all(b"old\r\nend").unwrap();
    file.as_file().set_len(2 << 20).unwrap();
    let (mut session, scanner) = pause_initial_index(file.path(), || {});
    wait_until(&mut session, |s| !s.is_loading());
    session
        .start_search("old", 0, SearchOptions::default())
        .unwrap();
    session.replace(0..3, "新\n行").unwrap();
    assert_eq!(session.search_status(), SearchStatus::Idle);
    // 恢复旧索引时磁盘已被截断；视口、搜索和撤销继续读取独立的文本快照。
    file.as_file().set_len(0).unwrap();
    scanner.unpark();
    session
        .start_search("行", 0, SearchOptions::default())
        .unwrap();
    session.navigate(Navigation::Line(2), 1, 8);
    wait_until(&mut session, |s| {
        !s.is_loading() && s.search_counts().total.is_some()
    });
    assert_eq!(session.search_status(), SearchStatus::Found(4..7));
    assert_eq!(session.search_counts().total, Some(1));
    assert_eq!(session.view().unwrap().rows[0].text, "行");
    assert_eq!(session.view().unwrap().first_line_number, Some(2));
    assert_eq!(session.undo().unwrap(), Some(3));
    assert_eq!(session.search_status(), SearchStatus::Idle);
    session.navigate(Navigation::Line(1), 1, 8);
    wait_until(&mut session, |s| !s.is_loading());
    assert_eq!(session.view().unwrap().rows[0].text, "old");
}

#[test]
fn external_change_before_first_edit_preserves_the_clean_session() {
    let mut file = NamedTempFile::new().unwrap();
    file.write_all(b"old").unwrap();
    let mut session = Session::open(file.path().to_owned(), || {}).unwrap();
    wait_until(&mut session, |s| !s.is_loading());
    file.write_all(b" outside").unwrap();
    assert!(session.replace(0..3, "mine").is_err());
    assert!(!session.is_dirty());
    assert_eq!(session.revision(), 0);
    assert_eq!(std::fs::read(file.path()).unwrap(), b"old outside");
}

#[test]
fn a_late_disk_read_error_restarts_the_viewport_on_the_edited_snapshot() {
    const DESTINATION: u64 = 3 << 20;
    let mut file = NamedTempFile::new().unwrap();
    file.write_all(b"first\nold\n").unwrap();
    file.seek(SeekFrom::Start(DESTINATION - 1)).unwrap();
    file.write_all(b"\nlast").unwrap();
    let (held, blocked) = mpsc::channel();
    let hold = Arc::new(AtomicBool::new(false));
    let worker_hold = hold.clone();
    let (mut session, scanner) = pause_initial_index(file.path(), move || {
        if worker_hold.swap(false, Ordering::AcqRel) && held.send(thread::current()).is_ok() {
            thread::park_timeout(TEST_TIMEOUT);
        }
    });
    wait_until(&mut session, |s| !s.is_loading());
    hold.store(true, Ordering::Release);
    session.navigate(Navigation::Byte(DESTINATION), 1, 16);
    let reader = blocked.recv_timeout(TEST_TIMEOUT).unwrap();
    wait_until(&mut session, |s| !s.is_loading());
    assert!(session.view().unwrap().first_line_number.is_none());
    scanner.unpark();
    wait_until(&mut session, |s| s.progress().complete);
    session.replace(6..9, "新").unwrap();
    session.navigate(Navigation::Line(2), 1, 16);
    // 旧读线程恢复时会校验磁盘，给上一帧补充行号。这次失败不能关闭新版本。
    file.as_file().set_len(0).unwrap();
    reader.unpark();
    wait_until(&mut session, |s| !s.is_loading());
    assert_eq!(session.view().unwrap().rows[0].text, "新");
    assert_eq!(session.view().unwrap().first_line_number, Some(2));
    assert!(session.is_dirty());
}

#[test]
fn horizontal_navigation_keeps_the_same_logical_line_number() {
    let mut file = NamedTempFile::new().unwrap();
    write!(file, "a\r\n\n{}\r\n", "界".repeat(200)).unwrap();
    let consumer = thread::current();
    let mut session = Session::open(file.path().to_owned(), move || consumer.unpark()).unwrap();
    for action in [
        Navigation::Line(3),
        Navigation::HorizontalTo(40),
        Navigation::Byte(127),
    ] {
        session.navigate(action, 2, 12);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            session.poll();
            assert!(session.error().is_none(), "{:?}", session.error());
            if !session.is_loading() {
                assert_eq!(session.view().unwrap().first_line_number, Some(3));
                break;
            }
            assert!(Instant::now() < deadline, "等待横向视口超时");
            thread::park_timeout(Duration::from_millis(10));
        }
    }
}
