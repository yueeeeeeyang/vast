//! 压缩字节数无法约束展开后的内存，文件和远程图片共用像素检查，再解码首帧。

mod svg;
mod webp;

use eframe::egui::ColorImage;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};
use std::{
    io::Cursor,
    sync::atomic::{AtomicBool, Ordering},
};

const REMOTE_MAX_PIXELS: u64 = 16_000_000;
const FILE_MAX_PIXELS: u64 = 32_000_000;
const PIXEL_LIMIT: &str = "图片所需的像素超过预览上限。";
const INVALID_IMAGE: &str = "图片格式或数据无效。";

// 第三方错误可能直接包含服务器提供的属性值，界面只展示本地生成的错误原因。
fn decode_error<E>(_: E) -> String {
    INVALID_IMAGE.into()
}

fn check_cancelled(cancelled: &AtomicBool) -> Result<(), String> {
    if cancelled.load(Ordering::Relaxed) {
        Err("已取消图片加载。".into())
    } else {
        Ok(())
    }
}

/// 动画合成和纹理都要按完整画布计费，即使一帧只更新一个很小的矩形。
fn check_pixels(width: u32, height: u32, frames: u64, limit: u64) -> Result<u64, String> {
    let pixels = u64::from(width) * u64::from(height);
    if pixels == 0 || frames == 0 {
        return Err(INVALID_IMAGE.into());
    }
    if pixels > limit / frames {
        return Err(PIXEL_LIMIT.into());
    }
    Ok(pixels * frames)
}

#[derive(Clone, Copy)]
pub(super) enum ImageSource {
    Remote,
    File,
}

impl ImageSource {
    fn pixel_limit(self) -> u64 {
        match self {
            Self::Remote => REMOTE_MAX_PIXELS,
            Self::File => FILE_MAX_PIXELS,
        }
    }

    /// 解码首帧，只接受当前来源允许的格式。损坏、超限或取消时返回中文原因。
    pub(super) fn decode(self, bytes: &[u8], cancelled: &AtomicBool) -> Result<ColorImage, String> {
        self.decode_with_limit(bytes, cancelled, self.pixel_limit())
    }

    fn decode_with_limit(
        self,
        bytes: &[u8],
        cancelled: &AtomicBool,
        limit: u64,
    ) -> Result<ColorImage, String> {
        check_cancelled(cancelled)?;
        let Ok(format) = image::guess_format(bytes) else {
            return svg::decode(bytes, cancelled, limit, self);
        };
        match format {
            ImageFormat::Gif => {
                let mut options = gif::DecodeOptions::new();
                options.skip_frame_decoding(true);
                options.check_frame_consistency(true);
                let mut reader = options.read_info(bytes).map_err(decode_error)?;
                let (width, height) = (u32::from(reader.width()), u32::from(reader.height()));
                check_pixels(width, height, 1, limit)?;
                let mut frames = 0;
                while reader.next_frame_info().map_err(decode_error)?.is_some() {
                    check_cancelled(cancelled)?;
                    frames += 1;
                    check_pixels(width, height, frames, limit)?;
                    // GIF 的静态解码只合成第一帧；已验证其子矩形落在画布内即可。
                    if matches!(self, Self::File) {
                        break;
                    }
                }
            }
            ImageFormat::Png => check_png(bytes, cancelled, limit, self)?,
            ImageFormat::WebP => webp::check(bytes, cancelled, limit, self)?,
            ImageFormat::Jpeg => {}
            ImageFormat::Bmp | ImageFormat::Ico | ImageFormat::Tiff
                if matches!(self, Self::File) => {}
            _ => return Err("不支持此图片格式。".into()),
        }
        check_cancelled(cancelled)?;
        let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
        let mut limits = Limits::default();
        // PNG 每个像素最多四个 16 位通道。另为解码器保留同量的临时空间。
        limits.max_alloc = Some(self.pixel_limit() * 16);
        reader.limits(limits);
        let mut decoder = reader.into_decoder().map_err(decode_error)?;
        let (width, height) = decoder.dimensions();
        check_pixels(width, height, 1, limit)?;
        check_cancelled(cancelled)?;
        let orientation = if matches!(self, Self::File) {
            Some(decoder.orientation().map_err(decode_error)?)
        } else {
            None
        };
        let mut image = DynamicImage::from_decoder(decoder).map_err(decode_error)?;
        if let Some(orientation) = orientation {
            image.apply_orientation(orientation);
        }
        let rgba = image.into_rgba8();
        check_cancelled(cancelled)?;
        Ok(ColorImage::from_rgba_unmultiplied(
            [rgba.width() as usize, rgba.height() as usize],
            &rgba,
        ))
    }
}

/// 逐块跳过压缩数据，按实际帧控制块计数。独立默认图也需要一份完整画布。
fn check_png(
    bytes: &[u8],
    cancelled: &AtomicBool,
    limit: u64,
    source: ImageSource,
) -> Result<(), String> {
    let mut chunks = bytes.get(8..).ok_or(INVALID_IMAGE)?;
    let mut dimensions = None;
    let mut declared_frames = None;
    let mut frames = 0;
    let mut has_pixels = false;
    let mut separate_default = false;
    while let Some(header) = chunks.get(..8) {
        check_cancelled(cancelled)?;
        let len = u32::from_be_bytes(header[..4].try_into().unwrap()) as usize;
        let body = &chunks[8..];
        let payload = body.get(..len).ok_or(INVALID_IMAGE)?;
        chunks = body
            .get(len..)
            .and_then(|rest| rest.get(4..))
            .ok_or(INVALID_IMAGE)?;
        if dimensions.is_none() && &header[4..8] != b"IHDR" {
            return Err(INVALID_IMAGE.into());
        }
        match &header[4..8] {
            b"IHDR" if payload.len() == 13 && dimensions.is_none() => {
                let width = u32::from_be_bytes(payload[..4].try_into().unwrap());
                let height = u32::from_be_bytes(payload[4..8].try_into().unwrap());
                check_pixels(width, height, 1, limit)?;
                // 静态解码器只读默认画面，并自行检查首帧的偏移和尺寸是否越过 IHDR 画布。
                if matches!(source, ImageSource::File) {
                    return Ok(());
                }
                dimensions = Some((width, height));
            }
            b"acTL" if payload.len() == 8 && !has_pixels && declared_frames.is_none() => {
                let count = u64::from(u32::from_be_bytes(payload[..4].try_into().unwrap()));
                let (width, height) = dimensions.ok_or(INVALID_IMAGE)?;
                check_pixels(width, height, count, limit)?;
                declared_frames = Some(count);
            }
            b"fcTL" if payload.len() == 26 && declared_frames.is_some() => {
                let (width, height) = dimensions.ok_or(INVALID_IMAGE)?;
                let frame_word = |offset: usize| {
                    u32::from_be_bytes(payload[offset..offset + 4].try_into().unwrap())
                };
                let (frame_width, frame_height) = (frame_word(4), frame_word(8));
                if frame_width == 0
                    || frame_height == 0
                    || frame_word(12)
                        .checked_add(frame_width)
                        .is_none_or(|right| right > width)
                    || frame_word(16)
                        .checked_add(frame_height)
                        .is_none_or(|bottom| bottom > height)
                {
                    return Err(INVALID_IMAGE.into());
                }
                frames += 1;
                check_pixels(width, height, frames + u64::from(separate_default), limit)?;
            }
            b"IDAT" if !has_pixels => {
                has_pixels = true;
                separate_default = declared_frames.is_some() && frames == 0;
            }
            b"IEND" if has_pixels && declared_frames.unwrap_or(0) == frames => return Ok(()),
            b"IHDR" | b"acTL" | b"fcTL" | b"IEND" => return Err(INVALID_IMAGE.into()),
            _ => {}
        }
    }
    Err(INVALID_IMAGE.into())
}

#[cfg(test)]
mod tests;
