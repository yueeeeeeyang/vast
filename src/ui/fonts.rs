use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

use eframe::egui::{self, FontData, FontDefinitions, FontFamily};

/// 目录树使用 14 点等宽字体，中文沿用正文的回退字形。
pub(super) fn folder_tree_font() -> egui::FontId {
    egui::FontId::monospace(14.0)
}

const HIRAGINO_SANS_GB: &str = "/System/Library/Fonts/Hiragino Sans GB.ttc";
const HIRAGINO_GLYPH_SHIFT_EM: f32 = 0.22;
const SARASA_MONO_SC: &str = "Sarasa Mono SC";
pub(super) const TREE_ICON_FONT: &str = "Seti";

/// 使用内置中西文字体，设置了 VAST_CJK_FONT 时优先使用指定字体补齐中文字形。
pub(super) fn install_fonts(ctx: &egui::Context) -> io::Result<()> {
    let path = std::env::var_os("VAST_CJK_FONT");
    install_fonts_with_override(ctx, path.as_deref().map(Path::new))
}

/// 正文优先用 JetBrains Mono，菜单和阅读视图保留比例西文字体，两者都使用更纱黑体补齐中文。
fn editor_font_definitions() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let name = "JetBrains Mono".to_owned();
    let font = FontData::from_static(include_bytes!(
        "../../assets/fonts/JetBrainsMono-Regular.ttf"
    ));
    fonts.font_data.insert(name.clone(), font.into());
    fonts
        .families
        .entry(FontFamily::Monospace)
        .or_default()
        .insert(0, name);
    register_chinese_fallback(
        &mut fonts,
        SARASA_MONO_SC,
        FontData::from_static(include_bytes!(
            "../../assets/fonts/SarasaMonoSC-Regular.ttf"
        )),
    );
    // 图标使用私用区码点，独立注册可避免正文或终端中的同码字符被替换。
    fonts.font_data.insert(
        TREE_ICON_FONT.into(),
        FontData::from_static(include_bytes!("../../assets/fonts/Seti.ttf")).into(),
    );
    fonts.families.insert(
        FontFamily::Name(TREE_ICON_FONT.into()),
        vec![TREE_ICON_FONT.into()],
    );
    fonts
}

/// 即使指定文件不可用也提交两款内置字体，同时向窗口返回具体错误。
fn install_fonts_with_override(ctx: &egui::Context, path: Option<&Path>) -> io::Result<()> {
    let mut fonts = editor_font_definitions();
    let result = path.map_or(Ok(()), |path| load_chinese_override(&mut fonts, path));
    ctx.set_fonts(fonts);
    result
}

/// 限制自定义字体的读取大小，并在交给 egui 前检查文件能否解析。
fn load_chinese_override(fonts: &mut FontDefinitions, path: &Path) -> io::Result<()> {
    const MAX_FONT_BYTES: u64 = 128 * 1024 * 1024;
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(MAX_FONT_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|err| {
            io::Error::new(
                err.kind(),
                format!("无法读取字体 {}：{err}", path.display()),
            )
        })?;
    if bytes.len() as u64 > MAX_FONT_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("字体文件 {} 超过 128 MiB。", path.display()),
        ));
    }
    ab_glyph::FontRef::try_from_slice(&bytes).map_err(|err| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("无法解析字体 {}：{err}", path.display()),
        )
    })?;
    add_chinese_fallback(fonts, path, bytes);
    Ok(())
}

/// 仅给用户指定的冬青黑体应用它所需的基线校正。
fn add_chinese_fallback(fonts: &mut FontDefinitions, path: &Path, bytes: Vec<u8>) {
    let mut fallback = FontData::from_owned(bytes);
    if path == Path::new(HIRAGINO_SANS_GB) {
        // 冬青黑体的汉字墨迹高于 egui 混排基线，按字号下移后首行笔画可完整绘制。
        fallback.tweak.y_offset_factor = HIRAGINO_GLYPH_SHIFT_EM;
    }
    register_chinese_fallback(fonts, "Vast CJK", fallback);
}

/// 把中文字体放在各字体族首选西文字体之后，以保留正文列宽与界面行高。
fn register_chinese_fallback(fonts: &mut FontDefinitions, name: &str, font: FontData) {
    fonts.font_data.insert(name.to_owned(), font.into());
    for family in [FontFamily::Monospace, FontFamily::Proportional] {
        fonts
            .families
            .get_mut(&family)
            .expect("默认字体配置包含等宽和比例字体族")
            .insert(1, name.to_owned());
    }
}

#[cfg(test)]
mod tests;

#[cfg(all(test, target_os = "macos"))]
mod hiragino_tests {
    use super::*;

    #[test]
    fn hiragino_ink_stays_inside_the_first_row_at_standard_and_retina_scales() {
        let path = Path::new(HIRAGINO_SANS_GB);
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                eprintln!(
                    "跳过冬青黑体实字体校验，当前系统没有安装 {}",
                    path.display()
                );
                return;
            }
            Err(error) => panic!("读取测试字体 {} 失败，{error}", path.display()),
        };
        let mut custom = editor_font_definitions();
        add_chinese_fallback(&mut custom, Path::new("custom.ttf"), bytes.clone());
        assert_eq!(
            custom.font_data["Vast CJK"].tweak,
            egui::FontTweak::default()
        );
        let mut fonts = editor_font_definitions();
        add_chinese_fallback(&mut fonts, path, bytes);
        for native_scale in [1.0, 2.0] {
            let ctx = egui::Context::default();
            ctx.set_fonts(fonts.clone());
            let mut input = egui::RawInput::default();
            input
                .viewports
                .get_mut(&egui::ViewportId::ROOT)
                .unwrap()
                .native_pixels_per_point = Some(native_scale);
            let _output = ctx.run(input, |ctx| {
                for size in [13.0, 15.0, 20.0] {
                    for font in [
                        egui::FontId::monospace(size),
                        egui::FontId::proportional(size),
                    ] {
                        let galley = ctx.fonts_mut(|fonts| {
                            let sample = "INFO 读取批次完成片段国";
                            assert!(fonts.has_glyphs(&font, sample));
                            fonts.layout_no_wrap(sample.into(), font, egui::Color32::BLACK)
                        });
                        assert!(
                            galley.mesh_bounds.top() >= 0.0
                                && galley.mesh_bounds.bottom() <= galley.rect.bottom(),
                            "字号 {size}，屏幕倍率 {native_scale}，字形边界 {:?} 超出行框 {:?}",
                            galley.mesh_bounds,
                            galley.rect
                        );
                    }
                }
            });
        }
    }
}
