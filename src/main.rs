mod ui;
mod window;

use std::path::PathBuf;

use eframe::egui;
use window::COMPACT_WINDOW;

/// 启动桌面窗口。首个命令行参数可指定初始文件，图形后端初始化失败时返回错误。
fn main() -> eframe::Result {
    let initial_file = std::env::args_os().nth(1).map(PathBuf::from);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_min_inner_size(COMPACT_WINDOW),
        ..Default::default()
    };
    eframe::run_native(
        "Vast",
        options,
        Box::new(move |creation| Ok(Box::new(ui::Reader::new(&creation.egui_ctx, initial_file)))),
    )
}
