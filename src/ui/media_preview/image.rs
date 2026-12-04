use crate::ui::image_decode::ImageSource;
use eframe::egui::{self, Color32, ColorImage, Rect, TextureHandle, TextureOptions, Ui, Vec2};
use std::sync::atomic::{AtomicBool, Ordering};

// 压缩文件与展开像素分别计费，64 MiB 可容纳常见相机照片和未压缩位图。
pub(super) const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
const CHECKER_SIZE: f32 = 8.0;

/// 接收已统一为小写的文件后缀；实际解码仍核对文件内容。
pub(super) fn supports_extension(extension: &str) -> bool {
    matches!(
        extension,
        "png"
            | "apng"
            | "jpg"
            | "jpeg"
            | "jfif"
            | "gif"
            | "webp"
            | "bmp"
            | "ico"
            | "svg"
            | "tif"
            | "tiff"
    )
}

pub(super) enum ImagePreview {
    Decoded(ColorImage),
    Uploaded {
        texture: TextureHandle,
        checkerboard: TextureHandle,
        original_size: Vec2,
    },
}

impl ImagePreview {
    /// 后台解码并缩小超过显卡边长的图片，保留原始比例供窗口布局使用。
    pub(super) fn decode(
        bytes: &[u8],
        cancelled: &AtomicBool,
        max_texture_side: usize,
    ) -> Result<Self, String> {
        if max_texture_side < 2 {
            return Err("当前显卡无法创建图片纹理。".into());
        }
        let mut image = ImageSource::File.decode(bytes, cancelled)?;
        let longest = image.width().max(image.height());
        if longest > max_texture_side {
            let scaled = |side: usize| {
                ((side as u64 * max_texture_side as u64 + longest as u64 / 2) / longest as u64)
                    .max(1) as u32
            };
            let pixels = image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(
                image.width() as u32,
                image.height() as u32,
                image.as_raw(),
            )
            .ok_or("图片像素数据不完整。")?;
            let thumbnail =
                image::imageops::thumbnail(&pixels, scaled(image.width()), scaled(image.height()));
            image = ColorImage::from_rgba_premultiplied(
                [thumbnail.width() as usize, thumbnail.height() as usize],
                &thumbnail,
            )
            .with_source_size(image.source_size);
        }
        if cancelled.load(Ordering::Relaxed) {
            return Err("已取消图片加载。".into());
        }
        Ok(Self::Decoded(image))
    }

    /// 首次显示时把像素移交给纹理；后续调整窗格仅重算居中显示的矩形。
    pub(super) fn show(&mut self, ui: &mut Ui) {
        if let Self::Decoded(image) = self {
            let original_size = image.source_size;
            let texture = ui.ctx().load_texture(
                "文件预览图片",
                std::mem::take(image),
                TextureOptions::LINEAR,
            );
            // 透明方格用一张重复采样的小纹理绘制，形状数量不随图片面积增加。
            let light = Color32::from_white_alpha(18);
            let dark = Color32::from_black_alpha(20);
            let checkerboard = ui.ctx().load_texture(
                "图片透明背景",
                ColorImage::new([2, 2], vec![light, dark, dark, light]),
                TextureOptions::NEAREST_REPEAT,
            );
            *self = Self::Uploaded {
                texture,
                checkerboard,
                original_size,
            };
        }
        if let Self::Uploaded {
            texture,
            checkerboard,
            original_size,
        } = self
        {
            let bounds = ui.available_rect_before_wrap();
            if !bounds.is_positive() {
                return;
            }
            let scale = (bounds.size() / *original_size).min_elem().min(1.0);
            let rect = Rect::from_center_size(bounds.center(), *original_size * scale);
            let uv = |size: Vec2| Rect::from_min_size(egui::Pos2::ZERO, size);
            ui.painter().image(
                checkerboard.id(),
                rect,
                uv(rect.size() / (2.0 * CHECKER_SIZE)),
                Color32::WHITE,
            );
            ui.painter()
                .image(texture.id(), rect, uv(Vec2::splat(1.0)), Color32::WHITE);
            ui.allocate_rect(bounds, egui::Sense::hover());
        }
    }
}

#[cfg(test)]
mod tests;
