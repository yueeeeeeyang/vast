//! 后台把字体自己的字形绘制成透明样张，每个窗格持有自己的纹理。
mod specimen;

use eframe::egui;
use std::{io, sync::atomic::AtomicBool};
use ttf_parser::{Face, fonts_in_collection, name_id};

pub(super) const MAX_FILE_BYTES: u64 = 128 * 1024 * 1024;

pub(super) fn supports_extension(extension: &str) -> bool {
    ["ttf", "otf", "ttc", "otc"]
        .iter()
        .any(|suffix| extension.eq_ignore_ascii_case(suffix))
}

pub(super) struct FontPreview {
    name: String,
    glyph_count: u16,
    collection_size: Option<u32>,
    specimen: Specimen,
}

enum Specimen {
    Pixels(egui::ColorImage),
    Texture(egui::TextureHandle),
    NoOutline,
}

impl FontPreview {
    /// 在工作线程解析首个字面并绘制样张；无效的字体向打开该文件的窗格报告错误。
    pub(super) fn decode(bytes: &[u8], cancelled: &AtomicBool) -> io::Result<Self> {
        let face = Face::parse(bytes, 0).map_err(|err| {
            io::Error::new(io::ErrorKind::InvalidData, format!("无法解析字体（{err}）"))
        })?;
        let name = face
            .names()
            .into_iter()
            .filter(|name| matches!(name.name_id, name_id::FULL_NAME | name_id::FAMILY))
            .filter_map(|name| {
                // 文件内的名称会显示在窗格标题处，限制长度并剔除控制字符。
                if name.name.len() > 512 {
                    return None;
                }
                let text = name.to_string().or_else(|| {
                    name.name
                        .is_ascii()
                        .then(|| String::from_utf8_lossy(name.name).into_owned())
                })?;
                let text = text.trim();
                (!text.is_empty() && !text.chars().any(char::is_control))
                    .then(|| (name.name_id, text.to_owned()))
            })
            .max_by_key(|(id, _)| *id == name_id::FULL_NAME)
            .map_or_else(|| "字体预览".to_owned(), |(_, name)| name);
        Ok(Self {
            name,
            glyph_count: face.number_of_glyphs(),
            collection_size: fonts_in_collection(bytes),
            specimen: specimen::render(&face, cancelled)?
                .map_or(Specimen::NoOutline, Specimen::Pixels),
        })
    }

    /// 首次显示时上传白色字形掩模，随当前主题着色，离开文件即释放预览纹理。
    pub(super) fn show(&mut self, ui: &mut egui::Ui) {
        if let Specimen::Pixels(image) = &mut self.specimen {
            self.specimen = Specimen::Texture(ui.ctx().load_texture(
                "字体样张",
                std::mem::take(image),
                egui::TextureOptions::LINEAR,
            ));
        }
        egui::ScrollArea::vertical().show(ui, |ui| {
            egui::Frame::NONE.inner_margin(16).show(ui, |ui| {
                ui.heading(&self.name);
                let mut details = format!("{} 个字形", self.glyph_count);
                if let Some(size) = self.collection_size {
                    details.push_str(&format!(" · 字体集 1 / {size}"));
                }
                ui.weak(details);
                ui.add_space(14.0);
                if let Specimen::Texture(texture) = &self.specimen {
                    let size = texture.size_vec2() / specimen::PIXELS_PER_POINT;
                    ui.add(
                        egui::Image::new((texture.id(), size))
                            .max_width(ui.available_width())
                            .tint(ui.visuals().strong_text_color()),
                    );
                } else {
                    ui.label("此字面没有可供预览的轮廓样张。");
                }
            });
        });
    }
}

#[cfg(test)]
mod tests;
