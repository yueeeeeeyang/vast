#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(test)]
#[path = "../tests/support/mod.rs"]
mod test_support;
mod ui;
mod window;

#[cfg(target_os = "macos")]
mod macos_documents;
#[cfg(not(target_os = "macos"))]
use std::path::PathBuf;

use eframe::egui;
use window::COMPACT_WINDOW;

#[cfg(target_os = "macos")]
const APP_ICON_PNG: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vast-dock.png"));
#[cfg(not(target_os = "macos"))]
const APP_ICON_PNG: &[u8] = include_bytes!("../assets/vast.png");

/// 构建原生视口，内嵌图标使应用从任意工作目录启动时都能使用同一资源。
fn application_viewport(icon_png: &[u8]) -> Result<egui::ViewportBuilder, image::ImageError> {
    let icon = eframe::icon_data::from_png_bytes(icon_png)?;
    Ok(egui::ViewportBuilder::default()
        .with_min_inner_size(COMPACT_WINDOW)
        .with_icon(icon))
}

/// 启动文档或终端窗口。参数无效、图标或图形后端初始化失败时返回错误。
fn main() -> eframe::Result {
    if let Some(result) = vast::run_class_worker(std::env::args_os().skip(1)) {
        if let Err(error) = result {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return Ok(());
    }
    let terminal = window::terminal_directory(std::env::args_os().skip(1))
        .map_err(|error| eframe::Error::AppCreation(error.into()))?;
    #[cfg(target_os = "macos")]
    let documents = macos_documents::Documents::watch(terminal.is_some())?;
    #[cfg(target_os = "macos")]
    let initial_file = || documents.initial_file();
    #[cfg(not(target_os = "macos"))]
    let initial_file = || std::env::args_os().nth(1).map(PathBuf::from);
    let startup = window::StartupWindow::from_environment()
        .map_err(|e| eframe::Error::AppCreation(e.into()))?;
    let mut viewport = application_viewport(APP_ICON_PNG).map_err(|error| {
        eframe::Error::AppCreation(format!("无法加载 Vast 应用图标：{error}").into())
    })?;
    if let Some(position) = startup.initial_position() {
        viewport = viewport.with_position(position);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "Vast",
        options,
        Box::new(|creation| {
            let workspace = match terminal {
                Some(directory) => {
                    ui::Workspace::new_terminal_window(&creation.egui_ctx, directory, startup)
                }
                None => ui::Workspace::new_window(&creation.egui_ctx, initial_file(), startup),
            };
            Ok(Box::new(workspace))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_viewport_uses_the_embedded_icon() {
        let icon = application_viewport(APP_ICON_PNG).unwrap().icon.unwrap();
        assert_eq!(icon.width, icon.height);
        let (pixels, remainder) = icon.rgba.as_chunks::<4>();
        assert!(remainder.is_empty());
        assert!(pixels.iter().any(|pixel| pixel[3] > 0));
        assert_eq!(pixels[0][3], 0);
    }

    #[test]
    fn native_viewport_rejects_a_truncated_icon() {
        assert!(application_viewport(&APP_ICON_PNG[..8]).is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn dock_icon_matches_the_height_and_center_of_neighboring_icons() {
        let icon = image::load_from_memory(APP_ICON_PNG).unwrap().into_rgba8();
        let (width, height) = icon.dimensions();
        let (mut left, mut top, mut right, mut bottom) = (width, height, 0, 0);
        // 半透明边缘的零星像素不应影响人眼所见的轮廓。
        for (x, y, pixel) in icon.enumerate_pixels() {
            if pixel[3] >= 128 {
                left = left.min(x);
                top = top.min(y);
                right = right.max(x + 1);
                bottom = bottom.max(y + 1);
            }
        }
        assert!(left < right && top < bottom);
        assert_eq!(width, height);
        assert!(left.abs_diff(width - right) <= 1);
        assert!(top.abs_diff(height - bottom) <= 1);
        // 截图中的 Dock 图块约 88 像素，相邻图标宽高均为 72 像素。
        let displayed = |span: u32| (f64::from(span) * 88.0 / f64::from(width)).round() as u32;
        assert!((71..=72).contains(&displayed(right - left)));
        assert!((71..=72).contains(&displayed(bottom - top)));
    }
}
