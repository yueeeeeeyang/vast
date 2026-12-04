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
            &["c", "C"][..],
            "#include <stdint.h>\nint read_flag(void) { /* 说明 */ return 'x' + 0x2Au; }",
            &[
                ("include", Keyword),
                ("stdint.h", Str),
                ("int read", Type),
                ("read_flag", Function),
                ("说明", Comment),
                ("return", Keyword),
                ("'x'", Str),
                ("0x2A", Number),
            ][..],
        ),
        (
            &["h", "H"],
            "#pragma once\nstruct Entry;\ntemplate<class T> void use(T *p = nullptr);\n@interface View : NSObject @end",
            &[
                ("pragma", Keyword),
                ("struct", Keyword),
                ("template", Keyword),
                ("void", Type),
                ("nullptr", Literal),
                ("@interface", Keyword),
            ],
        ),
        (
            &["m", "M"],
            "#import <Foundation/Foundation.h>\n@implementation Panel\n- (NSString *)name { return @\"// 标题\"; }\n@end",
            &[
                ("import", Keyword),
                ("Foundation.h", Str),
                ("@implementation", Keyword),
                ("NSString", Type),
                ("// 标题", Str),
                ("@end", Keyword),
            ],
        ),
        (
            &["cpp", "CpP"],
            "namespace demo {\nconstexpr auto name = R\"id(// raw /* text */)id\";\nint main() { return 0; } }",
            &[
                ("namespace", Keyword),
                ("constexpr", Keyword),
                ("// raw", Str),
                ("/* text", Str),
                ("main", Function),
                ("return", Keyword),
            ],
        ),
        (
            &["JsOn", "JSONL", "NdJson", "GeoJSON", "IpYnB"],
            "{\"active\":true}\n",
            &[("active", Property), ("true", Literal)],
        ),
        (
            &["PY", "PyI", "pYw"],
            "s = \"\"\"\n# still a string\n\"\"\"\npass",
            &[("# still", Str), ("pass", Keyword)],
        ),
        (
            &["ToMl"],
            "[package]\nname = \"区域\"\nenabled = true # 开关",
            &[
                ("package", Type),
                ("name", Property),
                ("区域", Str),
                ("true", Literal),
                ("开关", Comment),
            ],
        ),
        (
            &["jS"],
            "export function greet() { return \"你好\"; }",
            &[("export", Keyword), ("greet", Function), ("你好", Str)],
        ),
        (
            &["CsS"],
            "button { margin: 12px; /* 间距 */ }",
            &[
                ("button", Type),
                ("margin", Property),
                ("12", Number),
                ("间距", Comment),
            ],
        ),
        (
            &["TsX"],
            "const view = <Panel title=\"标题\" />;",
            &[
                ("const", Keyword),
                ("Panel", Type),
                ("title", Property),
                ("标题", Str),
            ],
        ),
        (
            &["Go"],
            "package main\nfunc run() { println(\"你好\") }",
            &[("package", Keyword), ("run", Function), ("你好", Str)],
        ),
        (
            &["tS"],
            "interface Point { x: number }",
            &[("interface", Keyword), ("number", Type)],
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
fn cpp_raw_delimiter_survives_utf16_page_boundaries_and_edits() {
    use SyntaxKind::{Keyword, Number, String as Str};
    let directory = tempdir().unwrap();
    let path = directory.path().join("raw.cpp");
    let mut source = String::from("int main() { const char *text = R\"tag(\r\n");
    let opening = source.find("tag").unwrap() as u64 * 2;
    let sample = "\r\n/* 🌊 )other\" // */\r\n";
    // 让结束标记的 “)t” 落在 256 KiB 检查点前，其余字符落在下一块。
    let padding = (256 * 1024 / 2) - source.len() - sample.encode_utf16().count() - 2;
    source.push_str(&" ".repeat(padding));
    source.push_str(sample);
    source.push_str(")tag\";\r\nreturn 7; }\r\n");
    let offset = |needle| {
        (source[..source.find(needle).unwrap()]
            .encode_utf16()
            .count()
            * 2) as u64
    };
    let inside = offset("🌊");
    let ending = offset(")tag") + 8;
    let after = offset("return");
    let seven = offset("7");
    fs::write(
        &path,
        std::iter::once(0xfeff)
            .chain(source.encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>(),
    )
    .unwrap();
    let mut session = open(&path);
    session.navigate(Navigation::Byte(inside), 4, 80);
    let original = [
        (inside, Str),
        (ending, Str),
        (after, Keyword),
        (seven, Number),
    ];
    assert_colors(&mut session, &original);
    assert_eq!(
        session.file_format().unwrap().encoding,
        TextEncoding::Utf16Le
    );

    // 修改开头后，远处的旧结束标记成为字符串正文；撤销时应恢复原来的关键字颜色。
    session.replace(opening..opening + 6, "alt").unwrap();
    assert_colors(&mut session, &[(inside, Str), (after, Str), (seven, Str)]);
    assert_eq!(session.undo().unwrap(), Some(opening + 6));
    assert_colors(&mut session, &original);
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

#[test]
fn selectable_language_names_are_in_english() {
    use vast::SyntaxLanguage;

    assert_eq!(SyntaxLanguage::CHeader.name(), "C Header");
    assert_eq!(SyntaxLanguage::Log.name(), "Log");
    assert_eq!(SyntaxLanguage::ThreadDump.name(), "JVM Thread Dump");
    for language in SyntaxLanguage::all() {
        assert!(language.name().is_ascii(), "{language:?}");
    }
}

#[test]
fn manual_language_keeps_its_lexer_during_detection_edits_and_save_as() {
    use vast::{LanguageMode, SaveTask, SyntaxLanguage};

    let dir = tempdir().unwrap();
    let path = dir.path().join("trace.txt");
    let sample = "Full thread dump OpenJDK 64-Bit Server VM (mixed mode):\nfn main() {}";
    fs::write(&path, sample).unwrap();
    let mut session = open(&path);
    let mode = LanguageMode::Manual(SyntaxLanguage::Rust);
    session.set_language_mode(mode);
    let keyword = sample.find("fn main").unwrap() as u64;
    assert_colors(&mut session, &[(keyword, SyntaxKind::Keyword)]);
    assert_eq!(session.highlight_language(), Some(SyntaxLanguage::Rust));
    assert_eq!(session.line_comment_prefix(), Some("//"));

    session.set_language_mode(LanguageMode::Auto);
    assert_eq!(
        session.highlight_language(),
        Some(SyntaxLanguage::ThreadDump)
    );
    assert!(session.highlight_spans().is_empty());
    session.set_language_mode(mode);
    session.replace(keyword..keyword + 2, "pub fn").unwrap();
    assert_colors(&mut session, &[(keyword, SyntaxKind::Keyword)]);
    let save = SaveTask::start_as(&session, dir.path().join("code.py"), || {}).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(result) = save.poll(&mut session) {
            result.unwrap();
            break;
        }
        assert!(Instant::now() < deadline, "等待另存超时");
        thread::yield_now();
    }
    assert_eq!(session.language_mode(), mode);
    session.set_language_mode(LanguageMode::PlainText);
    assert!(!session.is_highlight_enabled());
    assert_eq!(session.line_comment_prefix(), None);
    session.set_language_mode(LanguageMode::Auto);
    assert_eq!(session.highlight_language(), Some(SyntaxLanguage::Python));
    assert_eq!(session.line_comment_prefix(), Some("#"));
}

#[test]
fn choosing_a_language_on_an_unreadable_file_preserves_the_read_error() {
    use vast::{LanguageMode, SyntaxLanguage};
    let directory = tempdir().unwrap();
    let mut session = open(&directory.path().join("missing.py"));
    let deadline = Instant::now() + Duration::from_secs(5);
    while session.is_loading() {
        session.poll();
        assert!(Instant::now() < deadline);
        thread::yield_now();
    }
    let error = session.error().unwrap().to_owned();
    session.set_language_mode(LanguageMode::Manual(SyntaxLanguage::C));
    assert!(!session.is_highlight_enabled());
    assert_eq!(session.error(), Some(error.as_str()));
}
