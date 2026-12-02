#[path = "support/mod.rs"]
mod test_support;

use std::{
    fs,
    io::{ErrorKind, Seek, SeekFrom, Write},
    path::Path,
    thread,
    time::{Duration, Instant},
};

use tempfile::NamedTempFile;
use vast::{Navigation, SearchCounts, SearchOptions, SearchStatus, Session, TextEncoding};

const TIMEOUT: Duration = Duration::from_secs(10);

fn wait_until(session: &mut Session, timeout: Duration, ready: impl Fn(&Session) -> bool) {
    let deadline = Instant::now() + timeout;
    loop {
        session.poll();
        if ready(session) {
            return;
        }
        assert!(Instant::now() < deadline, "等待会话超时");
        thread::park_timeout(Duration::from_millis(10));
    }
}

fn open(path: &Path) -> Session {
    open_as(path, None)
}

fn open_as(path: &Path, encoding: Option<TextEncoding>) -> Session {
    let consumer = thread::current();
    let mut session =
        Session::open_with_encoding(path.to_owned(), encoding, move || consumer.unpark()).unwrap();
    wait_until(&mut session, TIMEOUT, |s| !s.is_loading());
    assert!(session.error().is_none(), "{:?}", session.error());
    session
}

fn result(session: &mut Session, timeout: Duration) -> SearchStatus {
    wait_until(session, timeout, |s| {
        !matches!(s.search_status(), SearchStatus::Running { .. })
    });
    session.search_status()
}

/// 等待整个文件的计数，并确认序号与当前命中来自同一次查找。
fn counts(session: &mut Session) -> SearchCounts {
    wait_until(session, TIMEOUT, |s| {
        if let SearchStatus::Failed(message) = s.search_status() {
            panic!("统计失败（{message}）");
        }
        s.search_counts().total.is_some()
            && (!matches!(s.search_status(), SearchStatus::Found(_))
                || s.search_counts().current.is_some())
    });
    session.search_counts()
}

#[test]
fn switching_flags_recounts_global_occurrences_and_preserves_byte_ranges() {
    let mut file = NamedTempFile::new().unwrap();
    file.write_all("\u{feff}É2 é2 É3 e2 .".as_bytes()).unwrap();
    let mut session = open(file.path());
    let sensitive = SearchOptions::default();
    let insensitive = SearchOptions {
        case_sensitive: false,
        ..sensitive
    };
    let pattern = SearchOptions {
        regex: true,
        ..insensitive
    };
    for (query, start, options, hit, ordinal, total) in [
        ("É2", 0, sensitive, 0..3, 1, 1),
        ("É2", 1, insensitive, 4..7, 2, 2),
        ("é[23]", 7, pattern, 8..11, 3, 3),
        ("é[23]", 0, pattern, 0..3, 1, 3),
        (".", 0, insensitive, 15..16, 1, 1),
    ] {
        session.start_search(query, start, options).unwrap();
        assert_eq!(result(&mut session, TIMEOUT), SearchStatus::Found(hit));
        assert_eq!(
            counts(&mut session),
            SearchCounts {
                current: Some(ordinal),
                total: Some(total)
            }
        );
    }
    session.start_search("é[23]", 0, insensitive).unwrap();
    assert_eq!(result(&mut session, TIMEOUT), SearchStatus::NotFound);
    assert_eq!(counts(&mut session).total, Some(0));
    session.cancel_search();
    assert_eq!(session.search_counts(), SearchCounts::default());
}

#[test]
fn seeking_inside_matches_uses_the_same_global_order_as_the_total() {
    let mut file = NamedTempFile::new().unwrap();
    file.write_all(b"ababa aaaaa").unwrap();
    let mut session = open(file.path());
    session
        .start_search("aba", 2, SearchOptions::default())
        .unwrap();
    assert_eq!(result(&mut session, TIMEOUT), SearchStatus::NotFound);
    assert_eq!(counts(&mut session).total, Some(1));
    let regex = SearchOptions {
        regex: true,
        ..SearchOptions::default()
    };
    session.start_search("a+", 7, regex).unwrap();
    assert_eq!(result(&mut session, TIMEOUT), SearchStatus::NotFound);
    assert_eq!(counts(&mut session).total, Some(4));
    session.start_search("a+", 6, regex).unwrap();
    assert_eq!(result(&mut session, TIMEOUT), SearchStatus::Found(6..11));
    assert_eq!(counts(&mut session).current, Some(4));
}

#[test]
fn zero_width_matches_advance_across_utf8_and_stop_at_end_of_document() {
    let mut file = NamedTempFile::new().unwrap();
    file.write_all("文\r\nx\n".as_bytes()).unwrap();
    let mut session = open(file.path());
    let regex = SearchOptions {
        regex: true,
        ..SearchOptions::default()
    };
    let mut start = 0;
    for (index, position) in [0, 5, 7].into_iter().enumerate() {
        session.start_search("^", start, regex).unwrap();
        assert_eq!(
            result(&mut session, TIMEOUT),
            SearchStatus::Found(position..position)
        );
        assert_eq!(
            counts(&mut session),
            SearchCounts {
                current: Some(index as u64 + 1),
                total: Some(3)
            }
        );
        start = position;
    }
    session.start_search("^", start, regex).unwrap();
    assert_eq!(result(&mut session, TIMEOUT), SearchStatus::NotFound);
    assert_eq!(counts(&mut session).total, Some(3));
    session.start_search("^", 0, regex).unwrap();
    assert_eq!(result(&mut session, TIMEOUT), SearchStatus::Found(0..0));
    assert_eq!(counts(&mut session).current, Some(1));
}

#[test]
fn high_frequency_counts_survive_navigation_and_are_cleared_on_a_new_query() {
    const RECORDS: usize = 300_000;
    let mut file = NamedTempFile::new().unwrap();
    file.write_all(&b"ID\n".repeat(RECORDS)).unwrap();
    let mut session = open(file.path());
    let literal = SearchOptions::default();
    let start = 3 * (RECORDS as u64 - 2);
    session.start_search("ID", start, literal).unwrap();
    assert_eq!(
        result(&mut session, TIMEOUT),
        SearchStatus::Found(start..start + 2)
    );
    assert_eq!(
        counts(&mut session),
        SearchCounts {
            current: Some(RECORDS as u64 - 1),
            total: Some(RECORDS as u64)
        }
    );
    session.start_search("ID", start + 2, literal).unwrap();
    assert_eq!(
        result(&mut session, TIMEOUT),
        SearchStatus::Found(start + 3..start + 5)
    );
    assert_eq!(counts(&mut session).current, Some(RECORDS as u64));
    session.start_search("id", 0, literal).unwrap();
    assert_eq!(result(&mut session, TIMEOUT), SearchStatus::NotFound);
    assert_eq!(counts(&mut session).total, Some(0));
}

#[test]
fn counting_and_navigation_agree_on_greedy_and_lazy_multiblock_matches() {
    let mut file = NamedTempFile::new().unwrap();
    let beginning = "开头BEGIN\n";
    let part = "中".repeat(410_000);
    let middle = "END\nBEGIN";
    write!(file, "{beginning}{part}{middle}{part}END").unwrap();
    let mut session = open(file.path());
    let regex = SearchOptions {
        regex: true,
        ..SearchOptions::default()
    };
    let start = "开头".len() as u64;
    let first_end = (beginning.len() + part.len() + 3) as u64;
    let end = session.length().unwrap();
    for (query, matched_end, total) in [
        ("(?s)BEGIN.*END", end, 1),
        ("(?s)BEGIN.*?END", first_end, 2),
    ] {
        session.start_search(query, 0, regex).unwrap();
        assert_eq!(
            result(&mut session, TIMEOUT),
            SearchStatus::Found(start..matched_end)
        );
        assert_eq!(
            counts(&mut session),
            SearchCounts {
                current: Some(1),
                total: Some(total)
            }
        );
    }
    session
        .start_search("(?s)BEGIN.*?END", first_end, regex)
        .unwrap();
    assert_eq!(
        result(&mut session, TIMEOUT),
        SearchStatus::Found(first_end + 1..end)
    );
    assert_eq!(counts(&mut session).current, Some(2));
}

#[test]
fn navigating_and_replacing_a_running_query_use_independent_workers() {
    const OFFSET: u64 = 160 << 30;
    let mut file = NamedTempFile::new().unwrap();
    crate::test_support::mark_sparse(file.as_file());
    file.as_file().set_len(OFFSET + 1024).unwrap();
    file.seek(SeekFrom::Start(OFFSET - 1)).unwrap();
    file.write_all("\n远端命中\n".as_bytes()).unwrap();
    let mut session = open(file.path());

    session
        .start_search("旧查询", 0, SearchOptions::default())
        .unwrap();
    session.navigate(Navigation::Byte(OFFSET), 3, 30);
    wait_until(&mut session, TIMEOUT, |s| !s.is_loading());
    assert_eq!(session.view().unwrap().rows[0].text, "远端命中");
    assert!(matches!(
        session.search_status(),
        SearchStatus::Running { .. }
    ));

    session
        .start_search("命中", OFFSET, SearchOptions::default())
        .unwrap();
    let start = OFFSET + "远端".len() as u64;
    assert_eq!(
        result(&mut session, TIMEOUT),
        SearchStatus::Found(start..start + 6)
    );
    session
        .start_search("旧查询", 0, SearchOptions::default())
        .unwrap();
    session.cancel_search();
    assert_eq!(session.search_status(), SearchStatus::Idle);
    drop(session);

    let mut other = NamedTempFile::new().unwrap();
    other.write_all(b"abc").unwrap();
    let mut replacement = open(other.path());
    assert_eq!(replacement.search_status(), SearchStatus::Idle);
    replacement
        .start_search("命中", 0, SearchOptions::default())
        .unwrap();
    assert_eq!(result(&mut replacement, TIMEOUT), SearchStatus::NotFound);
}

#[test]
fn far_search_hit_is_centered_and_visible_before_the_line_index_reaches_it() {
    const BASE: u64 = 160 << 30;
    let mut file = NamedTempFile::new().unwrap();
    crate::test_support::mark_sparse(file.as_file());
    file.as_file().set_len(200 << 30).unwrap();
    file.seek(SeekFrom::Start(BASE - 1)).unwrap();
    file.write_all(b"\n").unwrap();
    for index in 0..61 {
        if index == 30 {
            writeln!(file, "{}中文标记", "x".repeat(300)).unwrap();
        } else {
            writeln!(file, "record {index}").unwrap();
        }
    }
    let mut session = open(file.path());
    session
        .start_search("中文标记", BASE, SearchOptions::default())
        .unwrap();
    let SearchStatus::Found(hit) = result(&mut session, TIMEOUT) else {
        panic!("未能定位远处的测试记录");
    };
    session.navigate(Navigation::CenterByte(hit.start), 22, 36);
    wait_until(&mut session, TIMEOUT, |s| !s.is_loading());
    assert!(session.error().is_none(), "{:?}", session.error());
    let view = session.view().unwrap();
    let row = view
        .rows
        .iter()
        .position(|row| row.text.contains("中文标记"))
        .expect("居中后仍应显示长行深处的全部命中文字");
    assert!(row.abs_diff(10) <= 1, "命中出现在视口第 {} 行", row + 1);
    assert!(session.progress().scanned < BASE);
    assert!(session.viewport_bytes_read() < 4 * 1024 * 1024);
}

#[test]
fn invalid_request_and_source_replacement_do_not_reuse_a_previous_match() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("document.txt");
    fs::write(&path, "\u{feff}一一\r\n").unwrap();
    let mut session = open(&path);
    let oversized = "🌊".repeat(vast::MAX_QUERY_BYTES / "🌊".len()) + "x";
    assert_eq!(oversized.len(), vast::MAX_QUERY_BYTES + 1);
    for invalid in ["", oversized.as_str()] {
        session
            .start_search("一", 3, SearchOptions::default())
            .unwrap();
        assert_eq!(result(&mut session, TIMEOUT), SearchStatus::Found(3..6));
        assert_eq!(
            session
                .start_search(invalid, 0, SearchOptions::default())
                .unwrap_err()
                .kind(),
            ErrorKind::InvalidInput
        );
        assert_eq!(session.search_status(), SearchStatus::Idle);
        assert_eq!(session.search_counts(), SearchCounts::default());
    }

    fs::rename(&path, dir.path().join("original.txt")).unwrap();
    fs::write(&path, "一").unwrap();
    session
        .start_search("一", 0, SearchOptions::default())
        .unwrap();
    assert!(
        matches!(result(&mut session, TIMEOUT), SearchStatus::Failed(message) if !message.is_empty())
    );
}

#[test]
fn failed_open_reports_its_cause_when_a_search_is_requested() {
    let mut file = NamedTempFile::new().unwrap();
    file.write_all(b"\0\0\xfe\xff\0\0\0A").unwrap();
    let consumer = thread::current();
    let mut session = Session::open(file.path().to_owned(), move || consumer.unpark()).unwrap();
    wait_until(&mut session, TIMEOUT, |s| !s.is_loading());
    let error = session
        .start_search("A", 0, SearchOptions::default())
        .unwrap_err();
    assert!(error.to_string().contains("UTF-32BE"));
    assert_eq!(
        session.search_status(),
        SearchStatus::Failed(error.to_string())
    );
}

#[test]
#[ignore = "手动使用 100 GiB 定长日志测量发布构建"]
fn measure_log_search() {
    let path = std::env::var_os("VAST_SAMPLE_FILE").expect("请指定 100 GiB 定长测试日志");
    let mut session = open(Path::new(&path));
    let length = session.length().unwrap();
    assert_eq!(length, 100 << 30);
    let timeout = Duration::from_secs(600);
    let absent = "无匹配的搜索验收标记";
    session
        .start_search(absent, 0, SearchOptions::default())
        .unwrap();
    wait_until(
        &mut session,
        TIMEOUT,
        |s| matches!(s.search_status(), SearchStatus::Running { scanned, .. } if scanned > 0),
    );
    let moving = Instant::now();
    let offset = 80 << 30;
    session.navigate(Navigation::Byte(offset), 36, 100);
    wait_until(&mut session, TIMEOUT, |s| !s.is_loading());
    assert_eq!(session.view().unwrap().anchor, offset);
    assert!(matches!(
        session.search_status(),
        SearchStatus::Running { .. }
    ));
    let navigation_time = moving.elapsed();
    session.cancel_search();
    assert_eq!(session.search_status(), SearchStatus::Idle);

    // 固定样本每行 512 字节，最后一条记录的区段和区内序号在全文件中唯一。
    let needle = "区段 25599  区内记录 8192";
    let near_end = Instant::now();
    session
        .start_search(needle, length - (128 << 20), SearchOptions::default())
        .unwrap();
    let position = length - 512 + "02:16:31  INFO  ".len() as u64;
    assert_eq!(
        result(&mut session, timeout),
        SearchStatus::Found(position..position + needle.len() as u64)
    );
    let near_end_time = near_end.elapsed();
    let scan = Instant::now();
    session
        .start_search(absent, 0, SearchOptions::default())
        .unwrap();
    assert_eq!(result(&mut session, timeout), SearchStatus::NotFound);
    println!(
        "后台搜索期间跳至 80 GiB 耗时 {navigation_time:?}，在末尾 128 MiB 查找最后一条记录耗时 {near_end_time:?}，100 GiB 无匹配全扫耗时 {:?}",
        scan.elapsed()
    );
}

#[test]
#[ignore = "手动统计 100 GiB 定长日志中的正则命中"]
fn measure_regex_counts_in_full_log() {
    let path = std::env::var_os("VAST_SAMPLE_FILE").expect("请指定 100 GiB 定长测试日志");
    let mut session = open(Path::new(&path));
    let length = session.length().unwrap();
    assert_eq!(length, 100 << 30);
    let regex = SearchOptions {
        regex: true,
        ..SearchOptions::default()
    };
    // 每个 4 MiB 区段有 8192 条记录，最后两条匹配；全局序号可独立推导。
    let query = "区内记录 819[12]";
    let expected = (length >> 22) * 2;
    let started = Instant::now();
    session.start_search(query, 0, regex).unwrap();
    let first = match result(&mut session, TIMEOUT) {
        SearchStatus::Found(hit) => hit,
        status => panic!("首个命中缺失（{status:?}）"),
    };
    assert_eq!(first.start / 512, 8190);
    let first_elapsed = started.elapsed();
    session.start_search(query, first.end, regex).unwrap();
    assert!(
        matches!(result(&mut session, TIMEOUT), SearchStatus::Found(hit) if hit.start / 512 == 8191)
    );
    wait_until(&mut session, Duration::from_secs(600), |s| {
        assert!(!matches!(s.search_status(), SearchStatus::Failed(_)));
        s.search_counts().total.is_some()
    });
    assert_eq!(
        counts(&mut session),
        SearchCounts {
            current: Some(2),
            total: Some(expected)
        }
    );
    let counted = started.elapsed();
    let seeking = Instant::now();
    session.start_search(query, length - 512, regex).unwrap();
    assert!(
        matches!(result(&mut session, TIMEOUT), SearchStatus::Found(hit) if hit.start / 512 == length / 512 - 1)
    );
    assert_eq!(
        counts(&mut session),
        SearchCounts {
            current: Some(expected),
            total: Some(expected)
        }
    );
    println!(
        "首个正则命中耗时 {first_elapsed:?}，统计 {expected} 处共耗时 {counted:?}，定位最后一处耗时 {:?}",
        seeking.elapsed()
    );
}

/// 单次仅准备一份 256 MiB 稠密样本。记录中含代理对和多字节中文，可独立推导全局序号与命中范围。
#[test]
#[ignore = "发布构建测量稠密 UTF-16LE/BE 搜索，各临时写入 256 MiB"]
fn measure_dense_utf16_search() {
    let records = 1_u64 << 20;
    let regex = SearchOptions {
        regex: true,
        case_sensitive: false,
    };
    for little in [true, false] {
        let mut file = NamedTempFile::new().unwrap();
        file.write_all(if little { &[0xff, 0xfe] } else { &[0xfe, 0xff] })
            .unwrap();
        let mut block = Vec::new();
        for i in 0..1024 {
            let mut line = if i == 1023 { "ERROR" } else { "INFO " }.to_owned();
            line.push_str(" 记录😀 search navigation 本地文件 ");
            line.push_str(&"a".repeat(127 - line.encode_utf16().count()));
            line.push('\n');
            block.extend(line.encode_utf16().flat_map(|word| {
                if little {
                    word.to_le_bytes()
                } else {
                    word.to_be_bytes()
                }
            }));
        }
        assert_eq!(block.len(), 256 * 1024);
        for _ in 0..records / 1024 {
            file.write_all(&block).unwrap();
        }
        file.as_file().sync_all().unwrap();
        let mut session = open(file.path());
        let length = records * 256;
        assert_eq!(session.length(), Some(length));
        let start = Instant::now();
        session
            .start_search("不存在的词元", 0, SearchOptions::default())
            .unwrap();
        assert_eq!(result(&mut session, TIMEOUT), SearchStatus::NotFound);
        assert_eq!(counts(&mut session).total, Some(0));
        let literal_scan = start.elapsed();
        let start = Instant::now();
        session
            .start_search("^error 记录😀", length - (64 << 10), regex)
            .unwrap();
        let last = length - 256;
        assert_eq!(
            result(&mut session, TIMEOUT),
            SearchStatus::Found(last..last + 20)
        );
        let nearby = start.elapsed();
        assert_eq!(
            counts(&mut session),
            SearchCounts {
                current: Some(1024),
                total: Some(1024)
            }
        );
        println!(
            "256 MiB UTF-16{}，字面量全扫 {literal_scan:?}，正则远端首个命中 {nearby:?}，正则全量计数 {:?}",
            if little { "LE" } else { "BE" },
            start.elapsed()
        );
    }
}

#[test]
fn gb_search_counts_aliases_and_excludes_multibyte_trails_after_a_far_jump() {
    let mut file = NamedTempFile::new().unwrap();
    file.write_all(b"\x80 0\n").unwrap();
    let last = 71_u64 << 20;
    file.seek(SeekFrom::Start(last)).unwrap();
    file.write_all(b"\x81\x41\xa2\xe3 A").unwrap();
    for encoding in [TextEncoding::Gbk, TextEncoding::Gb18030] {
        let mut session = open_as(file.path(), Some(encoding));
        for (query, offset, expected, rank, total, options) in [
            (
                "€",
                last + 1,
                last + 2..last + 4,
                2,
                2,
                SearchOptions::default(),
            ),
            (
                "A",
                last + 1,
                last + 5..last + 6,
                1,
                1,
                SearchOptions::default(),
            ),
            (
                "€|0",
                last,
                last + 2..last + 4,
                3,
                3,
                SearchOptions {
                    regex: true,
                    case_sensitive: true,
                },
            ),
        ] {
            session.start_search(query, offset, options).unwrap();
            assert_eq!(result(&mut session, TIMEOUT), SearchStatus::Found(expected));
            assert_eq!(
                counts(&mut session),
                SearchCounts {
                    current: Some(rank),
                    total: Some(total)
                }
            );
        }
        session
            .start_search("💩", last, SearchOptions::default())
            .unwrap();
        assert_eq!(result(&mut session, TIMEOUT), SearchStatus::NotFound);
    }
}

/// 固定 256 字节的中英混排列，GB18030 另外写入四字节补充字符，按原字节核对近尾命中。
#[test]
#[ignore = "发布构建测量 GBK/GB18030 的稠密搜索，每种编码写满 256 MiB"]
fn measure_dense_gb_search() {
    let length = 256u64 << 20;
    for encoding in [TextEncoding::Gbk, TextEncoding::Gb18030] {
        let mut file = NamedTempFile::new().unwrap();
        let mut block = Vec::new();
        for row in 0..1024 {
            let start = block.len();
            block.extend_from_slice(if row == 1023 { b"ERROR " } else { b"INFO  " });
            block.extend_from_slice(b"\xbc\xc7\xc2\xbc");
            if encoding == TextEncoding::Gb18030 {
                block.extend_from_slice(b"\x94\x39\xda\x33");
            }
            block.extend_from_slice(b" search navigation \xb1\xbe\xb5\xd8\xce\xc4\xbc\xfe ");
            block.resize(start + 255, b'a');
            block.push(b'\n');
        }
        for _ in 0..1024 {
            file.write_all(&block).unwrap();
        }
        file.as_file().sync_all().unwrap();
        let mut session = open_as(file.path(), Some(encoding));
        assert_eq!(session.length(), Some(length));
        let first = Instant::now();
        session
            .start_search("不存在的词元", 0, SearchOptions::default())
            .unwrap();
        assert_eq!(result(&mut session, TIMEOUT), SearchStatus::NotFound);
        assert_eq!(counts(&mut session).total, Some(0));
        let full = first.elapsed();
        let first = Instant::now();
        session
            .start_search(
                "^error 记录",
                length - (64 << 10),
                SearchOptions {
                    regex: true,
                    case_sensitive: false,
                },
            )
            .unwrap();
        let hit = length - 256;
        assert_eq!(
            result(&mut session, TIMEOUT),
            SearchStatus::Found(hit..hit + 10)
        );
        let seek = first.elapsed();
        assert_eq!(
            counts(&mut session),
            SearchCounts {
                current: Some(1024),
                total: Some(1024)
            }
        );
        println!(
            "256 MiB {encoding:?}，无匹配中文全文查找 {full:?}，近尾首个正则命中 {seek:?}，正则全量计数 {:?}",
            first.elapsed()
        );
    }
}
