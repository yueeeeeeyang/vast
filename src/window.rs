use eframe::egui::{self, Vec2, ViewportCommand};

pub(crate) const COMPACT_WINDOW: Vec2 = Vec2::new(540.0, 280.0);
const MAX_INITIAL_SIZE: Vec2 = Vec2::new(1200.0, 800.0);
const SCREEN_FRACTION: f32 = 2.0 / 3.0;

/// 从当前安装位置启动空白窗口。启动错误交给原窗口，macOS 的异步错误由 AppKit 显示。
pub(crate) fn open_new_window() -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn vast_open_new_window();
        }
        // 菜单在主线程调用；AppKit 会通过 Launch Services 启动同一应用包的新实例。
        unsafe { vast_open_new_window() };
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        launch_blank_editor(&std::env::current_exe()?)
    }
}

/// 仅传递可执行文件路径，避免把原窗口文件或启动参数带进新草稿。
#[cfg(not(target_os = "macos"))]
fn launch_blank_editor(executable: &std::path::Path) -> std::io::Result<()> {
    // Linux 需要回收退出的子进程，异步回收允许任一窗口先关闭。
    #[cfg(target_os = "linux")]
    use async_process::Command;
    #[cfg(not(target_os = "linux"))]
    use std::process::Command;
    Command::new(executable).spawn().map(drop)
}

#[derive(Default)]
pub(crate) enum StartupWindow {
    #[default]
    Initial,
    AwaitingMonitor(Vec2),
    Finished,
}

impl StartupWindow {
    /// 首次取得所属显示器时只设置一次大小。合成器延迟提供尺寸时，优先保留用户或系统已调整的窗口。
    pub(crate) fn initialize(&mut self, ctx: &egui::Context) {
        if matches!(self, Self::Finished) {
            return;
        }
        let zoom = ctx.zoom_factor();
        let current = ctx.content_rect().size() * zoom;
        let resized = matches!(self, Self::AwaitingMonitor(previous) if (*previous - current).length_sq() > 1.0);
        let (monitor, managed) = ctx.input(|input| {
            let window = input.viewport();
            (
                window.monitor_size,
                window.maximized == Some(true) || window.fullscreen == Some(true),
            )
        });
        if resized || managed {
            *self = Self::Finished;
            return;
        }
        let Some(monitor) = monitor.filter(|size| size.is_finite() && size.x > 0.0 && size.y > 0.0)
        else {
            if matches!(self, Self::Initial) {
                *self = Self::AwaitingMonitor(current);
            }
            return;
        };
        // 以原生逻辑点约束初始尺寸，让界面缩放不影响窗口上限。
        let preferred = (monitor * zoom * SCREEN_FRACTION)
            .round()
            .clamp(Vec2::splat(1.0), MAX_INITIAL_SIZE);
        let minimum = COMPACT_WINDOW.min(preferred);
        let inner_size = preferred / zoom;
        ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(minimum / zoom));
        ctx.send_viewport_cmd(ViewportCommand::InnerSize(inner_size));
        // macOS 将初始窗口居中，却在调整大小时保留左上角。沿用原中心也适用于负坐标的副屏。
        #[cfg(target_os = "macos")]
        if let Some(position) = ctx.input(|input| {
            let viewport = input.viewport();
            let outer = viewport.outer_rect?;
            let inner = viewport.inner_rect?;
            (outer.is_finite() && inner.is_positive() && outer.contains_rect(inner))
                .then(|| outer.min + (inner.size() - inner_size) * 0.5)
        }) {
            ctx.send_viewport_cmd(ViewportCommand::OuterPosition(position));
        }
        *self = Self::Finished;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn missing_editor_reports_the_window_launch_error() {
        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join("不存在的 Vast");
        assert_eq!(
            launch_blank_editor(&missing).unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
    }

    fn sizes(
        ctx: &egui::Context,
        startup: &mut StartupWindow,
        window: Vec2,
        monitor: Option<Vec2>,
        native_scale: f32,
        maximized: bool,
    ) -> (Option<Vec2>, Option<Vec2>) {
        let mut raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, window)),
            ..Default::default()
        };
        let info = raw.viewports.entry(egui::ViewportId::ROOT).or_default();
        info.native_pixels_per_point = Some(native_scale);
        info.monitor_size = monitor;
        info.maximized = Some(maximized);
        let output = ctx.run(raw, |ctx| startup.initialize(ctx));
        let mut inner = None;
        let mut minimum = None;
        for command in &output.viewport_output[&egui::ViewportId::ROOT].commands {
            match command {
                ViewportCommand::InnerSize(size) => inner = Some(*size),
                ViewportCommand::MinInnerSize(size) => minimum = Some(*size),
                _ => {}
            }
        }
        (inner, minimum)
    }

    #[test]
    fn initial_size_uses_the_current_logical_screen_and_only_applies_once() {
        let window = egui::vec2(800.0, 600.0);
        for (screen, scale, expected) in [
            (egui::vec2(1920.0, 1080.0), 1.0, egui::vec2(1200.0, 720.0)),
            (egui::vec2(1080.0, 1920.0), 1.0, egui::vec2(720.0, 800.0)),
            (egui::vec2(3840.0, 2160.0), 2.0, egui::vec2(1200.0, 800.0)),
            (egui::vec2(1440.0, 900.0), 2.0, egui::vec2(960.0, 600.0)),
            (egui::vec2(500.0, 320.0), 1.0, egui::vec2(333.0, 213.0)),
        ] {
            let ctx = egui::Context::default();
            let mut startup = StartupWindow::default();
            assert_eq!(
                sizes(&ctx, &mut startup, window, Some(screen), scale, false),
                (Some(expected), Some(COMPACT_WINDOW.min(expected)))
            );
            assert_eq!(
                sizes(
                    &ctx,
                    &mut startup,
                    expected,
                    Some(screen * 2.0),
                    scale,
                    false
                ),
                (None, None)
            );
        }
    }

    #[test]
    fn ui_zoom_preserves_the_native_window_dimensions() {
        let ctx = egui::Context::default();
        let zoom = 2.0;
        ctx.set_zoom_factor(zoom);
        let _ = ctx.run(egui::RawInput::default(), |_| {});
        let window = egui::vec2(800.0, 600.0);
        for (screen, expected) in [
            (egui::vec2(1600.0, 1000.0), egui::vec2(1067.0, 667.0)),
            (egui::vec2(3200.0, 2000.0), egui::vec2(1200.0, 800.0)),
        ] {
            let (inner, minimum) = sizes(
                &ctx,
                &mut StartupWindow::default(),
                window / zoom,
                Some(screen / zoom),
                2.0,
                false,
            );
            assert_eq!(inner.map(|size| size * zoom), Some(expected));
            assert_eq!(minimum.map(|size| size * zoom), Some(COMPACT_WINDOW));
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn initial_resize_keeps_the_native_window_center_on_its_monitor() {
        let ctx = egui::Context::default();
        let mut raw = egui::RawInput::default();
        let viewport = raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap();
        viewport.monitor_size = Some(egui::vec2(1512.0, 982.0));
        let origin = egui::pos2(-1156.0, 180.0);
        viewport.outer_rect = Some(egui::Rect::from_min_size(origin, egui::vec2(800.0, 632.0)));
        viewport.inner_rect = Some(egui::Rect::from_min_size(
            origin + egui::vec2(0.0, 32.0),
            egui::vec2(800.0, 600.0),
        ));
        let mut startup = StartupWindow::default();
        let output = ctx.run(raw, |ctx| startup.initialize(ctx));
        assert!(output.viewport_output[&egui::ViewportId::ROOT].commands.iter().any(
            |command| matches!(command, ViewportCommand::OuterPosition(pos) if *pos == egui::pos2(-1260.0, 152.5))
        ));
    }

    #[test]
    fn late_monitor_info_preserves_an_already_resized_or_maximized_window() {
        let initial = egui::vec2(800.0, 600.0);
        let screen = egui::vec2(1500.0, 1000.0);
        for (next, maximized, expected) in [
            (initial, false, Some(egui::vec2(1000.0, 667.0))),
            (egui::vec2(920.0, 640.0), false, None),
            (initial, true, None),
        ] {
            let ctx = egui::Context::default();
            let mut startup = StartupWindow::default();
            for missing in [None, Some(Vec2::ZERO), Some(Vec2::splat(f32::INFINITY))] {
                assert_eq!(
                    sizes(&ctx, &mut startup, initial, missing, 1.0, false),
                    (None, None)
                );
            }
            assert_eq!(
                sizes(&ctx, &mut startup, next, Some(screen), 1.0, maximized).0,
                expected
            );
        }
    }
}
