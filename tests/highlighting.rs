#[path = "support/mod.rs"]
mod test_support;

use std::{
    fs::{self, File},
    io::{Seek, SeekFrom, Write},
    path::Path,
    thread,
    time::{Duration, Instant},
};

use tempfile::tempdir;
use vast::{Navigation, Session, SyntaxKind, SyntaxSpan, TextEncoding};

fn open(path: &Path) -> Session {
    let consumer = thread::current();
    Session::open(path.to_owned(), move || consumer.unpark()).unwrap()
}

fn settle(session: &mut Session) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while session.is_loading() {
        session.poll();
        assert!(Instant::now() < deadline, "正文视口交付超时");
        if session.is_loading() {
            thread::park_timeout(Duration::from_millis(10));
        }
    }
    assert!(session.error().is_none(), "{:?}", session.error());
}

fn assert_colors(session: &mut Session, expected: &[(u64, SyntaxKind)]) {
    settle(session);
    session.request_highlight(4);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let spans = session.highlight_spans();
        if expected.iter().all(|(at, kind)| {
            spans
                .iter()
                .any(|span| span.range.contains(at) && span.kind == *kind)
        }) {
            return;
        }
        assert!(
            session.highlight_error().is_none(),
            "{:?}",
            session.highlight_error()
        );
        assert!(
            Instant::now() < deadline,
            "当前视口未取得期望的词元 {expected:?}"
        );
        thread::park_timeout(Duration::from_millis(10));
    }
}

#[test]
fn file_extensions_and_aliases_select_their_own_syntax() {
    use SyntaxKind::{Comment, Function, Keyword, Literal, Number, Property, String as Str, Type};
    let directory = tempdir().unwrap();
    let cases = [
        (
            &["JsOn", "JSONL", "NdJson", "GeoJSON", "IpYnB"][..],
            "{\"active\":true}\n",
            &[("active", Property), ("true", Literal)][..],
        ),
        (
            &["PY", "PyI", "pYw"],
            "s = \"\"\"\n# still a string\n\"\"\"\npass",
            &[("# still", Str), ("pass", Keyword)],
        ),
        (
            &["Rs"],
            "/* outer\n/* nested */\nstill a comment */\nfn main() {}",
            &[("still", Comment), ("fn", Keyword)],
        ),
        (
            &["PrOpErTiEs"],
            "# 配置\nview.name = 地图",
            &[("配置", Comment), ("view.name", Property), ("地图", Str)],
        ),
        (
            &["sQL"],
            "SeLeCt count(*) FROM maps WHERE active = TRUE",
            &[("SeLeCt", Keyword), ("count", Function), ("TRUE", Literal)],
        ),
        (
            &["XmL"],
            "<地图 unit='米'><!-- 注解 --></地图>",
            &[
                ("地图", Type),
                ("unit", Property),
                ("米", Str),
                ("注解", Comment),
            ],
        ),
        (
            &["LoG"],
            "2026-03-14 12:30:00 [INFO] ready\n[ERROR] interrupted",
            &[("12:30:00", Number), ("INFO", Type), ("ERROR", Literal)],
        ),
        (
            &["Sh"],
            "#!/bin/sh\nif test -n \"$dir\"; then\n  printf '%s' \"$dir\"\nfi",
            &[
                ("#!/bin/sh", Comment),
                ("if", Keyword),
                ("test", Function),
                ("$dir", Property),
                ("'%s'", Str),
            ],
        ),
        (
            &["JsTaCk", "tDuMp", "ThreadDump", "LoG"],
            "\"worker\" #8 daemon prio=5\n   java.lang.Thread.State: BLOCKED\n\tat maps.Route.run(Route.java:27)\n\t- waiting to lock <0x2a> (a maps.Route)",
            &[
                ("worker", Str),
                ("BLOCKED", Literal),
                ("maps.Route", Type),
                ("run", Function),
                ("27", Number),
                ("waiting to lock", Keyword),
                ("0x2a", Number),
            ],
        ),
        (
            &["HtMl"],
            "<h1 class=title>地图 &amp; routes</h1>",
            &[
                ("h1", Type),
                ("class", Property),
                ("title", Str),
                ("&amp;", Literal),
            ],
        ),
        (
            &["Md"],
            "# 地图\n- [路线](map.md) 和 `path`",
            &[("地图", Keyword), ("map.md", Function), ("path", Str)],
        ),
    ];
    for (extensions, source, tokens) in cases {
        let expected = tokens
            .iter()
            .map(|(token, kind)| (source.find(token).unwrap() as u64, *kind))
            .collect::<Vec<_>>();
        for extension in extensions {
            let path = directory.path().join(format!("sample.{extension}"));
            fs::write(&path, source).unwrap();
            let mut session = open(&path);
            assert!(session.supports_highlighting() && session.is_highlight_enabled());
            assert_colors(&mut session, &expected);
        }
    }
}

#[test]
fn jsonc_toggle_restores_exact_source_byte_ranges_in_utf16_and_gb18030() {
    use SyntaxKind::{Comment, Literal, Property, String as Str};
    let directory = tempdir().unwrap();
    let path = directory.path().join("config.JsOnC");
    let source = "{/*注*/\"乗\":\"🌊\",\"x\":true}";
    let utf16: Vec<u8> = std::iter::once(0xfeff)
        .chain(source.encode_utf16())
        .flat_map(u16::to_be_bytes)
        .collect();
    // “乗”的 GB 尾字节是反斜杠；若当作转义符，后面的双引号和成员都会被错误着色。
    let gb = b"{/*\xd7\xa2*/\"\x81\x5c\":\"\x94\x39\xb0\x38\",\"x\":true}";
    for (encoding, bytes, ranges) in [
        (
            TextEncoding::Utf16Be,
            utf16.as_slice(),
            [2..12, 12..18, 20..28, 30..36, 38..46],
        ),
        (
            TextEncoding::Gb18030,
            gb.as_slice(),
            [1..7, 7..11, 12..18, 19..22, 23..27],
        ),
    ] {
        fs::write(&path, bytes).unwrap();
        let mut session = open(&path);
        settle(&mut session);
        assert_eq!(session.file_format().unwrap().encoding, encoding);
        let expected: Vec<_> = ranges
            .into_iter()
            .zip([Comment, Property, Str, Property, Literal])
            .map(|(range, kind)| SyntaxSpan { range, kind })
            .collect();
        let samples: Vec<_> = expected
            .iter()
            .map(|span| (span.range.start, span.kind))
            .collect();
        assert_colors(&mut session, &samples);
        assert_eq!(&*session.highlight_spans(), &expected);
        session.set_highlight_enabled(false);
        session.request_highlight(4);
        assert!(session.supports_highlighting() && !session.is_highlight_enabled());
        assert!(session.highlight_spans().is_empty());
        session.set_highlight_enabled(true);
        assert_colors(&mut session, &samples);
        assert_eq!(&*session.highlight_spans(), &expected);
    }
}

#[test]
fn remote_java_view_recolors_after_edit_undo_and_redo() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("Example.JaVa");
    let mut text = String::from("// 中文标题\r\n");
    text.push_str(&"int padding;\r\n".repeat(22_000));
    let remote = text.len() as u64;
    text.push_str("int value = 42;\r\n*/\r\n");
    let after_close = text.len() as u64;
    text.push_str("return null;\r\n");
    fs::write(&path, format!("\u{feff}{text}")).unwrap();
    let mut session = open(&path);
    assert!(session.is_highlight_enabled());
    session.navigate(Navigation::Byte(remote), 4, 80);
    let original = [
        (remote, SyntaxKind::Type),
        (after_close, SyntaxKind::Keyword),
    ];
    let edited = [
        (remote, SyntaxKind::Comment),
        (after_close, SyntaxKind::Keyword),
    ];
    assert_colors(&mut session, &original);

    session.replace(0..2, "/*").unwrap();
    assert!(session.highlight_spans().is_empty());
    assert_colors(&mut session, &edited);
    assert_eq!(session.undo().unwrap(), Some(2));
    assert!(session.highlight_spans().is_empty());
    assert_colors(&mut session, &original);
    assert_eq!(session.redo().unwrap(), Some(2));
    assert!(session.highlight_spans().is_empty());
    assert_colors(&mut session, &edited);
}

#[test]
fn editing_keeps_only_unchanged_line_colors_in_the_new_view() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("Example.java");
    let text = format!("// 地图\n{}\ncall\n(甲乙)", " ".repeat(400));
    fs::write(&path, &text).unwrap();
    let name = text.find("call").unwrap() as u64;
    let opening = text.find('(').unwrap() as u64;
    let mut session = open(&path);
    session.navigate(Navigation::Byte(0), 4, 80);
    assert_colors(
        &mut session,
        &[(3, SyntaxKind::Comment), (name, SyntaxKind::Function)],
    );

    session.replace(opening..opening + 1, ";").unwrap();
    assert!(session.view().is_none());
    let (previous, colors) = session.view_for_paint().unwrap();
    assert_eq!(previous.rows[3].text, "(甲乙)");
    assert!(colors.iter().any(|span| span.range.contains(&name)));

    // 移除左括号后，前一行的普通名称不能沿用旧函数色。
    settle(&mut session);
    let (current, colors) = session.view_for_paint().unwrap();
    assert_eq!(current.rows[3].text, ";甲乙)");
    assert!(
        colors
            .iter()
            .any(|span| span.range.contains(&3) && span.kind == SyntaxKind::Comment)
    );
    assert!(colors.iter().all(|span| span.range.end <= name));
    session.replace(0..2, "/*").unwrap();
    assert!(session.highlight_spans().is_empty());
    session.set_highlight_enabled(false);
    assert!(session.view_for_paint().unwrap().1.is_empty());
    session.set_highlight_enabled(true);
    assert!(session.view_for_paint().unwrap().1.is_empty());
    settle(&mut session);
    assert!(session.view_for_paint().unwrap().1.is_empty());
}

/// 固定新正文已送到、着色线程仍停在旧版通知的时刻，再交给测试执行后续操作。
fn with_pending_plain_edit(check: impl FnOnce(&mut Session, std::sync::RwLockReadGuard<'_, ()>)) {
    use std::sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    };

    let directory = tempdir().unwrap();
    let path = directory.path().join("Pending.java");
    let original = "// colored\nreturn true;\n// tail";
    fs::write(&path, original).unwrap();
    let gate = Arc::new(RwLock::new(()));
    let pause = gate.read().unwrap();
    let worker_gate = gate.clone();
    let after_edit = Arc::new(AtomicBool::new(false));
    let notify_edit = after_edit.clone();
    let (sent, received) = mpsc::channel();
    let consumer = thread::current();
    let mut session = Session::open(path, move || {
        consumer.unpark();
        match thread::current().name() {
            Some("vast-highlight") => drop(worker_gate.write().unwrap()),
            Some("vast-reader") if notify_edit.swap(false, Ordering::AcqRel) => {
                sent.send(()).unwrap();
            }
            _ => {}
        }
    })
    .unwrap();
    session.navigate(Navigation::Byte(0), 3, 80);
    assert_colors(
        &mut session,
        &[(3, SyntaxKind::Comment), (11, SyntaxKind::Keyword)],
    );
    let original_colors = session.view_for_paint().unwrap().1;
    after_edit.store(true, Ordering::Release);
    session
        .replace(0..original.len() as u64, ";\n+\n-")
        .unwrap();
    received.recv_timeout(Duration::from_secs(5)).unwrap();
    session.poll();
    let (view, colors) = session.view_for_paint().unwrap();
    assert_eq!(view.rows[0].text, "// colored");
    assert_eq!(colors, original_colors);
    assert!(session.is_loading());
    check(&mut session, pause);
}

#[test]
fn an_edit_with_no_colored_tokens_is_delivered_on_completion_or_highlight_disable() {
    for disable in [false, true] {
        with_pending_plain_edit(|session, pause| {
            if disable {
                session.set_highlight_enabled(false);
            } else {
                drop(pause);
                settle(session);
            }
            let (view, colors) = session.view_for_paint().unwrap();
            assert_eq!(view.rows[0].text, ";");
            assert!(colors.is_empty());
            assert!(!session.is_loading());
        });
    }
}

#[test]
fn an_edited_frame_waits_for_the_last_visible_syntax_page() {
    use std::sync::{Arc, Once, RwLock, mpsc};

    let directory = tempdir().unwrap();
    let path = directory.path().join("Pages.java");
    let original = "class Original {}";
    fs::write(&path, original).unwrap();
    let gate = Arc::new(RwLock::new(()));
    let worker_gate = gate.clone();
    let first = Once::new();
    let (published, reports) = mpsc::channel();
    let consumer = thread::current();
    let mut session = Session::open(path, move || {
        consumer.unpark();
        if thread::current().name() == Some("vast-highlight") {
            drop(worker_gate.write().unwrap());
            first.call_once(|| published.send(()).unwrap());
        }
    })
    .unwrap();
    session.navigate(Navigation::Byte(0), 3, 80);
    settle(&mut session);
    session.request_highlight(3);
    reports.recv_timeout(Duration::from_secs(5)).unwrap();
    let original_colors = session.view_for_paint().unwrap().1;
    assert!(
        original_colors
            .iter()
            .any(|s| s.range.contains(&0) && s.kind == SyntaxKind::Keyword)
    );

    // 窄视口内的首、末行分属不同页；注释跨过巨行，最后一页也要变为注释色。
    let edited = format!("/* changed\n{}\nreturn true;", " ".repeat(8192));
    let last = edited.find("return").unwrap() as u64;
    let pause = gate.read().unwrap();
    session.replace(0..original.len() as u64, &edited).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        session.poll();
        let partial = session.highlight_spans();
        if partial
            .iter()
            .any(|s| s.range.contains(&0) && s.kind == SyntaxKind::Comment)
        {
            assert!(partial.iter().all(|s| !s.range.contains(&last)));
            break;
        }
        assert!(Instant::now() < deadline, "未取得首个可见页的配色");
        thread::park_timeout(Duration::from_millis(10));
    }
    session.poll();
    let (shown, colors) = session.view_for_paint().unwrap();
    assert_eq!(shown.rows[0].text, original);
    assert_eq!(colors, original_colors);
    assert!(session.is_loading());

    drop(pause);
    settle(&mut session);
    let (shown, colors) = session.view_for_paint().unwrap();
    assert_eq!(shown.rows[0].text, "/* changed");
    assert_eq!(shown.rows[2].text, "return true;");
    for position in [0, last] {
        assert!(
            colors
                .iter()
                .any(|s| s.range.contains(&position) && s.kind == SyntaxKind::Comment)
        );
    }
}

#[test]
fn navigation_and_undo_supersede_a_view_waiting_for_syntax() {
    for undo in [false, true] {
        with_pending_plain_edit(|session, pause| {
            let expected = if undo {
                assert!(session.undo().unwrap().is_some());
                "// colored"
            } else {
                session.navigate(Navigation::ScrollToLine(3), 1, 80);
                "-"
            };
            drop(pause);
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                session.poll();
                let (view, colors) = session.view_for_paint().unwrap();
                assert_ne!(view.rows[0].text, ";", "已经被取代的编辑不能重新显示");
                if !session.is_loading() {
                    assert_eq!(view.rows[0].text, expected);
                    if undo {
                        assert!(
                            colors
                                .iter()
                                .any(|s| s.range.contains(&3) && s.kind == SyntaxKind::Comment)
                        );
                    } else {
                        assert!(colors.is_empty());
                    }
                    break;
                }
                assert!(Instant::now() < deadline, "最新视口未交付");
                thread::park_timeout(Duration::from_millis(10));
            }
        });
    }
}

#[test]
fn dragging_to_a_cold_log_view_highlights_records_after_a_hundred_gibibytes() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("application.log");
    let remote = (100_u64 << 30) + 241;
    let mut file = File::create(&path).unwrap();
    crate::test_support::mark_sparse(&file);
    file.write_all(b"INFO start\n").unwrap();
    file.seek(SeekFrom::Start(remote - 1)).unwrap();
    let records = "WARN near end\r\n   java.lang.Thread.State: BLOCKED\n";
    file.write_all(b"\n").unwrap();
    file.write_all(records.as_bytes()).unwrap();
    drop(file);
    let mut session = open(&path);
    assert_colors(&mut session, &[(0, SyntaxKind::Type)]);
    session.navigate(Navigation::ScrollToByte(remote / 2), 4, 80);
    settle(&mut session);
    session.request_highlight(4);
    session.navigate(Navigation::ScrollToByte(remote + 2), 4, 80);
    assert_colors(
        &mut session,
        &[
            (remote, SyntaxKind::Function),
            (
                remote + records.find("java.lang").unwrap() as u64,
                SyntaxKind::Keyword,
            ),
            (
                remote + records.find("BLOCKED").unwrap() as u64,
                SyntaxKind::Literal,
            ),
        ],
    );
    assert!(
        session
            .highlight_spans()
            .iter()
            .all(|span| span.range.start >= remote)
    );
}

#[test]
fn cold_jump_supplies_text_and_can_cancel_or_switch_documents() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("Large.java");
    let remote = 100_u64 << 30;
    let mut file = File::create(&path).unwrap();
    crate::test_support::mark_sparse(&file);
    file.write_all(b"class Near {}\n/*\n").unwrap();
    file.seek(SeekFrom::Start(remote - 1)).unwrap();
    file.write_all(b"\nclass InsideComment {}\n").unwrap();
    drop(file);
    let mut session = open(&path);
    assert_colors(&mut session, &[(0, SyntaxKind::Keyword)]);
    session.navigate(Navigation::Byte(remote), 4, 80);
    settle(&mut session);
    assert_eq!(
        session.view().unwrap().rows[0].text,
        "class InsideComment {}"
    );
    session.request_highlight(4);
    assert!(session.highlight_spans().is_empty());
    session.set_highlight_enabled(false);
    session.request_highlight(4);
    assert!(session.highlight_spans().is_empty());
    assert!(!session.is_editable());
    session.set_highlight_enabled(true);
    session.navigate(Navigation::Byte(0), 4, 80);
    assert_colors(&mut session, &[(0, SyntaxKind::Keyword)]);
    drop(session);

    let plain = directory.path().join("Large.txt");
    fs::write(&plain, "class Near {}").unwrap();
    let mut session = open(&plain);
    settle(&mut session);
    assert!(!session.supports_highlighting());
    session.set_highlight_enabled(true);
    session.request_highlight(4);
    assert!(!session.is_highlight_enabled());
    assert!(session.highlight_spans().is_empty());
}
