//! 分别测量稀疏文件上的大偏移寻址，以及实际写满样本上的匹配吞吐。
use super::*;
use std::io::{Seek, SeekFrom};
use tempfile::NamedTempFile;
use vast::{SearchOptions, SearchStatus, TextEncoding};

const ROW_BYTES: usize = 256;
const BLOCK_BYTES: usize = 256 * 1024;
const TARGETS: [u64; 6] = [80, 5, 99, 30, 70, 20];
const TIMEOUT: Duration = Duration::from_secs(30);

fn encode(encoding: TextEncoding, text: &str) -> Vec<u8> {
    match encoding {
        TextEncoding::Utf16Le => text.encode_utf16().flat_map(u16::to_le_bytes).collect(),
        TextEncoding::Utf16Be => text.encode_utf16().flat_map(u16::to_be_bytes).collect(),
        TextEncoding::Gbk | TextEncoding::Gb18030 => {
            let codec = if encoding == TextEncoding::Gbk {
                encoding_rs::GBK
            } else {
                encoding_rs::GB18030
            };
            let (encoded, _, errors) = codec.encode(text);
            assert!(!errors, "基准样本文本必须可表示");
            encoded.into_owned()
        }
        TextEncoding::Utf8 => text.as_bytes().to_vec(),
    }
}

fn target(length: u64, percent: u64) -> u64 {
    (length / 100 * percent) / ROW_BYTES as u64 * ROW_BYTES as u64
}

/// 头尾与六个目标均包含真实中英文，可表示补充平面的编码还含四字节字符。稀疏区只用于寻址，密集样本整个文件逐字节写入。
fn sample(
    length: u64,
    sparse: bool,
    encoding: TextEncoding,
    marker: &str,
    tail: &str,
) -> NamedTempFile {
    let mut file = NamedTempFile::new().unwrap();
    let mut row = format!("记录{marker} sample text | 上岸速度 1234 | request-id=abcdef ");
    let newline = encode(encoding, "\r\n");
    let padding =
        (ROW_BYTES - encode(encoding, &row).len() - newline.len()) / encode(encoding, " ").len();
    row.push_str(&" ".repeat(padding));
    row.push_str("\r\n");
    let encoded = encode(encoding, &row);
    assert_eq!(encoded.len(), ROW_BYTES);
    let block = encoded.repeat(BLOCK_BYTES / ROW_BYTES);
    let bom: &[u8] = match encoding {
        TextEncoding::Utf16Le => &[0xff, 0xfe],
        TextEncoding::Utf16Be => &[0xfe, 0xff],
        _ => &[],
    };
    file.write_all(bom).unwrap();
    let header = bom.len() as u64;
    if sparse {
        crate::test_support::mark_sparse(file.as_file());
        let starts = std::iter::once(0)
            .chain(TARGETS.map(|p| target(length, p) - BLOCK_BYTES as u64 / 2))
            .chain([length - BLOCK_BYTES as u64]);
        for start in starts {
            file.seek(SeekFrom::Start(header + start)).unwrap();
            file.write_all(&block).unwrap();
        }
    } else {
        for _ in 0..length / BLOCK_BYTES as u64 {
            file.write_all(&block).unwrap();
        }
    }
    file.seek(SeekFrom::Start(header + length - ROW_BYTES as u64))
        .unwrap();
    file.write_all(&encode(encoding, tail)).unwrap();
    file.as_file().sync_all().unwrap();
    file
}

/// 截止于接受导航结果并将其转为 CPU 绘制网格；计入滚轮的输入帧。
fn draw_result(ctx: &egui::Context, reader: &mut Reader) {
    let session = reader.documents.display_mut().unwrap();
    let start = Instant::now();
    while session.is_loading() {
        session.poll();
        assert!(start.elapsed() < TIMEOUT, "导航未完成");
        thread::yield_now();
    }
    assert!(session.error().is_none(), "{:?}", session.error());
    frame(ctx, reader, Default::default());
}

fn wait_for_search(session: &Session, expected: SearchStatus) {
    let start = Instant::now();
    loop {
        let status = session.search_status();
        if status == expected {
            return;
        }
        assert!(
            matches!(status, SearchStatus::Running { .. }),
            "搜索状态 {status:?}"
        );
        assert!(start.elapsed() < TIMEOUT, "搜索未完成");
        thread::sleep(Duration::from_micros(100));
    }
}

#[test]
fn opens_bomless_files_with_ascii_headers_and_decodes_distant_rows() {
    let length = vast::EDIT_LIMIT_BYTES + (1 << 20);
    for (encoding, marker) in [
        (TextEncoding::Utf8, "🌊"),
        (TextEncoding::Gbk, "浪"),
        (TextEncoding::Gb18030, "🌊"),
    ] {
        let prefix = format!("记录{marker}");
        let mut file = sample(length, true, encoding, marker, &prefix);
        // 文件头全是 ASCII，只有较远的样本能区分两种国标编码。
        file.seek(SeekFrom::Start(0)).unwrap();
        file.write_all(&b"header\r\n".repeat(BLOCK_BYTES / 8))
            .unwrap();
        file.flush().unwrap();
        let ctx = egui::Context::default();
        let mut reader = Reader::new(&ctx, Some(file.path().to_owned()));
        ready(&ctx, &mut reader);
        let session = reader.documents.display().unwrap();
        let format = session.file_format().unwrap();
        assert_eq!(format.encoding, encoding);
        assert!(!format.has_bom && !session.is_editable());
        assert_eq!(session.view().unwrap().rows[0].text, "header");

        let at = target(length, 99);
        reader.navigate(Navigation::ScrollToByte(at + 1));
        draw_result(&ctx, &mut reader);
        let session = reader.documents.display().unwrap();
        let view = session.view().unwrap();
        assert_eq!(view.anchor, at);
        assert!(view.rows[0].text.starts_with(&prefix));
        assert!(session.viewport_bytes_read() < 8 << 20);
    }
}

#[test]
#[ignore = "需稀疏文件支持及至少 256 MiB 临时磁盘，使用发布构建运行"]
fn measure_utf16_navigation_during_search() {
    measure_navigation(&[TextEncoding::Utf16Le, TextEncoding::Utf16Be]);
}

#[test]
#[ignore = "需稀疏文件支持及至少 256 MiB 临时磁盘，使用发布构建运行"]
fn measure_gb_navigation_during_search() {
    measure_navigation(&[TextEncoding::Gbk, TextEncoding::Gb18030]);
}

#[test]
#[ignore = "需稀疏文件支持及至少 256 MiB 临时磁盘，使用发布构建运行"]
fn measure_utf8_navigation_during_search() {
    measure_navigation(&[TextEncoding::Utf8]);
}

fn measure_navigation(encodings: &[TextEncoding]) {
    for &encoding in encodings {
        let marker = if encoding == TextEncoding::Gbk {
            "浪"
        } else {
            "🌊"
        };
        let row_prefix = format!("记录{marker}");
        let tail = format!("最后一条{marker}");
        let tail_pattern = format!("最后.条{marker}");
        for (length, sparse) in [(100u64 << 30, true), (256u64 << 20, false)] {
            let file = sample(length, sparse, encoding, marker, &tail);
            let ctx = egui::Context::default();
            let start = Instant::now();
            let mut reader = Reader::new(&ctx, Some(file.path().to_owned()));
            ready(&ctx, &mut reader);
            let first = start.elapsed();
            let session = reader.documents.display_mut().unwrap();
            assert_eq!(session.file_format().unwrap().encoding, encoding);
            assert_eq!(session.length(), Some(length));
            let scan_start = Instant::now();
            let regex = SearchOptions {
                regex: true,
                ..SearchOptions::default()
            };
            if sparse {
                session
                    .start_search(&format!("不存在[0-9]+{marker}"), 0, regex)
                    .unwrap();
            } else {
                session
                    .start_search(&format!("不存在{marker}"), 0, SearchOptions::default())
                    .unwrap();
            }
            let mut wheels = Vec::new();
            for step in 0..128 {
                let before = reader.documents.display().unwrap().view().unwrap().anchor;
                let down = step / 32 % 2 == 0;
                let start = Instant::now();
                frame(
                    &ctx,
                    &mut reader,
                    wheel_input(if down { -45.0 } else { 45.0 }),
                );
                draw_result(&ctx, &mut reader);
                wheels.push(start.elapsed());
                let after = reader.documents.display().unwrap().view().unwrap().anchor;
                assert!(if down { after > before } else { after < before });
            }
            wheels.sort_unstable();
            let mut jumps = Vec::new();
            for percent in TARGETS {
                let at = target(length, percent);
                let start = Instant::now();
                reader.navigate(Navigation::ScrollToByte(at + 1));
                draw_result(&ctx, &mut reader);
                jumps.push(start.elapsed());
                let view = reader.documents.display().unwrap().view().unwrap();
                assert_eq!(view.anchor, at);
                assert!(view.rows[0].text.starts_with(&row_prefix));
            }
            let session = reader.documents.display_mut().unwrap();
            let full = if sparse {
                assert!(matches!(
                    session.search_status(),
                    SearchStatus::Running { .. }
                ));
                None
            } else {
                wait_for_search(session, SearchStatus::NotFound);
                Some(scan_start.elapsed())
            };
            let near = [
                (tail.as_str(), SearchOptions::default()),
                (tail_pattern.as_str(), regex),
            ]
            .map(|(query, options)| {
                let start = Instant::now();
                session
                    .start_search(
                        query,
                        length - BLOCK_BYTES as u64 + ROW_BYTES as u64,
                        options,
                    )
                    .unwrap();
                let at = length - ROW_BYTES as u64;
                wait_for_search(
                    session,
                    SearchStatus::Found(at..at + encoding.try_encoded_len(&tail).unwrap()),
                );
                start.elapsed()
            });
            let bytes = session.viewport_bytes_read();
            assert!(bytes < 8 << 20);
            println!(
                "{encoding:?} 正文 {length} 字节，稀疏={sparse}，首屏 {first:?}，128 次滚轮至网格 P95 {:?}，六次远跳至网格 {jumps:?}，近尾字面量及正则查找 {near:?}，视口读取 {bytes} 字节，完整无命中等待 {full:?}",
                wheels[(wheels.len() * 95).div_ceil(100) - 1]
            );
        }
    }
}
