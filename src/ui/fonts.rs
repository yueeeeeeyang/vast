use std::{
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
};

use eframe::egui::{self, FontData, FontDefinitions, FontFamily};

const HIRAGINO_SANS_GB: &str = "/System/Library/Fonts/Hiragino Sans GB.ttc";
const HIRAGINO_GLYPH_SHIFT_EM: f32 = 0.22;

/// 为界面与正文添加同一套中文回退字体。没有可读取的系统字体时返回安装提示。
pub(super) fn install_chinese_font(ctx: &egui::Context) -> io::Result<()> {
    let mut paths = Vec::new();
    #[cfg(target_os = "macos")]
    paths.extend([
        PathBuf::from(HIRAGINO_SANS_GB),
        PathBuf::from("/System/Library/Fonts/STHeiti Light.ttc"),
    ]);
    #[cfg(target_os = "windows")]
    if let Some(root) = std::env::var_os("WINDIR") {
        let directory = PathBuf::from(root).join("Fonts");
        paths.extend(["msyh.ttc", "msyh.ttf", "simsun.ttc"].map(|name| directory.join(name)));
    }
    #[cfg(target_os = "linux")]
    paths.extend([
        PathBuf::from("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc"),
        PathBuf::from("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc"),
        PathBuf::from("/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc"),
        PathBuf::from("/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc"),
    ]);
    if let Some(path) = std::env::var_os("VAST_CJK_FONT") {
        paths = vec![PathBuf::from(path)];
    }
    for path in paths {
        match File::open(&path) {
            Ok(file) => {
                const MAX_FONT_BYTES: u64 = 128 * 1024 * 1024;
                let mut bytes = Vec::new();
                file.take(MAX_FONT_BYTES + 1).read_to_end(&mut bytes)?;
                if bytes.len() as u64 > MAX_FONT_BYTES {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Font file exceeds 128 MiB.",
                    ));
                }
                // egui 默认在字体首次使用时中止无效字体的解析；先用同一解析器返回可显示的错误。
                ab_glyph::FontRef::try_from_slice(&bytes).map_err(|err| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("Could not load font {}: {err}", path.display()),
                    )
                })?;
                ctx.set_fonts(fallback_definitions(&path, bytes));
                return Ok(());
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => {
                return Err(io::Error::new(
                    err.kind(),
                    format!("Could not read font {}: {err}", path.display()),
                ));
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "No Chinese font found. Set VAST_CJK_FONT to a font file that supports Chinese text.",
    ))
}

/// 仅配置追加的中文回退字体，保留正文与界面各自的首选字体度量。
fn fallback_definitions(path: &Path, bytes: Vec<u8>) -> FontDefinitions {
    let mut fallback = FontData::from_owned(bytes);
    if path == Path::new(HIRAGINO_SANS_GB) {
        // 冬青黑体的汉字墨迹高于 egui 混排基线，按字号下移后首行笔画可完整绘制。
        fallback.tweak.y_offset_factor = HIRAGINO_GLYPH_SHIFT_EM;
    }
    let mut fonts = FontDefinitions::default();
    let name = "Vast CJK".to_owned();
    fonts.font_data.insert(name.clone(), fallback.into());
    for family in [FontFamily::Monospace, FontFamily::Proportional] {
        fonts.families.entry(family).or_default().push(name.clone());
    }
    fonts
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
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
        let custom = fallback_definitions(Path::new("custom.ttf"), bytes.clone());
        assert_eq!(
            custom.font_data["Vast CJK"].tweak,
            egui::FontTweak::default()
        );
        for native_scale in [1.0, 2.0] {
            let ctx = egui::Context::default();
            ctx.set_fonts(fallback_definitions(path, bytes.clone()));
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
                            fonts.layout_no_wrap(
                                "INFO 读取批次完成片段国".into(),
                                font,
                                egui::Color32::BLACK,
                            )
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
