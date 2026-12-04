//! 授权与纹理由打开的文档持有；只有该文档正在绘制时，CommonMark 才能访问它的远程图片。
mod http;
#[cfg(any(windows, test))]
mod local_svg;
mod slots;
#[cfg(test)]
mod tests;

use crate::ui::image_decode::ImageSource;
use eframe::egui::{
    self, ColorImage, Context, Id, TextureHandle, TextureOptions, Ui,
    load::{LoadError, SizeHint, TextureLoadResult, TextureLoader, TexturePoll},
};
use http::FetchError;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
    time::Duration,
};
use tokio::sync::Semaphore;
use url::Url;

const QUEUE_INTERVAL: Duration = Duration::from_millis(100);
type Download =
    dyn Fn(&Url, &BTreeSet<String>, &AtomicBool) -> Result<ColorImage, FetchError> + Send + Sync;

pub(super) struct RemoteImages {
    loader: Arc<DocumentLoader>,
}

struct DocumentLoader {
    document: Mutex<DocumentImages>,
    download: Arc<Download>,
}

struct PreviewScope {
    ctx: Context,
    loader: Arc<dyn TextureLoader + Send + Sync>,
}

impl Drop for PreviewScope {
    fn drop(&mut self) {
        self.ctx
            .loaders()
            .texture
            .lock()
            .retain(|entry| !Arc::ptr_eq(entry, &self.loader));
    }
}

#[derive(Default)]
struct DocumentImages {
    allowed: Arc<BTreeSet<String>>,
    images: BTreeMap<Url, ImageState>,
}

enum ImageState {
    NeedsPermission(String),
    Queued,
    Loading(DownloadTask),
    Ready(TextureHandle),
    Failed(String),
}

struct DownloadTask {
    cancelled: Arc<AtomicBool>,
    result: Receiver<Result<ColorImage, FetchError>>,
}

impl Drop for DownloadTask {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

impl Default for RemoteImages {
    fn default() -> Self {
        Self::new(Arc::new(download_image))
    }
}

impl RemoteImages {
    fn new(download: Arc<Download>) -> Self {
        Self {
            loader: Arc::new(DocumentLoader {
                document: Mutex::default(),
                download,
            }),
        }
    }

    /// 预览关闭时撤回排队和下载，当前文档已经授予的来源仍可在下次阅读时使用。
    pub(super) fn clear(&self) {
        self.loader
            .document
            .lock()
            .expect("远程图片状态锁已损坏")
            .images
            .clear();
    }

    /// 源页被淘汰或编辑时释放其任务和纹理；不同文档对相同网址也各自核对权限。
    pub(super) fn retain_pages<'a>(&self, uris: impl Iterator<Item = &'a str>) {
        let mut document = self.loader.document.lock().expect("远程图片状态锁已损坏");
        if !document.images.is_empty() {
            let retained: BTreeSet<_> = uris.filter_map(remote_url).collect();
            document.images.retain(|url, _| retained.contains(url));
        }
    }

    /// 仅授权按钮旁实际列出的来源。新的来源及重定向目标在下一次确认前保持停用。
    pub(super) fn controls(&self, ui: &mut Ui) {
        let mut document = self.loader.document.lock().expect("远程图片状态锁已损坏");
        let waiting: BTreeSet<_> = document
            .images
            .values()
            .filter_map(|state| match state {
                ImageState::NeedsPermission(origin) if !document.allowed.contains(origin) => {
                    Some(origin.clone())
                }
                _ => None,
            })
            .collect();
        if waiting.is_empty() {
            return;
        }
        ui.label("此文档的远程图片来自");
        egui::ScrollArea::vertical()
            .id_salt("远程图片来源")
            .max_height(68.0)
            .show(ui, |ui| {
                for origin in &waiting {
                    ui.label(origin);
                }
            });
        // 按下到松开期间若发现新来源，需要重新点击更新后的列表。
        if ui
            .push_id(&waiting, |ui| ui.button("允许此文档加载远程图片"))
            .inner
            .clicked()
        {
            Arc::make_mut(&mut document.allowed).extend(waiting);
            ui.ctx().request_repaint();
        }
    }

    /// CommonMark 使用窗口的加载器栈；将文档加载器限于本次同步排版，先于通用纹理缓存检查授权。
    pub(super) fn paint<R>(&self, ui: &mut Ui, paint: impl FnOnce(&mut Ui) -> R) -> R {
        #[cfg(windows)]
        local_svg::install(ui.ctx());
        let scope = PreviewScope {
            ctx: ui.ctx().clone(),
            loader: self.loader.clone(),
        };
        scope.ctx.add_texture_loader(scope.loader.clone());
        paint(ui)
    }
}

#[cfg(test)]
impl super::MarkdownView {
    /// 窗格交互测试替换传输，继续通过真实来源授权、缓存和纹理上传路径。
    pub(in crate::ui) fn set_image_loader(
        &mut self,
        load: impl Fn(&Url) -> Result<ColorImage, String> + Send + Sync + 'static,
    ) {
        self.remote = RemoteImages::new(Arc::new(move |url, _, _| {
            load(url).map_err(FetchError::Failed)
        }));
    }
}

fn remote_url(uri: &str) -> Option<Url> {
    let (scheme, _) = uri.split_once(':')?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let mut url = Url::parse(uri).ok()?;
    // 片段不会发送至服务器，egui 还会给 GIF/WebP 的显示地址追加帧号。
    url.set_fragment(None);
    Some(url)
}

/// 同时约束各窗格的后台线程和各独立窗口进程的下载；取消排队时无需等待网络名额。
fn download_image(
    url: &Url,
    allowed: &BTreeSet<String>,
    cancelled: &AtomicBool,
) -> Result<ColorImage, FetchError> {
    let _slot = loop {
        if cancelled.load(Ordering::Relaxed) {
            return Err(FetchError::Failed("已取消远程图片加载。".into()));
        }
        if let Some(slot) = slots::try_acquire()
            .map_err(|e| FetchError::Failed(format!("无法取得图片下载名额：{e}")))?
        {
            break slot;
        }
        thread::sleep(QUEUE_INTERVAL);
    };
    let bytes = http::fetch(url, allowed, cancelled)?;
    ImageSource::Remote
        .decode(&bytes, cancelled)
        .map_err(FetchError::Failed)
}

impl DocumentLoader {
    /// 窗口内没有空闲工作线程时只保留排队状态，下一轮排版再尝试。
    fn start(&self, ctx: &Context, url: Url, allowed: Arc<BTreeSet<String>>) -> ImageState {
        let workers = ctx.data_mut(|memory| {
            memory
                .get_temp_mut_or_insert_with(Id::new("Markdown 图片并发"), || {
                    Arc::new(Semaphore::new(slots::MAX_DOWNLOADS))
                })
                .clone()
        });
        if let Ok(permit) = workers.try_acquire_owned() {
            let download = self.download.clone();
            let wake = ctx.clone();
            let (sender, result) = mpsc::channel();
            let cancelled = Arc::new(AtomicBool::new(false));
            let stop = cancelled.clone();
            match thread::Builder::new()
                .name("vast-markdown-image".into())
                .spawn(move || {
                    let image = download(&url, &allowed, &stop);
                    drop(permit);
                    if sender.send(image).is_ok() {
                        wake.request_repaint();
                    }
                }) {
                Ok(_) => ImageState::Loading(DownloadTask { cancelled, result }),
                Err(e) => ImageState::Failed(format!("无法启动图片下载：{e}")),
            }
        } else {
            ctx.request_repaint_after(QUEUE_INTERVAL);
            ImageState::Queued
        }
    }
}

impl ImageState {
    /// 仅在接收完整图片后才上传纹理。重定向申请按文档登记，与首次授权使用同一入口。
    fn poll(&mut self, ctx: &Context, options: TextureOptions) {
        if let ImageState::Loading(task) = self {
            match task.result.try_recv() {
                Ok(Ok(image)) => {
                    let maximum = ctx.input(|i| i.max_texture_side);
                    *self = if image.size.into_iter().any(|side| side > maximum) {
                        ImageState::Failed("图片边长超过设备的纹理上限。".into())
                    } else {
                        ImageState::Ready(ctx.load_texture("Markdown 远程图片", image, options))
                    };
                }
                Ok(Err(FetchError::Origin(origin))) => {
                    *self = ImageState::NeedsPermission(origin);
                    ctx.request_repaint();
                }
                Ok(Err(FetchError::Failed(message))) => *self = ImageState::Failed(message),
                Err(TryRecvError::Disconnected) => {
                    *self = ImageState::Failed("图片下载任务未返回结果。".into())
                }
                Err(TryRecvError::Empty) => {}
            }
        }
    }
}

impl TextureLoader for DocumentLoader {
    fn id(&self) -> &str {
        egui::generate_loader_id!(DocumentLoader)
    }

    fn load(
        &self,
        ctx: &Context,
        uri: &str,
        options: TextureOptions,
        _: SizeHint,
    ) -> TextureLoadResult {
        // egui 文件加载器直接打开原生路径。网络共享不能借本地文件入口绕过来源授权。
        #[cfg(windows)]
        if uri
            .strip_prefix("file://")
            .is_some_and(local_svg::has_network_syntax)
        {
            return Err(LoadError::Loading("不支持网络共享图片路径。".into()));
        }
        let url = remote_url(uri).ok_or(LoadError::NotSupported)?;
        if !url.has_host() || !url.username().is_empty() || url.password().is_some() {
            return Err(LoadError::Loading("远程图片地址不受支持。".into()));
        }
        let origin = url.origin().ascii_serialization();
        let mut document = self.document.lock().expect("远程图片状态锁已损坏");
        let allowed = document.allowed.clone();
        let state = document.images.entry(url.clone()).or_insert_with(|| {
            ctx.request_repaint();
            ImageState::NeedsPermission(origin)
        });
        if let ImageState::NeedsPermission(origin) = state
            && allowed.contains(origin)
        {
            *state = ImageState::Queued;
        }
        if matches!(state, ImageState::Queued) {
            *state = self.start(ctx, url, allowed);
        }
        state.poll(ctx, options);
        match state {
            ImageState::Ready(texture) => Ok(TexturePoll::Ready {
                texture: (&*texture).into(),
            }),
            ImageState::NeedsPermission(_) => {
                Err(LoadError::Loading("此文档尚未授权该图片来源。".into()))
            }
            ImageState::Failed(message) => Err(LoadError::Loading(message.clone())),
            _ => Ok(TexturePoll::Pending { size: None }),
        }
    }

    fn forget(&self, uri: &str) {
        if let Some(url) = remote_url(uri) {
            self.document
                .lock()
                .expect("远程图片状态锁已损坏")
                .images
                .remove(&url);
        }
    }

    fn forget_all(&self) {
        self.document
            .lock()
            .expect("远程图片状态锁已损坏")
            .images
            .clear();
    }

    fn byte_size(&self) -> usize {
        self.document
            .lock()
            .expect("远程图片状态锁已损坏")
            .images
            .values()
            .map(|state| match state {
                ImageState::Ready(texture) => texture.byte_size(),
                _ => 0,
            })
            .sum()
    }
}
