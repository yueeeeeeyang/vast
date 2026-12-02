//! 发布构建的 Markdown 窗格基准。每类语料独占一个测试进程，避免并行测试干扰解析计数和峰值内存。

use super::{PagePosition, egui};
use crate::ui::{Workspace, markdown::Mode};
use std::{
    env,
    fmt::Write as _,
    fs,
    path::Path,
    process::Command,
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    thread,
    time::{Duration, Instant},
};

const CASES: [&str; 4] = ["plain", "html", "references", "table"];
const CHILD_CASE: &str = "VAST_MARKDOWN_BENCH_CASE";
const FIRST_HEADING: &str = "Mark0000";
const SCROLL_FRAMES: usize = 80;
const EDIT_COUNT: usize = 5;
const RUNS: usize = 3;
const DEADLINE: Duration = Duration::from_secs(20);

// 普通测试进程没有观测器；只在当前独占基准子进程中合计各后台线程的工作。
static COUNTERS: OnceLock<Counters> = OnceLock::new();

#[derive(Default)]
struct Counters {
    preparations: AtomicU64,
    prepared_bytes: AtomicU64,
    preparation_ns: AtomicU64,
    sections: AtomicU64,
    section_bytes: AtomicU64,
    downloads: AtomicU64,
}

pub(super) struct Preparation<'a> {
    counters: &'a Counters,
    bytes: usize,
    start: Instant,
}

pub(super) fn measure_preparation(bytes: usize) -> Option<Preparation<'static>> {
    COUNTERS.get().map(|counters| Preparation {
        counters,
        bytes,
        start: Instant::now(),
    })
}

impl Drop for Preparation<'_> {
    fn drop(&mut self) {
        self.counters
            .prepared_bytes
            .fetch_add(self.bytes as u64, Relaxed);
        self.counters
            .preparation_ns
            .fetch_add(self.start.elapsed().as_nanos() as u64, Relaxed);
        self.counters.preparations.fetch_add(1, Relaxed);
    }
}

pub(super) fn record_section(bytes: usize) {
    if let Some(counters) = COUNTERS.get() {
        counters.sections.fetch_add(1, Relaxed);
        counters.section_bytes.fetch_add(bytes as u64, Relaxed);
    }
}

/// 控制文件规模相近。引用语料把定义放在末页，表格则让同一语法块跨过源页边界。
fn fixture(case: &str) -> String {
    let mut body = format!("# {FIRST_HEADING}\n\n");
    if case == "table" {
        body.push_str("| Row | Name | Result |\n| --- | --- | --- |\n");
    }
    for row in 0.. {
        if body.len() >= 144 * 1024 {
            break;
        }
        match case {
            "plain" => writeln!(
                body,
                "Sample {row:05} Plain paragraph for the Markdown reading benchmark.\n"
            )
            .unwrap(),
            "html" => writeln!(
                body,
                "<p><strong>Sample {row:05}</strong> detail and <em>formatted text</em>.</p>\n"
            )
            .unwrap(),
            "references" => {
                if row % 12 == 0 {
                    body.push_str("![Referenced figure][photo]\n\n");
                }
                writeln!(
                    body,
                    "Sample {row:05} Paragraph with [a reference][guide] in the document.\n"
                )
                .unwrap();
            }
            "table" => writeln!(
                body,
                "| Sample {row:05} | long table row with plain text | complete |"
            )
            .unwrap(),
            _ => panic!("未知的基准语料"),
        }
    }
    if case == "references" {
        body.push_str("\n[photo]: https://images.example/preview.png\n[guide]: #mark0000\n");
    }
    body
}

/// 通过完整 Workspace 生成形状和 CPU 网格，命中条件要求标题真正出现在裁剪区中。
fn draw(ctx: &egui::Context, window: &mut Workspace, wheel: f32, heading: &str) -> bool {
    let mut events = vec![egui::Event::PointerMoved(egui::pos2(740.0, 320.0))];
    if wheel != 0.0 {
        events.push(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, wheel),
            modifiers: egui::Modifiers::NONE,
        });
    }
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(900.0, 600.0),
        )),
        events,
        ..Default::default()
    };
    let output = ctx.run(input, |ctx| window.show(ctx));
    let visible = !heading.is_empty() && output.shapes.iter().any(|item| matches!(&item.shape,
        egui::Shape::Text(text) if text.galley.text() == heading && item.clip_rect.contains(text.visual_bounding_rect().center())
    ));
    std::hint::black_box(ctx.tessellate(output.shapes, output.pixels_per_point));
    visible
}

fn wait_heading(ctx: &egui::Context, window: &mut Workspace, heading: &str) {
    let deadline = Instant::now() + DEADLINE;
    while !draw(ctx, window, 0.0, heading) {
        assert!(Instant::now() < deadline, "预览未交付标题 {heading}");
        thread::sleep(Duration::from_millis(1));
    }
}

/// 允许后台补齐页末引用，避免将上次编辑的准备工作记入下次。
fn settle(ctx: &egui::Context, window: &mut Workspace, counters: &Counters) {
    let start = Instant::now();
    let mut changed = start;
    let mut previous = counters.preparations.load(Relaxed);
    while changed.elapsed() < Duration::from_millis(30) {
        draw(ctx, window, 0.0, "");
        let now = counters.preparations.load(Relaxed);
        if previous != now {
            changed = Instant::now();
            previous = now;
        }
        assert!(start.elapsed() < DEADLINE, "分页准备没有稳定");
        thread::sleep(Duration::from_millis(1));
    }
}

#[derive(Default)]
struct Samples {
    cold: Vec<Duration>,
    warm: Vec<Duration>,
    scroll: Vec<Duration>,
    edit: Vec<Duration>,
    edit_preparations: u64,
    edit_bytes: u64,
    edit_work_ns: u64,
    scroll_sections: u64,
    scroll_bytes: u64,
    moved: usize,
    last_scrolled_page: u64,
}

fn position(window: &Workspace) -> (u64, u32) {
    let renderer = &window.markdown.renderer;
    let offset = match renderer.position {
        PagePosition::Pixels(y) | PagePosition::Fraction(y) => y.to_bits(),
        PagePosition::End => u32::MAX,
        PagePosition::Anchor(_) => 0,
    };
    (renderer.page, offset)
}

fn sample(path: &Path, case: &str, counters: &'static Counters, samples: &mut Samples) {
    let start = Instant::now();
    let ctx = egui::Context::default();
    let mut window = Workspace::new(&ctx, Some(path.to_owned()));
    window.markdown.set_image_loader(move |_| {
        counters.downloads.fetch_add(1, Relaxed);
        Err("基准未授权远程图片".into())
    });
    window.markdown.mode = Mode::Reading;
    wait_heading(&ctx, &mut window, FIRST_HEADING);
    samples.cold.push(start.elapsed());
    if case == "references" {
        wait_heading(&ctx, &mut window, "允许此文档加载远程图片");
    }
    settle(&ctx, &mut window, counters);
    for _ in 0..12 {
        let start = Instant::now();
        assert!(draw(&ctx, &mut window, 0.0, FIRST_HEADING));
        samples.warm.push(start.elapsed());
    }

    let sections = counters.sections.load(Relaxed);
    let bytes = counters.section_bytes.load(Relaxed);
    let mut moved = 0;
    let mut last_page = 0;
    for frame in 0..SCROLL_FRAMES {
        let before = position(&window);
        let start = Instant::now();
        draw(
            &ctx,
            &mut window,
            if frame < SCROLL_FRAMES / 2 {
                -900.0
            } else {
                900.0
            },
            "",
        );
        samples.scroll.push(start.elapsed());
        let after = position(&window);
        moved += usize::from(after != before);
        last_page = last_page.max(after.0);
    }
    assert!(
        moved >= SCROLL_FRAMES / 2,
        "滚轮没有驱动阅读位置，实际移动 {moved} 帧"
    );
    assert!(last_page >= 1, "滚动采样必须经过一个源页边界");
    samples.last_scrolled_page = samples.last_scrolled_page.max(last_page);
    samples.moved += moved;
    samples.scroll_sections += counters.sections.load(Relaxed) - sections;
    samples.scroll_bytes += counters.section_bytes.load(Relaxed) - bytes;

    window.markdown.mode = Mode::Split;
    window.markdown.renderer.go_to_anchor(0, String::new());
    wait_heading(&ctx, &mut window, FIRST_HEADING);
    settle(&ctx, &mut window, counters);
    let preparations = counters.preparations.load(Relaxed);
    let bytes = counters.prepared_bytes.load(Relaxed);
    let work_ns = counters.preparation_ns.load(Relaxed);
    for index in 1..=EDIT_COUNT {
        let edited = format!("Mark{index:04}");
        let start = Instant::now();
        window
            .documents
            .display_mut()
            .unwrap()
            .replace(2..10, &edited)
            .unwrap();
        wait_heading(&ctx, &mut window, &edited);
        samples.edit.push(start.elapsed());
        settle(&ctx, &mut window, counters);
    }
    samples.edit_preparations += counters.preparations.load(Relaxed) - preparations;
    samples.edit_bytes += counters.prepared_bytes.load(Relaxed) - bytes;
    samples.edit_work_ns += counters.preparation_ns.load(Relaxed) - work_ns;
}

fn percentile_ms(samples: &mut [Duration], rank: usize) -> f64 {
    samples.sort_unstable();
    samples[(samples.len() * rank).div_ceil(100) - 1].as_secs_f64() * 1000.0
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn peak_rss() -> String {
    let mut usage = std::mem::MaybeUninit::uninit();
    // getrusage 成功后写满该结构；macOS 按字节报告，Linux 按 KiB 报告。
    assert_eq!(
        unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) },
        0
    );
    let peak = unsafe { usage.assume_init() }.ru_maxrss as f64;
    let divisor = if cfg!(target_os = "macos") {
        1024.0 * 1024.0
    } else {
        1024.0
    };
    format!("{:.1} MiB", peak / divisor)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn peak_rss() -> String {
    "此平台未采集".into()
}

#[test]
#[ignore = "按语料隔离运行发布构建的 Markdown 预览性能基准"]
fn measure_markdown_preview() {
    if cfg!(debug_assertions) {
        panic!("请以 --release 运行性能基准");
    }
    let Ok(case) = env::var(CHILD_CASE) else {
        let test_name = thread::current().name().unwrap().to_owned();
        for case in CASES {
            let status = Command::new(env::current_exe().unwrap())
                .args([
                    "--exact",
                    &test_name,
                    "--ignored",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env(CHILD_CASE, case)
                .status()
                .unwrap();
            assert!(status.success(), "{case} 测量子进程未通过");
        }
        return;
    };
    assert!(CASES.contains(&case.as_str()));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("benchmark.md");
    fs::write(&path, fixture(&case)).unwrap();
    let counters = COUNTERS.get_or_init(Counters::default);
    let mut samples = Samples::default();
    for _ in 0..RUNS {
        sample(&path, &case, counters, &mut samples);
    }
    let edits = samples.edit.len() as f64;
    let frames = samples.scroll.len() as f64;
    assert_eq!(counters.downloads.load(Relaxed), 0);
    println!(
        "{case}：冷首屏 P50 {:.2} ms，热首屏 P50 {:.2} ms，滚动 P95 {:.2} ms，移动 {}/{frames} 帧，到达第 {} 页，每帧 {:.1} 段/{:.1} KiB，编辑预览 P50 {:.2} ms，每次编辑准备 {:.1} 次/{:.1} KiB/{:.2} ms，进程峰值 {}",
        percentile_ms(&mut samples.cold, 50),
        percentile_ms(&mut samples.warm, 50),
        percentile_ms(&mut samples.scroll, 95),
        samples.moved,
        samples.last_scrolled_page + 1,
        samples.scroll_sections as f64 / frames,
        samples.scroll_bytes as f64 / frames / 1024.0,
        percentile_ms(&mut samples.edit, 50),
        samples.edit_preparations as f64 / edits,
        samples.edit_bytes as f64 / edits / 1024.0,
        samples.edit_work_ns as f64 / edits / 1_000_000.0,
        peak_rss()
    );
}
