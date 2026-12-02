use super::*;
use crate::{EDIT_LIMIT_BYTES, TextEncoding};
use std::{
    fs,
    io::{Seek, SeekFrom, Write},
    time::{Duration, Instant},
};

fn plain(text: String, _: Option<&Path>) -> io::Result<String> {
    Ok(text)
}

fn wait_for_source(cache: &mut MarkdownSource<String>, session: &Session, expected: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some((_, text)) = cache.update_page(session, 0, plain).unwrap()
            && text == expected
        {
            return;
        }
        assert!(Instant::now() < deadline, "等待读取 Markdown 版本超时");
        thread::yield_now();
    }
}

#[test]
fn editing_undo_and_switching_sessions_only_publish_matching_snapshots() {
    let mut cache = MarkdownSource::default();
    let mut doc = Session::untitled(|| {}).unwrap();
    wait_for_source(&mut cache, &doc, "");
    let end = doc.replace(0..0, "# 标题").unwrap();
    let _ = cache.update_page(&doc, 0, plain).unwrap();
    doc.replace(end..end, "\r\n最后一段").unwrap();
    wait_for_source(&mut cache, &doc, "# 标题\r\n最后一段");
    for _ in 0..3 {
        assert_eq!(
            cache.update_page(&doc, 0, plain).unwrap().unwrap().1,
            "# 标题\r\n最后一段"
        );
        assert!(cache.pending.is_none());
    }
    doc.undo().unwrap();
    wait_for_source(&mut cache, &doc, "# 标题");
    doc.redo().unwrap();
    wait_for_source(&mut cache, &doc, "# 标题\r\n最后一段");

    let mut next = Session::untitled(|| {}).unwrap();
    next.replace(0..0, "另一份文档").unwrap();
    assert!(cache.update_page(&next, 0, plain).unwrap().is_none());
    wait_for_source(&mut cache, &next, "另一份文档");
}

#[test]
fn background_prepare_receives_the_file_path_and_recovers_on_the_next_revision() {
    fn prepare(text: String, path: Option<&Path>) -> io::Result<String> {
        assert_eq!(thread::current().name(), Some("vast-markdown-source"));
        let name = path.unwrap().file_name().unwrap().to_str().unwrap();
        if text.is_empty() {
            Err(io::Error::other("测试解析错误"))
        } else {
            Ok(format!("{name}: {text}"))
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("手册.md");
    fs::write(&path, []).unwrap();
    let mut session = Session::open(path, || {}).unwrap();
    let mut cache = MarkdownSource::default();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Err(message) = cache.update_page(&session, 0, prepare) {
            assert_eq!(message, "测试解析错误");
            break;
        }
        assert!(Instant::now() < deadline, "应交付解析错误");
        thread::yield_now();
    }
    assert_eq!(cache.update_page(&session, 0, prepare), Err("测试解析错误"));
    assert!(cache.pending.is_none());
    session.replace(0..0, "# 新版").unwrap();
    loop {
        if let Some((_, text)) = cache.update_page(&session, 0, prepare).unwrap() {
            assert_eq!(text, "手册.md: # 新版");
            break;
        }
        assert!(Instant::now() < deadline, "新版本应重新解析");
        thread::yield_now();
    }
}

#[test]
fn disk_source_decodes_all_encodings_at_block_edges_and_reports_file_changes() {
    for encoding in [
        TextEncoding::Utf8,
        TextEncoding::Utf16Le,
        TextEncoding::Utf16Be,
        TextEncoding::Gbk,
        TextEncoding::Gb18030,
    ] {
        let glyph = if encoding == TextEncoding::Gbk {
            "中"
        } else {
            "🌊"
        };
        let pad = "x".repeat(64 * 1024 / encoding.unit_bytes() - 1);
        let body = format!("{pad}{glyph}\r\n[链接]: /a");
        let mut encoded = Vec::new();
        encoding.try_encode_into(&body, &mut encoded).unwrap();
        let mut bytes = [encoding.bom(), &encoded].concat();
        // 残缺字节与只读源码视口采用相同的替换字符。
        bytes.push(0xff);
        let file = tempfile::NamedTempFile::new().unwrap();
        fs::write(file.path(), &bytes).unwrap();
        let doc = Document::open_with_encoding(file.path(), Some(encoding)).unwrap();
        let first = read_page(&doc, 0, || true).unwrap();
        let second = read_page(&doc, 1, || true).unwrap();
        assert_eq!(first + &second, format!("{body}�"));
        let mut blocks = 0;
        let error = read_page(&doc, 0, || {
            blocks += 1;
            blocks < 2
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        fs::write(file.path(), []).unwrap();
        assert!(read_page(&doc, 0, || true).is_err());
    }
}

#[test]
fn disk_source_reaches_references_past_the_editing_limit() {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(b"See [last].\n").unwrap();
    file.seek(SeekFrom::Start(EDIT_LIMIT_BYTES)).unwrap();
    file.write_all(b"\n[last]: /end\n").unwrap();
    let doc = Document::open_with_encoding(file.path(), Some(TextEncoding::Utf8)).unwrap();
    let first = read_page(&doc, 0, || true).unwrap();
    let last = read_page(&doc, markdown_page_count(doc.len()) - 1, || true).unwrap();
    assert!(first.starts_with("See [last].\n"));
    assert!(last.ends_with("\n[last]: /end\n"));
    assert!(first.len() <= MARKDOWN_PAGE_BYTES as usize);
    assert!(last.len() < MARKDOWN_PAGE_BYTES as usize);

    // 走和阅读模式相同的入口，验证跨过只读阈值的定义最终能让首屏得到真正的链接。
    fn first_link(text: String, _: Option<&Path>) -> io::Result<Option<String>> {
        assert!(text.len() < 2 * MARKDOWN_PAGE_BYTES as usize);
        Ok(
            pulldown_cmark::Parser::new(&text).find_map(|event| match event {
                pulldown_cmark::Event::Start(pulldown_cmark::Tag::Link { dest_url, .. }) => {
                    Some(dest_url.into_string())
                }
                _ => None,
            }),
        )
    }
    let session = Session::open(file.path().to_owned(), || {}).unwrap();
    let mut preview = MarkdownSource::default();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some((_, Some(target))) = preview.update_page(&session, 0, first_link).unwrap() {
            assert_eq!(target, "/end");
            break;
        }
        assert!(Instant::now() < deadline, "文末定义应能解析首屏引用");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn pages_prefer_blank_lines_and_keep_giant_lines_and_crlf_intact() {
    let limit = MARKDOWN_PAGE_BYTES as usize;
    for (before, after) in [(100, ""), (1, ""), (0, "\r\n")] {
        let prefix = "x".repeat(limit - before);
        let body = format!(
            "{prefix}{after}\r\n第一段\r\n   \r\n第二段\n{}尾",
            "长".repeat(limit)
        );
        let file = tempfile::NamedTempFile::new().unwrap();
        fs::write(file.path(), &body).unwrap();
        let doc = Document::open_with_encoding(file.path(), Some(TextEncoding::Utf8)).unwrap();
        let pages = (0..markdown_page_count(doc.len()))
            .map(|page| read_page(&doc, page, || true).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(pages.concat(), body);
        assert!(
            pages
                .windows(2)
                .all(|pair| !(pair[0].ends_with('\r') && pair[1].starts_with('\n')))
        );
        if before == 100 {
            assert!(pages[0].ends_with("   \r\n"));
        }
        assert!(
            pages
                .iter()
                .all(|text| text.len() <= limit + BOUNDARY_LOOKBACK + 4)
        );
        assert!(read_page(&doc, pages.len() as u64, || true).is_err());
    }
}

#[test]
fn giant_sparse_file_serves_first_and_final_pages_without_materializing_the_middle() {
    let length = 120u64 << 30;
    let mut file = tempfile::NamedTempFile::new().unwrap();
    crate::test_support::mark_sparse(file.as_file());
    file.write_all(b"# Start\n\n").unwrap();
    file.seek(SeekFrom::Start(length - 8)).unwrap();
    file.write_all(b"\n# Last\n").unwrap();
    let doc = Document::open_with_encoding(file.path(), Some(TextEncoding::Utf8)).unwrap();
    assert_eq!(markdown_page_count(0), 1);
    assert_eq!(markdown_page_count(MARKDOWN_PAGE_BYTES), 1);
    assert!(
        read_page(&doc, 0, || true)
            .unwrap()
            .starts_with("# Start\n")
    );
    let last = read_page(&doc, markdown_page_count(length) - 1, || true).unwrap();
    assert_eq!(last.len(), MARKDOWN_PAGE_BYTES as usize);
    assert!(last.ends_with("\n# Last\n"));
}

#[test]
fn cached_page_never_substitutes_for_another_page_or_keeps_an_old_definition() {
    let mut session = Session::untitled(|| {}).unwrap();
    let body = format!(
        "# Start\n\nSee [far].\n\n{}\n[far]: /one\n",
        "padding\n\n".repeat(20_000)
    );
    session.replace(0..0, &body).unwrap();
    let mut cache = MarkdownSource::default();
    let deadline = Instant::now() + Duration::from_secs(6);
    let wait =
        |source: &mut MarkdownSource<String>, session: &Session, page: u64, matching: &str| {
            loop {
                if let Some((generation, text)) = source.update_page(session, page, plain).unwrap()
                    && text.contains(matching)
                {
                    return generation;
                }
                assert!(
                    Instant::now() < deadline,
                    "等待读取第 {page} 页中的 {matching}"
                );
                thread::yield_now();
            }
        };
    let last = markdown_page_count(body.len() as u64) - 1;
    let first_generation = wait(&mut cache, &session, 0, "/one");
    assert!(cache.update_page(&session, last, plain).unwrap().is_none());
    wait(&mut cache, &session, last, "/one");
    assert!(cache.update_page(&session, 0, plain).unwrap().is_none());
    let position = body.find("/one").unwrap() as u64;
    session.replace(position..position + 4, "/two").unwrap();
    let latest = wait(&mut cache, &session, 0, "/two");
    assert!(latest > first_generation);
}

#[test]
fn ambiguous_gb_page_waits_for_existing_boundary_index_without_scanning_the_prefix() {
    let encoding = TextEncoding::Gbk;
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(&[0xb0, 0xa1].repeat(2 * 1024 * 1024))
        .unwrap();
    let document = Document::open_with_encoding(file.path(), Some(encoding)).unwrap();
    let page = 40;
    assert_eq!(
        read_page(&document, page, || true).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    let index = crate::line_index::LineIndex::default();
    while index.scanned() < (page + 1) * MARKDOWN_PAGE_BYTES {
        index.scan_next(&document).unwrap();
    }
    let text = read_page(&document, page, || true).unwrap();
    assert_eq!(text, "啊".repeat(MARKDOWN_PAGE_BYTES as usize / 2));
}

#[test]
fn busy_session_defers_the_next_preview_and_retries_after_a_worker_exits() {
    let session = Session::untitled(|| {}).unwrap();
    let mut occupied = Vec::new();
    for _ in 0..VISIBLE_PAGE_WORKERS {
        occupied.push(WorkerPermit::acquire(&session.shared).unwrap());
    }
    let mut source = MarkdownSource::default();
    assert!(source.update_page(&session, 0, plain).unwrap().is_none());
    assert!(source.pending.is_none() && source.settled.is_none());
    occupied.pop();
    wait_for_source(&mut source, &session, "");
}

#[test]
fn unresolved_fence_never_publishes_code_as_loadable_images_or_html() {
    use pulldown_cmark::{Event, Parser, Tag};
    fn prepare(text: String, _: Option<&Path>) -> io::Result<String> {
        assert!(
            !Parser::new(&text).any(|event| matches!(
                event,
                Event::Html(_) | Event::InlineHtml(_) | Event::Start(Tag::Image { .. })
            )),
            "预览不能把代码围栏中的图片或 HTML 暂时作为资源发布"
        );
        Ok(text)
    }
    let mut session = Session::untitled(|| {}).unwrap();
    let body = format!(
        "\x60\x60\x60txt\n{}\n~~~~~\n![示例](picture.png)\n<img src='photo.png'>\n\x60\x60\x60\n",
        "a".repeat(MARKDOWN_PAGE_BYTES as usize)
    );
    session.replace(0..0, &body).unwrap();
    let mut cache = MarkdownSource::default();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let prepared = cache
            .update_page(&session, 1, prepare)
            .unwrap()
            .map(|(_, page)| page.clone());
        if cache.settled.is_some() {
            assert!(prepared.unwrap().contains("![示例](picture.png)"));
            break;
        }
        assert!(Instant::now() < deadline);
        thread::yield_now();
    }
}
