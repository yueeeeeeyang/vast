mod ui;

use std::path::PathBuf;

use eframe::egui;

/// 以逻辑点设置初始窗口和可缩放的下限，使不同像素密度的屏幕采用相同的布局尺寸。
fn initial_viewport() -> egui::ViewportBuilder {
    egui::ViewportBuilder::default()
        .with_inner_size([1300.0, 900.0])
        .with_min_inner_size([540.0, 280.0])
}

/// 启动桌面窗口。首个命令行参数可指定初始文件，图形后端初始化失败时返回错误。
fn main() -> eframe::Result {
    let initial_file = std::env::args_os().nth(1).map(PathBuf::from);
    let options = eframe::NativeOptions {
        viewport: initial_viewport(),
        ..Default::default()
    };
    eframe::run_native(
        "Vast",
        options,
        Box::new(move |creation| Ok(Box::new(ui::Reader::new(&creation.egui_ctx, initial_file)))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_window_size_allows_resizing_down_to_the_compact_layout() {
        let viewport = initial_viewport();
        assert_eq!(viewport.inner_size, Some(egui::vec2(1300.0, 900.0)));
        assert_eq!(viewport.min_inner_size, Some(egui::vec2(540.0, 280.0)));
    }
}
