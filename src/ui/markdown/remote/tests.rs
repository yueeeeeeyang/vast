use super::*;
use std::time::Instant;

const ORIGIN: &str = "https://images.example";
const TIMEOUT: Duration = Duration::from_secs(5);

struct Request {
    url: Url,
    allowed: BTreeSet<String>,
    reply: mpsc::Sender<Result<ColorImage, FetchError>>,
    cancelled: Receiver<bool>,
}

impl Request {
    /// 模拟传输结束时检查取消标志，包括服务器在取消后仍交付结果的情况。
    fn finish(self, result: Result<ColorImage, FetchError>) -> bool {
        self.reply.send(result).unwrap();
        self.cancelled.recv_timeout(TIMEOUT).unwrap()
    }
}

fn controlled_downloads() -> (Arc<Download>, Receiver<Request>) {
    let (started, requests) = mpsc::channel();
    let download: Arc<Download> = Arc::new(move |url, allowed, stop| {
        let (reply, response) = mpsc::channel();
        let (finished, cancelled) = mpsc::channel();
        started
            .send(Request {
                url: url.clone(),
                allowed: allowed.clone(),
                reply,
                cancelled,
            })
            .unwrap();
        let result = response.recv_timeout(TIMEOUT).unwrap();
        finished.send(stop.load(Ordering::Relaxed)).unwrap();
        result
    });
    (download, requests)
}

fn allow(images: &RemoteImages, origin: &str) {
    let mut document = images.loader.document.lock().unwrap();
    Arc::make_mut(&mut document.allowed).insert(origin.into());
}

fn load(images: &RemoteImages, ctx: &Context, uri: &str) -> TextureLoadResult {
    images
        .loader
        .load(ctx, uri, TextureOptions::LINEAR, SizeHint::Width(16))
}

fn assert_pending(images: &RemoteImages, ctx: &Context, uri: &str) {
    assert!(matches!(
        load(images, ctx, uri),
        Ok(TexturePoll::Pending { .. })
    ));
}

fn wait_until(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while !ready() {
        assert!(Instant::now() < deadline, "等待图片下载状态变更超时");
        thread::sleep(Duration::from_millis(1));
    }
}

fn image(width: usize) -> ColorImage {
    ColorImage::filled([width, 1], egui::Color32::WHITE)
}

fn wait_for_image(images: &RemoteImages, ctx: &Context, uri: &str, width: usize) {
    wait_until(|| match load(images, ctx, uri).unwrap() {
        TexturePoll::Ready { texture } => {
            assert_eq!(texture.size, egui::vec2(width as f32, 1.0));
            true
        }
        TexturePoll::Pending { .. } => false,
    });
}

#[test]
fn fifth_image_across_panes_waits_for_a_worker_and_closing_cancels_outstanding_requests() {
    let ctx = Context::default();
    let (download, requests) = controlled_downloads();
    let left = RemoteImages::new(download.clone());
    let right = RemoteImages::new(download);
    allow(&left, ORIGIN);
    allow(&right, ORIGIN);

    let mut active = Vec::new();
    for index in 0..4 {
        let uri = format!("{ORIGIN}/{index}.png");
        assert_pending(&left, &ctx, &uri);
        let request = requests.recv_timeout(TIMEOUT).unwrap();
        assert_eq!(request.url.as_str(), uri);
        active.push(request);
    }
    let queued = format!("{ORIGIN}/queued.png");
    assert_pending(&right, &ctx, &queued);
    assert!(matches!(
        right
            .loader
            .document
            .lock()
            .unwrap()
            .images
            .get(&Url::parse(&queued).unwrap()),
        Some(ImageState::Queued)
    ));
    assert!(matches!(requests.try_recv(), Err(TryRecvError::Empty)));

    let completed = active.pop().unwrap();
    let completed_uri = completed.url.clone();
    assert!(!completed.finish(Ok(image(1))));
    wait_for_image(&left, &ctx, completed_uri.as_str(), 1);
    assert_pending(&right, &ctx, &queued);
    let fifth = requests.recv_timeout(TIMEOUT).unwrap();
    assert_eq!(fifth.url.as_str(), queued);
    active.push(fifth);

    left.clear();
    right.clear();
    for request in active {
        assert!(request.finish(Ok(image(1))));
    }
    assert_eq!(left.loader.byte_size() + right.loader.byte_size(), 0);
}

#[test]
fn evicted_page_cannot_deliver_a_late_texture_to_its_reopened_url() {
    let ctx = Context::default();
    let (download, requests) = controlled_downloads();
    let images = RemoteImages::new(download);
    allow(&images, ORIGIN);
    let uri = format!("{ORIGIN}/shared.png");
    assert_pending(&images, &ctx, &uri);
    let old = requests.recv_timeout(TIMEOUT).unwrap();
    let old_worker = match &images.loader.document.lock().unwrap().images[&old.url] {
        ImageState::Loading(task) => Arc::downgrade(&task.cancelled),
        _ => panic!("旧页图片应已开始下载"),
    };

    images.retain_pages(std::iter::empty());
    assert_pending(&images, &ctx, &uri);
    let new = requests.recv_timeout(TIMEOUT).unwrap();
    assert!(old.finish(Ok(image(2))));
    wait_until(|| old_worker.strong_count() == 0);
    assert_pending(&images, &ctx, &uri);
    assert_eq!(images.loader.byte_size(), 0);

    assert!(!new.finish(Ok(image(3))));
    wait_for_image(&images, &ctx, &uri, 3);
}

#[test]
fn redirect_requires_the_new_origin_before_the_request_can_resume() {
    let ctx = Context::default();
    let (download, requests) = controlled_downloads();
    let images = RemoteImages::new(download);
    let redirected = "https://cdn.example";
    let uri = format!("{ORIGIN}/redirect.png");
    allow(&images, ORIGIN);
    assert_pending(&images, &ctx, &uri);
    let first = requests.recv_timeout(TIMEOUT).unwrap();
    assert_eq!(first.allowed, BTreeSet::from([ORIGIN.to_owned()]));
    assert!(!first.finish(Err(FetchError::Origin(redirected.into()))));
    wait_until(|| matches!(load(&images, &ctx, &uri), Err(LoadError::Loading(_))));
    assert!(matches!(requests.try_recv(), Err(TryRecvError::Empty)));

    allow(&images, redirected);
    assert_pending(&images, &ctx, &uri);
    let retry = requests.recv_timeout(TIMEOUT).unwrap();
    assert_eq!(retry.url.as_str(), uri);
    assert_eq!(
        retry.allowed,
        BTreeSet::from([ORIGIN.to_owned(), redirected.to_owned()])
    );
    assert!(!retry.finish(Ok(image(4))));
    wait_for_image(&images, &ctx, &uri, 4);
}
