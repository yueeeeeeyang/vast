//! Windows 的 SVG 外部资源解析器会直接访问文件系统，必须在访问前区分本机和网络路径。

use eframe::egui::{
    ColorImage, Context,
    load::{
        BytesLoadResult, BytesLoader, BytesPoll, ImageLoadResult, ImageLoader, ImagePoll,
        LoadError, SizeHint,
    },
};
use resvg::usvg;
use std::{
    collections::HashMap,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

const NETWORK_RESOURCE: &str = "SVG 不支持引用网络共享或非本机资源。";
const LOCAL_IMAGE_REQUIRED: &str = "预览图片只允许读取本机文件。";

/// 在第一次绘制 Markdown 前安装。其他格式及内嵌图片的原始字节仍由已有加载器提供。
pub(super) fn install(ctx: &Context) {
    if !ctx.is_loader_installed(LocalSvg::ID) {
        egui_extras::install_image_loaders(ctx);
        ctx.add_bytes_loader(Arc::new(LocalFiles::default()));
        ctx.add_image_loader(Arc::new(LocalSvg::default()));
    }
}

/// 仅在文件交给原有字节加载器之前检查。等待读盘期间复用判断，随字节缓存一起淘汰。
#[derive(Default)]
struct LocalFiles {
    checked: Mutex<HashMap<String, bool>>,
}

impl BytesLoader for LocalFiles {
    fn id(&self) -> &str {
        eframe::egui::generate_loader_id!(LocalFiles)
    }

    fn load(&self, _: &Context, uri: &str) -> BytesLoadResult {
        let path = uri.strip_prefix("file://").ok_or(LoadError::NotSupported)?;
        let mut checked = self.checked.lock().expect("本机图片路径缓存锁已损坏");
        let permitted = if let Some(&permitted) = checked.get(path) {
            permitted
        } else {
            let permitted = permits_file(path, native_path(path));
            checked.insert(path.to_owned(), permitted);
            permitted
        };
        if permitted {
            // 此处只做范围检查，实际读取、异步唤醒及字节缓存继续由 FileLoader 负责。
            Err(LoadError::NotSupported)
        } else {
            Err(LoadError::Loading(LOCAL_IMAGE_REQUIRED.into()))
        }
    }

    fn forget(&self, uri: &str) {
        if let Some(path) = uri.strip_prefix("file://") {
            self.checked
                .lock()
                .expect("本机图片路径缓存锁已损坏")
                .remove(path);
        }
    }

    fn forget_all(&self) {
        self.checked
            .lock()
            .expect("本机图片路径缓存锁已损坏")
            .clear();
    }

    fn byte_size(&self) -> usize {
        self.checked
            .lock()
            .expect("本机图片路径缓存锁已损坏")
            .keys()
            .map(String::len)
            .sum()
    }
}

/// 文件名与 SVG 基准目录须使用和上游 FileLoader 一致的 file:///C:/ 处理方式。
fn native_path(path: &str) -> &Path {
    Path::new(if cfg!(windows) {
        path.trim_start_matches('/')
    } else {
        path
    })
}

fn permits_file(href: &str, path: &Path) -> bool {
    if has_network_syntax(href) {
        return false;
    }
    #[cfg(windows)]
    {
        on_local_disk(path, 32)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        true
    }
}

struct Rendered {
    size: SizeHint,
    image: Result<Arc<ColorImage>, String>,
}

/// 纹理层会分别缓存各个绘制尺寸，解码层只需保留最近尺寸，避免拖动窗口时累计位图。
#[derive(Default)]
struct LocalSvg {
    images: Mutex<HashMap<String, Rendered>>,
}

impl LocalSvg {
    const ID: &str = eframe::egui::generate_loader_id!(LocalSvg);
}

pub(super) fn has_network_syntax(href: &str) -> bool {
    let bytes = href.as_bytes();
    let separators = |prefix: &[u8]| prefix.iter().all(|byte| matches!(byte, b'/' | b'\\'));
    let disk_path = |path: &[u8]| {
        path.len() >= 3
            && path[0].is_ascii_alphabetic()
            && path[1] == b':'
            && separators(&path[2..3])
    };
    // Windows 有时为本机绝对路径加长路径前缀。设备命名空间的其他形式不能直接放行。
    if let Some(tail) = href.strip_prefix(r"\\?\") {
        return !disk_path(tail.as_bytes());
    }
    bytes.get(..2).is_some_and(separators) || (href.contains("://") && !disk_path(bytes))
}

#[cfg(windows)]
fn on_local_disk(path: &Path, links_left: usize) -> bool {
    use std::{
        fs,
        os::windows::fs::MetadataExt,
        path::{Component, PathBuf, Prefix},
    };
    use windows_sys::Win32::{
        Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, GetDriveTypeW},
        System::WindowsProgramming::{DRIVE_CDROM, DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOVABLE},
    };

    let Ok(path) = std::path::absolute(path) else {
        return false;
    };
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    let (Prefix::Disk(drive) | Prefix::VerbatimDisk(drive)) = prefix.kind() else {
        return false;
    };
    let root = [u16::from(drive), u16::from(b':'), u16::from(b'\\'), 0];
    // 传入以 NUL 结尾的盘符根路径，先排除映射网络盘，再逐级读取本机元数据。
    if !matches!(
        unsafe { GetDriveTypeW(root.as_ptr()) },
        DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_CDROM | DRIVE_RAMDISK
    ) {
        return false;
    }
    let mut part = PathBuf::new();
    for component in path.components() {
        part.push(component);
        if let Component::Normal(_) = component {
            let metadata = match fs::symlink_metadata(&part) {
                Ok(metadata) => metadata,
                // 已确认父目录是本机路径，缺失的文件沿用原解码器的报错。
                Err(error) => return error.kind() == std::io::ErrorKind::NotFound,
            };
            if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                let Some(parent) = part.parent() else {
                    return false;
                };
                let Ok(target) = fs::read_link(&part) else {
                    return false;
                };
                if links_left == 0 || !on_local_disk(&parent.join(target), links_left - 1) {
                    return false;
                }
            }
        }
    }
    true
}

fn render(uri: &str, bytes: &[u8], size: SizeHint) -> Result<Arc<ColorImage>, String> {
    let blocked = AtomicBool::new(false);
    let default_resolver = usvg::ImageHrefResolver::default_string_resolver();
    let options = usvg::Options {
        resources_dir: uri
            .strip_prefix("file://")
            .and_then(|path| native_path(path).parent())
            .map(Path::to_owned),
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_string: Box::new(|href, options| {
                if permits_file(href, &options.get_abs_path(Path::new(href))) {
                    default_resolver(href, options)
                } else {
                    blocked.store(true, Ordering::Relaxed);
                    None
                }
            }),
            ..Default::default()
        },
        ..Default::default()
    };
    let image = egui_extras::image::load_svg_bytes_with_size(bytes, size, &options);
    if blocked.load(Ordering::Relaxed) {
        return Err(NETWORK_RESOURCE.into());
    }
    image
        .map(Arc::new)
        .map_err(|_| "无法解析 SVG 图片。".into())
}

impl ImageLoader for LocalSvg {
    fn id(&self) -> &str {
        Self::ID
    }

    fn load(&self, ctx: &Context, uri: &str, size: SizeHint) -> ImageLoadResult {
        let embedded_svg = uri.get(.."data:image/svg+xml".len()).is_some_and(|prefix| {
            prefix.eq_ignore_ascii_case("data:image/svg+xml")
                && matches!(uri.as_bytes().get(prefix.len()), Some(b';' | b','))
        });
        // 默认 SVG 加载器按后缀选择，必须覆盖它能接受的全部 URI，才能防止后续回退。
        if !embedded_svg && !uri.ends_with(".svg") {
            return Err(LoadError::NotSupported);
        }
        let mut images = self.images.lock().expect("本地 SVG 缓存锁已损坏");
        if let Some(entry) = images.get(uri)
            && entry.size == size
        {
            return entry
                .image
                .clone()
                .map(|image| ImagePoll::Ready { image })
                .map_err(LoadError::Loading);
        }
        let bytes = match ctx.try_load_bytes(uri)? {
            BytesPoll::Ready { bytes, .. } => bytes,
            BytesPoll::Pending { size } => return Ok(ImagePoll::Pending { size }),
        };
        let image = render(uri, &bytes, size);
        images.insert(
            uri.to_owned(),
            Rendered {
                size,
                image: image.clone(),
            },
        );
        image
            .map(|image| ImagePoll::Ready { image })
            .map_err(LoadError::Loading)
    }

    fn forget(&self, uri: &str) {
        self.images
            .lock()
            .expect("本地 SVG 缓存锁已损坏")
            .remove(uri);
    }

    fn forget_all(&self) {
        self.images.lock().expect("本地 SVG 缓存锁已损坏").clear();
    }

    fn byte_size(&self) -> usize {
        self.images
            .lock()
            .expect("本地 SVG 缓存锁已损坏")
            .values()
            .map(|entry| {
                entry.image.as_ref().map_or_else(String::len, |image| {
                    image.pixels.len() * size_of::<eframe::egui::Color32>()
                })
            })
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::Color32;

    const RED: &str = "<svg xmlns='http://www.w3.org/2000/svg' width='4' height='3'><rect width='4' height='3' fill='red'/></svg>";

    fn containing(href: &str) -> String {
        format!(
            "<svg xmlns='http://www.w3.org/2000/svg' xmlns:xlink='http://www.w3.org/1999/xlink' width='4' height='3'><image width='4' height='3' xlink:href='{href}'/></svg>"
        )
    }

    #[test]
    fn only_drive_and_local_paths_reach_the_file_resolver() {
        for path in [
            r"\\host\share\image.svg",
            "//host/share/image.svg",
            r"\\?\UNC\host\share",
            r"\\.\device",
            "file://host/share/image.svg",
        ] {
            assert!(has_network_syntax(path));
        }
        for path in [
            r"C:\images\photo.svg",
            r"\\?\C:\images\photo.svg",
            "D:/images/photo.svg",
            "images/photo.svg",
        ] {
            assert!(!has_network_syntax(path));
        }
    }

    #[test]
    fn local_and_embedded_svg_references_preserve_pixels_and_scaling() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("part.svg"), RED).unwrap();
        let uri = format!("file://{}", dir.path().join("main.svg").display());
        let encoded =
            percent_encoding::utf8_percent_encode(RED, percent_encoding::NON_ALPHANUMERIC);
        for source in [
            containing("part.svg"),
            containing(&format!("data:image/svg+xml,{encoded}")),
        ] {
            let image = render(&uri, source.as_bytes(), SizeHint::Width(8)).unwrap();
            assert_eq!(image.size, [8, 6]);
            assert_eq!(image.source_size, eframe::egui::vec2(4.0, 3.0));
            assert!(image.pixels.iter().all(|pixel| *pixel == Color32::RED));
        }
    }

    #[test]
    fn top_level_files_use_the_same_check_and_evict_decisions_with_the_file() {
        let loader = LocalFiles::default();
        let ctx = Context::default();
        let file = tempfile::NamedTempFile::new().unwrap();
        let path = format!("file://{}", file.path().display());
        for _ in 0..2 {
            assert!(matches!(
                loader.load(&ctx, &path),
                Err(LoadError::NotSupported)
            ));
        }
        assert_eq!(loader.checked.lock().unwrap().len(), 1);
        // 直接调用范围检查器，没有文件加载器参与，测试不会访问网络。
        let shared = "file:////example.invalid/share";
        assert!(
            matches!(loader.load(&ctx, shared), Err(LoadError::Loading(message)) if message == LOCAL_IMAGE_REQUIRED)
        );
        assert_eq!(loader.checked.lock().unwrap().len(), 2);
        loader.forget(shared);
        assert_eq!(loader.checked.lock().unwrap().len(), 1);
        loader.forget_all();
        assert_eq!(loader.byte_size(), 0);
    }

    #[test]
    fn installed_loader_owns_supported_svg_errors_sizes_and_eviction() {
        let ctx = Context::default();
        install(&ctx);
        install(&ctx);
        let id_count = ctx
            .loaders()
            .image
            .lock()
            .iter()
            .filter(|loader| loader.id() == LocalSvg::ID)
            .count();
        assert_eq!(id_count, 1);
        let uri = "bytes://drawing.svg";
        ctx.include_bytes(uri, RED.as_bytes());
        let read = |size| match ctx.try_load_image(uri, SizeHint::Width(size)).unwrap() {
            ImagePoll::Ready { image } => image,
            ImagePoll::Pending { .. } => panic!("内存图像应可直接显示"),
        };
        let small = read(4);
        assert!(Arc::ptr_eq(&small, &read(4)));
        assert_eq!(read(8).size, [8, 6]);
        ctx.forget_image(uri);
        ctx.include_bytes(uri, containing("unknown://fixture").into_bytes());
        assert!(matches!(ctx.try_load_image(uri, SizeHint::Width(8)),
            Err(LoadError::Loading(message)) if message == NETWORK_RESOURCE));
        let data = "data:image/svg+xml,fixture";
        ctx.include_bytes(data, RED.as_bytes());
        assert!(matches!(ctx.try_load_image(data, SizeHint::Width(4)),
            Ok(ImagePoll::Ready { image }) if image.pixels[0] == Color32::RED));
    }
}
