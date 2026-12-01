//! 用实际大文件验证 Java 着色与视口读盘相互独立。计时范围截止 CPU 网格生成。

use super::*;
use std::path::Path;

const WINDOW: Vec2 = Vec2::new(900.0, 600.0);
const TIMEOUT: Duration = Duration::from_secs(5);

/// 只统计正文裁剪区内有语法前景色的帧，排除行号、状态栏与通知。
fn paint(ctx: &egui::Context, reader: &mut Reader, input: egui::RawInput) -> bool {
    let output = scroll_frame(ctx, reader, WINDOW, input.events);
    let plain = super::super::grid::editor_text_color(&ctx.style().visuals);
    let colored = output.shapes.iter().any(|item| {
        item.clip_rect.right() == WINDOW.x - EXPECTED_CONTENT_PADDING
            && item.clip_rect.bottom() < WINDOW.y
            && item.clip_rect.height() > WINDOW.y / 2.0
            && matches!(&item.shape, egui::Shape::Text(shape)
                if shape.galley.job.sections.iter().any(|s|
                    s.format.font_id.family == egui::FontFamily::Monospace && s.format.color != plain))
    });
    std::hint::black_box(ctx.tessellate(output.shapes, output.pixels_per_point));
    colored
}

/// 滚轮和跳转均从真实视口队列取结果，限时防止误将等待整份文件扫描计入成功。
fn wait_for_view(reader: &mut Reader) {
    let session = reader.session.as_mut().unwrap();
    let start = Instant::now();
    while session.is_loading() {
        session.poll();
        assert!(start.elapsed() < TIMEOUT, "视口交付超时");
        thread::yield_now();
    }
    assert!(session.error().is_none(), "{:?}", session.error());
    assert!(
        session.highlight_error().is_none(),
        "{:?}",
        session.highlight_error()
    );
}

fn wait_for_color(ctx: &egui::Context, reader: &mut Reader) {
    let start = Instant::now();
    while !paint(ctx, reader, Default::default()) {
        let session = reader.session.as_ref().unwrap();
        assert!(
            session.highlight_error().is_none(),
            "{:?}",
            session.highlight_error()
        );
        assert!(
            start.elapsed() < TIMEOUT,
            "首页及相邻测量区间需要有可着色的 Java 词元"
        );
        thread::yield_now();
    }
}

fn p95(samples: &mut [Duration]) -> Duration {
    samples.sort_unstable();
    samples[(samples.len() * 95).div_ceil(100) - 1]
}

#[test]
#[ignore = "需要 VAST_SAMPLE_FILE 指定首屏和相邻测量行含 Java 词元的 100 GiB 本地文本"]
fn measure_local_java_scrolling() {
    let source =
        std::env::var_os("VAST_SAMPLE_FILE").expect("请指定至少 100 GiB 的本地 UTF-8 文本");
    let source = Path::new(&source).canonicalize().unwrap();
    assert!(std::fs::metadata(&source).unwrap().len() >= 100 << 30);
    let directory = tempfile::tempdir().unwrap();
    let java = if source
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("java"))
    {
        source
    } else {
        let alias = directory.path().join("NavigationSample.java");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&source, &alias).unwrap();
        #[cfg(not(unix))]
        std::fs::hard_link(&source, &alias)
            .expect("请将样本命名为 .java，或让临时目录与样本位于同一卷");
        alias
    };

    let ctx = egui::Context::default();
    let started = Instant::now();
    let mut reader = Reader::new(&ctx, Some(java));
    ready(&ctx, &mut reader);
    let first_frame = started.elapsed();
    let session = reader.session.as_ref().unwrap();
    assert!(session.is_highlight_enabled() && !session.is_editable());
    let length = session.length().unwrap();
    wait_for_color(&ctx, &mut reader);
    let first_color = started.elapsed();

    const STEPS: usize = 32;
    let mut cpu = Vec::new();
    let mut navigation = Vec::new();
    // 首次顺向滚动填充邻近页，随后在相同区间往返。取样时每帧都验证确实经过了着色排版。
    for series in 0..5 {
        let down = series % 2 == 0;
        for _ in 0..STEPS {
            let before = reader.session.as_ref().unwrap().view().unwrap().anchor;
            let requested = Instant::now();
            paint(
                &ctx,
                &mut reader,
                wheel_input(if down { -45.0 } else { 45.0 }),
            );
            wait_for_view(&mut reader);
            let painted = paint(&ctx, &mut reader, Default::default());
            let elapsed = requested.elapsed();
            let after = reader.session.as_ref().unwrap().view().unwrap().anchor;
            assert!(if down { after > before } else { after < before });
            if !painted {
                wait_for_color(&ctx, &mut reader);
            }
            if series > 0 {
                navigation.push(elapsed);
                let start = Instant::now();
                assert!(paint(&ctx, &mut reader, Default::default()));
                cpu.push(start.elapsed());
            }
        }
    }

    let mut jumps = Vec::new();
    let mut plain_jumps = 0;
    for percent in [80, 10, 99, 50, 20, 95] {
        let target = ((u128::from(length) * percent) / 100) as u64;
        let start = Instant::now();
        reader.navigate(Navigation::ScrollToByte(target));
        wait_for_view(&mut reader);
        let colored = paint(&ctx, &mut reader, Default::default());
        jumps.push(start.elapsed());
        plain_jumps += usize::from(!colored);
        let session = reader.session.as_ref().unwrap();
        let view = session.view().unwrap();
        assert!(view.anchor <= target && target - view.anchor < 128 << 10);
        let lower = view.rows[0].start.saturating_sub(1 << 20);
        let upper = view
            .rows
            .last()
            .unwrap()
            .visible_document_range()
            .end
            .saturating_add(1 << 20);
        assert!(
            session
                .highlight_spans()
                .iter()
                .all(|s| s.range.start >= lower && s.range.end <= upper),
            "远跳后不应复用其他位置的词元"
        );
    }
    let session = reader.session.as_ref().unwrap();
    assert!(
        session.progress().scanned < length,
        "远跳验收应在后台行索引完成前结束"
    );
    let view_bytes = session.viewport_bytes_read();
    assert!(view_bytes < 8 << 20);
    reader.navigate(Navigation::ScrollToByte(0));
    wait_for_view(&mut reader);
    wait_for_color(&ctx, &mut reader);
    println!(
        "Java {length} 字节：首屏 {first_frame:?}，首次着色 {first_color:?}，{} 次热缓存滚轮，着色排版与网格 P95 {:?}，滚轮到新网格 P95 {:?}，六次远跳 {jumps:?}（{plain_jumps} 次先交付纯文本），视口缺页读取 {view_bytes} 字节",
        cpu.len(),
        p95(&mut cpu),
        p95(&mut navigation)
    );
}
