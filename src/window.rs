use eframe::egui::{self, Pos2, Rect, Vec2, ViewportCommand};
use std::{
    ffi::OsString,
    io,
    path::{Path, PathBuf},
};

pub(crate) const COMPACT_WINDOW: Vec2 = Vec2::new(540.0, 280.0);
const MAX_INITIAL_SIZE: Vec2 = Vec2::new(1200.0, 800.0);
const SCREEN_FRACTION: f32 = 2.0 / 3.0;
const CASCADE_OFFSET: f32 = 28.0;
const NEW_WINDOW_ENV: &str = "VAST_NEW_WINDOW";
const TERMINAL_FLAG: &str = "--vast-terminal";

/// 文件参数由原有文档入口接管；终端标志必须只携带一个完整的目录参数。
pub(crate) fn terminal_directory(
    mut arguments: impl Iterator<Item = OsString>,
) -> io::Result<Option<PathBuf>> {
    if arguments.next().as_deref() != Some(std::ffi::OsStr::new(TERMINAL_FLAG)) {
        return Ok(None);
    }
    match (arguments.next(), arguments.next()) {
        (Some(directory), None) if !directory.is_empty() => Ok(Some(directory.into())),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "终端启动请求需要一个工作目录",
        )),
    }
}

/// 从当前安装位置启动独立窗口。传入文件时在新窗口打开，省略路径时创建草稿。
/// 路径和启动错误交给原窗口，macOS 的异步启动错误由 AppKit 显示。
pub(crate) fn open_new_window(ctx: &egui::Context, path: Option<&Path>) -> io::Result<()> {
    let path = path
        .map(std::path::absolute)
        .transpose()?
        .map(PathBuf::into_os_string);
    launch_window(ctx, path.as_slice())
}

/// 在独立的 Vast 窗口启动终端，目录作为单独的系统参数传递，支持空格及换行。
pub(crate) fn open_terminal_window(ctx: &egui::Context, directory: &Path) -> io::Result<()> {
    launch_window(
        ctx,
        &[
            TERMINAL_FLAG.into(),
            std::path::absolute(directory)?.into_os_string(),
        ],
    )
}

fn launch_window(_ctx: &egui::Context, arguments: &[OsString]) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        use std::{
            ffi::{CString, c_char},
            os::unix::ffi::OsStrExt,
        };
        unsafe extern "C" {
            fn vast_open_new_window(count: usize, arguments: *const *const c_char) -> bool;
        }
        let encoded: Vec<_> = arguments
            .iter()
            .map(|argument| CString::new(argument.as_bytes()))
            .collect::<Result<_, _>>()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "窗口启动参数含有空字符"))?;
        let pointers: Vec<_> = encoded.iter().map(|argument| argument.as_ptr()).collect();
        // AppKit 在函数返回前复制所有参数，之后的异步启动无需借用 Rust 内存。
        if unsafe { vast_open_new_window(pointers.len(), pointers.as_ptr()) } {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "无法转换 macOS 窗口启动参数",
            ))
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        #[cfg(windows)]
        let geometry = parent_geometry(_ctx)?;
        // X11 可比较全局位置，Wayland 则交给合成器决定。
        #[cfg(not(windows))]
        let geometry = _ctx.input(|i| i.viewport().outer_rect).map(|outer| {
            let origin = outer.min * _ctx.pixels_per_point();
            format!("{},{}", origin.x, origin.y)
        });
        launch_editor(&std::env::current_exe()?, arguments, geometry.as_deref())
    }
}

/// 使用原窗口占比最大的屏幕，取其完整边界与排除任务栏的工作区，均为桌面像素。
#[cfg(windows)]
fn parent_geometry(ctx: &egui::Context) -> io::Result<Option<String>> {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect,
    };
    let Some(outer) = ctx.input(|i| i.viewport().outer_rect) else {
        return Ok(None);
    };
    let pixels = ctx.pixels_per_point();
    let origin = outer.min * pixels;
    let end = outer.max * pixels;
    let rect = RECT {
        left: origin.x.round() as i32,
        top: origin.y.round() as i32,
        right: end.x.round() as i32,
        bottom: end.y.round() as i32,
    };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // 系统只在此调用内读写栈上的矩形和监视器信息。
    if unsafe {
        GetMonitorInfoW(
            MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST),
            &raw mut info,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let screen = info.rcMonitor;
    let work = info.rcWork;
    Ok(Some(format!(
        "{},{},{},{},{},{},{},{},{}",
        rect.left,
        rect.top,
        screen.right - screen.left,
        screen.bottom - screen.top,
        pixels / ctx.zoom_factor(),
        work.left,
        work.top,
        work.right,
        work.bottom
    )))
}

/// 只传入本次选择的路径和布局；路径始终作为单个参数交给子进程。
#[cfg(any(not(target_os = "macos"), test))]
fn editor_command(
    executable: &Path,
    arguments: &[OsString],
    geometry: Option<&str>,
) -> std::process::Command {
    let mut child = std::process::Command::new(executable);
    child.args(arguments);
    if let Some(geometry) = geometry {
        child.env(NEW_WINDOW_ENV, geometry);
    } else {
        child.env_remove(NEW_WINDOW_ENV);
    }
    child
}

#[cfg(not(target_os = "macos"))]
fn launch_editor(
    executable: &Path,
    arguments: &[OsString],
    geometry: Option<&str>,
) -> io::Result<()> {
    let command = editor_command(executable, arguments, geometry);
    // Linux 需要回收退出的子进程，异步回收允许任一窗口先关闭。
    #[cfg(target_os = "linux")]
    let mut command = async_process::Command::from(command);
    #[cfg(not(target_os = "linux"))]
    let mut command = command;
    command.spawn().map(drop)
}

/// macOS 使用原生逻辑点，其余平台使用原生像素；scale 表示每个逻辑点的桌面坐标单位数。
pub(crate) struct ParentWindow {
    origin: Pos2,
    monitor: Vec2,
    scale: f32,
    work_area: Rect,
}

impl ParentWindow {
    fn parse(geometry: &str) -> Option<Self> {
        let fields = geometry
            .split(',')
            .map(str::parse::<f32>)
            .collect::<Result<Vec<_>, _>>()
            .ok()?;
        if !fields.iter().all(|v| v.is_finite()) {
            return None;
        }
        let &[x, y, width, height, scale, left, top, right, bottom] = fields.as_slice() else {
            return None;
        };
        let work_area = Rect::from_min_max(egui::pos2(left, top), egui::pos2(right, bottom));
        let monitor = egui::vec2(width, height) / scale;
        if scale <= 0.0
            || !monitor.is_finite()
            || monitor.x <= 0.0
            || monitor.y <= 0.0
            || !work_area.is_positive()
        {
            return None;
        }
        Some(Self {
            origin: egui::pos2(x, y),
            monitor,
            scale,
            work_area,
        })
    }

    /// 靠近工作区右边或下边时回到该轴起点，极小工作区优先让窗口可见。
    fn next_position(&self, outer_size: Vec2) -> Pos2 {
        let forward = self.origin + Vec2::splat(CASCADE_OFFSET * self.scale);
        let area = self.work_area;
        let last = (area.max - outer_size * self.scale).max(area.min);
        let axis = |current: f32, next: f32, min: f32, max: f32| {
            if next <= max {
                next.max(min)
            } else if current <= min {
                max
            } else {
                min
            }
        };
        egui::pos2(
            axis(self.origin.x, forward.x, area.min.x, last.x),
            axis(self.origin.y, forward.y, area.min.y, last.y),
        )
    }
}

#[derive(Default)]
pub(crate) enum StartupWindow {
    #[default]
    Initial,
    Cascaded(ParentWindow),
    SystemPosition(Pos2),
    AwaitingMonitor(Vec2),
    Finished,
}

impl StartupWindow {
    /// 新窗口携带父窗口的位置；直接启动或打开文件时仍使用常规初始布局。
    pub(crate) fn from_environment() -> io::Result<Self> {
        match std::env::var(NEW_WINDOW_ENV) {
            Ok(value) => {
                let parent = value.split_once(',').and_then(|(x, y)| {
                    let origin = egui::pos2(x.parse().ok()?, y.parse().ok()?);
                    origin.is_finite().then_some(Self::SystemPosition(origin))
                });
                parent
                    .or_else(|| ParentWindow::parse(&value).map(Self::Cascaded))
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidInput, "新窗口的桌面坐标无效")
                    })
            }
            Err(std::env::VarError::NotPresent) => Ok(Self::Initial),
            Err(error) => Err(io::Error::new(io::ErrorKind::InvalidInput, error)),
        }
    }

    /// 先在原窗口所在屏幕创建视口，首次布局再根据真实边框尺寸确定最终位置。
    pub(crate) fn initial_position(&self) -> Option<Pos2> {
        match self {
            Self::Cascaded(parent) => Some(parent.origin / parent.scale),
            _ => None,
        }
    }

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
        let monitor = match self {
            Self::Cascaded(parent) => Some(parent.monitor / zoom),
            _ => monitor,
        };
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
        let (preferred, cascade_position) = if let Self::Cascaded(parent) = self {
            let decoration = ctx
                .input(|i| i.viewport().outer_rect.zip(i.viewport().inner_rect))
                .map_or(Vec2::ZERO, |(outer, inner)| {
                    (outer.size() - inner.size()).max(Vec2::ZERO) * zoom
                });
            let available = parent.work_area.size() / parent.scale - decoration;
            let inner = preferred.min(available.max(Vec2::splat(1.0)));
            let units_per_point = if cfg!(target_os = "macos") {
                zoom
            } else {
                ctx.pixels_per_point()
            };
            (
                inner,
                Some(parent.next_position(inner + decoration) / units_per_point),
            )
        } else if let Self::SystemPosition(origin) = self {
            // X11 未提供工作区原点，保留管理器分配的位置，仅在确实重合时从默认位置错开一次。
            let pixels = ctx.pixels_per_point();
            let position = ctx.input(|i| i.viewport().outer_rect).and_then(|rect| {
                ((*origin - rect.min * pixels).abs().max_elem() <= 1.0)
                    .then(|| rect.min + Vec2::splat(CASCADE_OFFSET / zoom))
            });
            (preferred, position)
        } else {
            (preferred, None)
        };
        let minimum = COMPACT_WINDOW.min(preferred);
        let inner_size = preferred / zoom;
        ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(minimum / zoom));
        ctx.send_viewport_cmd(ViewportCommand::InnerSize(inner_size));
        // macOS 将初始窗口居中，却在调整大小时保留左上角。沿用原中心也适用于负坐标的副屏。
        #[cfg(target_os = "macos")]
        let cascade_position = cascade_position.or_else(|| {
            if matches!(self, Self::SystemPosition(_)) {
                return None;
            }
            ctx.input(|input| {
                let viewport = input.viewport();
                let outer = viewport.outer_rect?;
                let inner = viewport.inner_rect?;
                (outer.is_finite() && inner.is_positive() && outer.contains_rect(inner))
                    .then(|| outer.min + (inner.size() - inner_size) * 0.5)
            })
        });
        if let Some(position) = cascade_position {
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
            launch_editor(&missing, &[], None).unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
    }

    #[test]
    fn new_windows_keep_terminal_and_file_arguments_separate_from_geometry() {
        use std::ffi::OsStr;
        let executable = std::env::current_exe().unwrap();
        let selected = Path::new("中文 空格 '引号'\n日志.txt");
        let placement = "-1400,120,1800,1200,1,-1800,24,0,1160";
        for arguments in [
            vec![],
            vec![selected.into()],
            vec![TERMINAL_FLAG.into(), selected.into()],
        ] {
            for geometry in [None, Some(placement)] {
                let command = editor_command(&executable, &arguments, geometry);
                assert_eq!(command.get_program(), executable.as_os_str());
                assert!(command.get_args().eq(&arguments));
                assert_eq!(
                    command.get_envs().collect::<Vec<_>>(),
                    [(OsStr::new(NEW_WINDOW_ENV), geometry.map(OsStr::new))]
                );
            }
        }
    }

    #[test]
    fn terminal_flag_requires_one_directory_and_leaves_document_arguments_alone() {
        let directory = "工作 目录\n带换行";
        let parse = |args: &[&str]| terminal_directory(args.iter().map(OsString::from));
        assert_eq!(
            parse(&[TERMINAL_FLAG, directory]).unwrap(),
            Some(directory.into())
        );
        assert_eq!(parse(&[]).unwrap(), None);
        assert_eq!(parse(&["文件", "另一份文件"]).unwrap(), None);
        for args in [
            &[TERMINAL_FLAG][..],
            &[TERMINAL_FLAG, ""],
            &[TERMINAL_FLAG, directory, "多余参数"],
        ] {
            assert_eq!(parse(args).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        }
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
    fn new_windows_cascade_on_the_source_monitor_in_native_points() {
        for (description, expected) in [
            (
                "-1400,120,1800,1200,1,-1800,24,0,1160",
                egui::pos2(-1372.0, 148.0),
            ),
            (
                "-1100,360,1800,1200,1,-1800,24,0,1160",
                egui::pos2(-1800.0, 24.0),
            ),
            (
                "-2800,240,3600,2400,2,-3600,48,0,2320",
                egui::pos2(-2744.0, 296.0),
            ),
            ("0,0,100,100,1,0,0,100,100", egui::pos2(0.0, 0.0)),
        ] {
            let parent = ParentWindow::parse(description).unwrap();
            assert_eq!(
                parent.next_position(egui::vec2(1200.0, 832.0)),
                expected,
                "{description}"
            );
        }
    }

    #[test]
    fn first_frame_uses_the_source_screen_and_does_not_recenter_a_cascaded_window() {
        let ctx = egui::Context::default();
        let mut startup = StartupWindow::Cascaded(
            ParentWindow::parse("-1400,120,1800,1200,1,-1800,24,0,1160").unwrap(),
        );
        let mut raw = egui::RawInput::default();
        let window = raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap();
        window.monitor_size = Some(egui::vec2(650.0, 450.0));
        window.outer_rect = Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 632.0)));
        window.inner_rect = Some(Rect::from_min_size(
            egui::pos2(0.0, 32.0),
            egui::vec2(800.0, 600.0),
        ));
        assert_eq!(startup.initial_position(), Some(egui::pos2(-1400.0, 120.0)));
        let output = ctx.run(raw.clone(), |ctx| startup.initialize(ctx));
        let commands = &output.viewport_output[&egui::ViewportId::ROOT].commands;
        assert!(commands.contains(&ViewportCommand::InnerSize(egui::vec2(1200.0, 800.0))));
        assert!(commands.contains(&ViewportCommand::OuterPosition(egui::pos2(-1372.0, 148.0))));
        assert!(
            ctx.run(raw, |ctx| startup.initialize(ctx)).viewport_output[&egui::ViewportId::ROOT]
                .commands
                .iter()
                .all(|c| !matches!(c, ViewportCommand::OuterPosition(_)))
        );
    }

    #[test]
    fn compositor_placement_is_adjusted_only_when_it_overlaps_the_parent() {
        for (parent, expected) in [
            (egui::pos2(110.0, 100.0), None),
            (egui::pos2(100.0, 100.0), Some(egui::pos2(128.0, 128.0))),
        ] {
            let ctx = egui::Context::default();
            let mut startup = StartupWindow::SystemPosition(parent);
            let mut raw = egui::RawInput::default();
            let window = raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap();
            window.monitor_size = Some(egui::vec2(1600.0, 1000.0));
            window.outer_rect = Some(Rect::from_min_size(
                egui::pos2(100.0, 100.0),
                egui::vec2(800.0, 632.0),
            ));
            let output = ctx.run(raw, |ctx| startup.initialize(ctx));
            let position = output.viewport_output[&egui::ViewportId::ROOT]
                .commands
                .iter()
                .find_map(|c| {
                    if let ViewportCommand::OuterPosition(pos) = c {
                        Some(*pos)
                    } else {
                        None
                    }
                });
            assert_eq!(position, expected);
        }
    }

    #[test]
    fn invalid_new_window_geometry_is_rejected() {
        for geometry in [
            "",
            "0,0,800",
            "NaN,0,800,600,1",
            "0,0,800,600,0",
            "0,0,-1,600,1",
            "0,0,800,600,1,0,0,0,600",
            "0,0,800,600,1,123",
        ] {
            assert!(ParentWindow::parse(geometry).is_none(), "{geometry}");
        }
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
