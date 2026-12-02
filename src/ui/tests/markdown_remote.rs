use super::*;
use std::sync::{Arc, Mutex};

const APPROVE: &str = "允许此文档加载远程图片";
const IMAGE_SIZE: [usize; 2] = [9, 7];

#[derive(Clone, Default)]
struct Requests(Arc<Mutex<Vec<String>>>);

impl Requests {
    /// 只替换实际传输，来源提示、排队、授权判断和纹理生成仍走真实窗格。
    fn record(reader: &mut Reader) -> Self {
        let recorded = Self::default();
        let requests = recorded.clone();
        reader.markdown.set_image_loader(move |url| {
            requests.0.lock().unwrap().push(url.to_string());
            Ok(egui::ColorImage::filled(IMAGE_SIZE, egui::Color32::GOLD))
        });
        recorded
    }

    fn assert_urls(&self, expected: &[&str]) {
        let mut urls = self.0.lock().unwrap().clone();
        urls.sort();
        let mut expected = expected.to_vec();
        expected.sort_unstable();
        assert_eq!(urls, expected);
    }

    fn await_count(&self, ctx: &egui::Context, reader: &mut Reader, count: usize) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.0.lock().unwrap().len() < count {
            frame(ctx, reader, egui::RawInput::default());
            assert!(Instant::now() < deadline, "等待图片请求超时");
            thread::sleep(Duration::from_millis(1));
        }
    }
}

fn document(text: &str) -> tempfile::NamedTempFile {
    let file = tempfile::Builder::new().suffix(".md").tempfile().unwrap();
    std::fs::write(file.path(), text).unwrap();
    file
}

fn allow_images(ctx: &egui::Context, reader: &mut Reader) {
    let button = markdown_modes::await_label(ctx, reader, APPROVE);
    click(ctx, reader, button, egui::PointerButton::Primary);
}

/// 通过实际绘制的纹理编号识别模拟图片，同一窗口里别的窗格也可能持有相同 URL 的纹理。
fn painted_images(ctx: &egui::Context, reader: &mut Reader) -> Vec<egui::TextureId> {
    let output = scroll_frame(ctx, reader, egui::vec2(900.0, 600.0), vec![]);
    let manager = ctx.tex_manager();
    let textures = manager.read();
    output
        .shapes
        .iter()
        .filter_map(|shape| {
            let id = shape.shape.texture_id();
            textures
                .meta(id)
                .is_some_and(|meta| meta.size == IMAGE_SIZE)
                .then_some(id)
        })
        .collect()
}

fn await_image(ctx: &egui::Context, reader: &mut Reader) -> egui::TextureId {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(id) = painted_images(ctx, reader).first() {
            return *id;
        }
        assert!(Instant::now() < deadline, "预览没有绘制模拟图片");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn source_reading_and_split_require_consent_for_inline_reference_and_html_images() {
    let original = "# Pictures\n\n![内联](https://inline.example/i.png)\n\n![引用][pic]\n\n[pic]: https://ref.example/r.png\n\n<img src='https://html.example/h.png' alt='嵌入'>\n";
    let file = document(original);
    for mode in [markdown::Mode::Reading, markdown::Mode::Split] {
        let ctx = egui::Context::default();
        let mut reader = Reader::new(&ctx, Some(file.path().into()));
        let requests = Requests::record(&mut reader);
        ready(&ctx, &mut reader);
        assert!(reader.markdown.mode == markdown::Mode::Source);
        assert!(
            painted_text(&ctx, &mut reader)
                .iter()
                .all(|(text, _)| text != APPROVE)
        );
        requests.assert_urls(&[]);

        reader.markdown.mode = mode;
        for origin in [
            "https://inline.example",
            "https://ref.example",
            "https://html.example",
        ] {
            markdown_modes::await_label(&ctx, &mut reader, origin);
        }
        markdown_modes::await_label(&ctx, &mut reader, APPROVE);
        assert!(painted_images(&ctx, &mut reader).is_empty());
        requests.assert_urls(&[]);
        allow_images(&ctx, &mut reader);
        requests.await_count(&ctx, &mut reader, 3);
        requests.assert_urls(&[
            "https://inline.example/i.png",
            "https://ref.example/r.png",
            "https://html.example/h.png",
        ]);
        await_image(&ctx, &mut reader);
    }
}

#[test]
fn split_edits_reuse_document_consent_only_for_previously_approved_origins() {
    let file = document("# Original\n\n![图](https://images.example/original.png)");
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(file.path().into()));
    let requests = Requests::record(&mut reader);
    ready(&ctx, &mut reader);
    reader.markdown.mode = markdown::Mode::Split;
    allow_images(&ctx, &mut reader);
    await_image(&ctx, &mut reader);
    let source = markdown_modes::await_label(&ctx, &mut reader, "# Original");
    click(&ctx, &mut reader, source, egui::PointerButton::Primary);
    find_input(&ctx, &mut reader, vec![
        key_event(Key::A, Modifiers::COMMAND),
        egui::Event::Paste("# Edited\n\n![新图](https://images.example/next.png)\n\n![其他](https://other.example/new.png)".into()),
    ]);
    markdown_modes::await_label(&ctx, &mut reader, "Edited");
    markdown_modes::await_label(&ctx, &mut reader, "https://other.example");
    requests.await_count(&ctx, &mut reader, 2);
    requests.assert_urls(&[
        "https://images.example/original.png",
        "https://images.example/next.png",
    ]);
    allow_images(&ctx, &mut reader);
    requests.await_count(&ctx, &mut reader, 3);
    requests.assert_urls(&[
        "https://images.example/original.png",
        "https://images.example/next.png",
        "https://other.example/new.png",
    ]);
}

#[test]
fn another_document_and_a_reopened_file_require_consent_with_shared_textures() {
    let markdown = "![图](https://images.example/shared.png)";
    let first = document(markdown);
    let second = document(markdown);
    let ctx = egui::Context::default();
    let mut left = Reader::new(&ctx, Some(first.path().into()));
    let left_requests = Requests::record(&mut left);
    ready(&ctx, &mut left);
    left.markdown.mode = markdown::Mode::Reading;
    allow_images(&ctx, &mut left);
    let first_image = await_image(&ctx, &mut left);
    left_requests.assert_urls(&["https://images.example/shared.png"]);

    let mut right = Reader::new(&ctx, Some(second.path().into()));
    let right_requests = Requests::record(&mut right);
    ready(&ctx, &mut right);
    right.markdown.mode = markdown::Mode::Reading;
    markdown_modes::await_label(&ctx, &mut right, APPROVE);
    assert!(!painted_images(&ctx, &mut right).contains(&first_image));
    right_requests.assert_urls(&[]);
    allow_images(&ctx, &mut right);
    assert_ne!(await_image(&ctx, &mut right), first_image);
    right_requests.assert_urls(&["https://images.example/shared.png"]);

    left.open(&ctx, first.path().into());
    ready(&ctx, &mut left);
    assert!(left.markdown.mode == markdown::Mode::Source);
    left.markdown.mode = markdown::Mode::Reading;
    markdown_modes::await_label(&ctx, &mut left, APPROVE);
    assert!(painted_images(&ctx, &mut left).is_empty());
    left_requests.assert_urls(&["https://images.example/shared.png"]);
}

#[test]
fn save_as_requires_fresh_consent_while_reentering_reading_keeps_the_source_consent() {
    let url = "https://images.example/shared.png";
    let source = format!("# Notes\n\n![图]({url})");
    let file = document(&source);
    let dir = tempfile::tempdir().unwrap();
    let copy = dir.path().join("副本.md");
    let ctx = egui::Context::default();
    let mut reader = Reader::new(&ctx, Some(file.path().into()));
    let requests = Requests::record(&mut reader);
    ready(&ctx, &mut reader);
    let toggle_reading = |reader: &mut Reader, heading: &str| {
        let at = markdown_modes::await_label(&ctx, reader, heading);
        click(&ctx, reader, at, egui::PointerButton::Secondary);
        let action = markdown_modes::await_label(&ctx, reader, "Reading Mode");
        click(&ctx, reader, action, egui::PointerButton::Primary);
    };
    toggle_reading(&mut reader, "# Notes");
    allow_images(&ctx, &mut reader);
    await_image(&ctx, &mut reader);
    toggle_reading(&mut reader, "Notes");
    assert!(reader.markdown.mode == markdown::Mode::Source);
    requests.assert_urls(&[url]);
    toggle_reading(&mut reader, "# Notes");
    await_image(&ctx, &mut reader);
    requests.assert_urls(&[url, url]);

    reader.save_as_with_dialog(&ctx, || Some(copy.clone()));
    markdown_modes::await_label(&ctx, &mut reader, copy.to_str().unwrap());
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), source);
    assert!(reader.markdown.mode == markdown::Mode::Reading);
    markdown_modes::await_label(&ctx, &mut reader, "https://images.example");
    markdown_modes::await_label(&ctx, &mut reader, APPROVE);
    assert!(painted_images(&ctx, &mut reader).is_empty());
    requests.assert_urls(&[url, url]);
}
