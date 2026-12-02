//! 图片加载器属于整个 egui 窗口；只有最后一份仍在使用的源页离开时才释放对应资源。

use std::{collections::BTreeSet, sync::Arc};

use eframe::egui::{Context, Id, Image};

pub(super) type ImageUris = BTreeSet<String>;

/// 与 CommonMarkViewer 的隐式文件协议保持一致，保证未保存文档中的相对图片也能释放。
pub(super) fn image_uri(destination: &str) -> String {
    if destination.contains("://") || destination.starts_with("data:") {
        destination.to_owned()
    } else {
        format!("file://{destination}")
    }
}

#[derive(Default)]
pub(super) struct PreviewImages {
    context: Option<Context>,
    pages: Vec<Arc<ImageUris>>,
}

impl PreviewImages {
    /// 页与解析版本不变时只比较共享指针，每一帧无需重新遍历图片。
    pub(super) fn update<'a>(
        &mut self,
        ctx: &Context,
        pages: impl Iterator<Item = &'a Arc<ImageUris>> + Clone,
    ) -> bool {
        let pages = pages.filter(|uris| !uris.is_empty());
        if self
            .pages
            .iter()
            .map(Arc::as_ptr)
            .eq(pages.clone().map(Arc::as_ptr))
        {
            return false;
        }
        let next: Vec<_> = pages.cloned().collect();
        fn unique_uris(pages: &[Arc<ImageUris>]) -> BTreeSet<&str> {
            pages
                .iter()
                .flat_map(|page| page.iter().map(String::as_str))
                .collect()
        }
        let previous_uris = unique_uris(&self.pages);
        let next_uris = unique_uris(&next);
        // 各窗格共用窗口的加载器。只有最后一个显示该图片的预览离开时，才能释放解码和纹理。
        let unused = ctx.data_mut(|memory| {
            let references = |uri: &str| Id::new(("Markdown 图片引用", uri));
            for uri in next_uris.difference(&previous_uris) {
                *memory.get_temp_mut_or_default::<usize>(references(uri)) += 1;
            }
            let mut unused = Vec::new();
            for uri in previous_uris.difference(&next_uris) {
                let id = references(uri);
                let count = memory.get_temp_mut_or_default::<usize>(id);
                if *count > 1 {
                    *count -= 1;
                } else {
                    memory.remove::<usize>(id);
                    unused.push(*uri);
                }
            }
            unused
        });
        for uri in unused {
            ctx.forget_image(uri);
            // 当前解码器展示 GIF/WebP 的首帧，egui 为纹理使用带帧号的独立 URI。
            let image = Image::from_uri(uri);
            if let Some(frame) = image.source(ctx).uri()
                && frame != uri
            {
                ctx.forget_image(frame);
            }
        }
        self.context = (!next.is_empty()).then(|| ctx.clone());
        self.pages = next;
        true
    }
}

impl Drop for PreviewImages {
    fn drop(&mut self) {
        if let Some(ctx) = self.context.take() {
            self.update(&ctx, std::iter::empty());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{self, load::BytesLoader};
    use egui_commonmark::{CommonMarkCache, CommonMarkViewer};

    #[test]
    fn closing_one_preview_preserves_images_referenced_by_another() {
        let ctx = Context::default();
        let shared = "bytes://共享.png";
        let unique = "bytes://单独.png";
        for uri in [shared, unique] {
            ctx.include_bytes(uri, b"image".as_slice());
        }
        let mut left = PreviewImages::default();
        let mut right = PreviewImages::default();
        let first = Arc::new(ImageUris::from([shared.into(), unique.into()]));
        let second = Arc::new(ImageUris::from([shared.into()]));
        left.update(&ctx, [&first].into_iter());
        right.update(&ctx, [&second].into_iter());
        drop(left);
        assert!(ctx.try_load_bytes(unique).is_err());
        assert!(ctx.try_load_bytes(shared).is_ok());
        drop(right);
        assert!(ctx.try_load_bytes(shared).is_err());
    }

    #[test]
    fn page_eviction_and_preview_close_release_only_unused_image_caches() {
        let ctx = Context::default();
        let shared = "bytes://shared.svg";
        let unique = "bytes://first.svg";
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8"/></svg>"#;
        for uri in [shared, unique] {
            ctx.include_bytes(uri, svg.as_slice());
        }
        let mut images = PreviewImages::default();
        let first = Arc::new(ImageUris::from([unique.into(), shared.into()]));
        let second = Arc::new(ImageUris::from([shared.into()]));
        images.update(&ctx, [&first, &second].into_iter());
        let _output = ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                CommonMarkViewer::new().show(
                    ui,
                    &mut CommonMarkCache::default(),
                    &format!("![甲]({unique}) ![乙]({shared})"),
                );
            });
        });
        let loaders = ctx.loaders();
        let sizes = || {
            [
                loaders.include.byte_size(),
                loaders.image.lock().iter().map(|l| l.byte_size()).sum(),
                loaders.texture.lock().iter().map(|l| l.byte_size()).sum(),
            ]
        };
        assert!(sizes().into_iter().all(|size| size > 0));
        let both = sizes();
        images.update(&ctx, [&second].into_iter());
        assert!(ctx.try_load_bytes(unique).is_err());
        assert!(ctx.try_load_bytes(shared).is_ok());
        assert_eq!(sizes().map(|size| size * 2), both);
        drop(images);
        assert_eq!(sizes(), [0; 3]);
    }

    #[test]
    fn first_frame_key_and_base_key_are_forgotten_together() {
        let ctx = Context::default();
        let uri = "bytes://首帧.webp";
        let frame = format!("{uri}#0");
        ctx.include_bytes(uri, b"base".as_slice());
        ctx.include_bytes(frame.clone(), b"frame".as_slice());
        let mut images = PreviewImages::default();
        let page = Arc::new(ImageUris::from([uri.into()]));
        images.update(&ctx, [&page].into_iter());
        images.update(&ctx, std::iter::empty());
        assert!(ctx.try_load_bytes(uri).is_err());
        assert!(ctx.try_load_bytes(&frame).is_err());
    }
}
