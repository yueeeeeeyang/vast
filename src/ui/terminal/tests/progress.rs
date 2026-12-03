use super::*;
use egui_term::{BackendCommand, TerminalProgress};
use std::time::{Duration, Instant};

const PANE_WIDTH: f32 = 480.0;

/// 每收到一行输入才发布下一条报告，让两个真实窗格的输出与断言逐步同步。
fn reporting_terminal(ctx: &egui::Context, directory: &Path) -> TerminalPane {
    #[cfg(unix)]
    let (shell, args) = (
        "/bin/sh".into(),
        vec![
            "-c".into(),
            r#"stty -echo
printf '\033]2;vast-shell:busy\007Download 37%%\n'
while IFS= read -r report; do
    [ "$report" != finish ] || exit 0
    printf '\033]9;4;%s\007' "$report"
done"#
                .into(),
        ],
    );
    #[cfg(windows)]
    let (shell, args) = (
        system_powershell().unwrap(),
        [
            "-NoLogo",
            "-NoProfile",
            "-Command",
            r#"$Host.UI.Write(([char]27 + ']2;vast-shell:busy' + [char]7))
$Host.UI.WriteLine('Download 37%')
while (($report = $Host.UI.ReadLine()) -ne 'finish') {
    $Host.UI.Write(([char]27 + ']9;4;' + $report + [char]7))
}"#,
        ]
        .map(str::to_owned)
        .into(),
    );
    TerminalPane::start_shell(ctx, directory, Some(shell), args).unwrap()
}

#[track_caller]
fn wait_until(pane: &mut TerminalPane, condition: impl Fn(&mut TerminalPane) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !condition(pane) {
        assert!(
            Instant::now() < deadline,
            "等待终端响应超时，当前进度 {:?}，终端已退出 {}，末屏 {:?}",
            pane.backend.progress(),
            pane.backend.exited(),
            pane.backend
                .sync()
                .cells
                .iter()
                .map(|cell| cell.c)
                .collect::<String>()
                .trim()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn send_line(pane: &mut TerminalPane, line: &str) {
    pane.backend
        .process_command(BackendCommand::Write(format!("{line}\r").into_bytes()));
}

/// 通过窗格绘制入口观察顶边进度条，同时确认非活动窗格也呈现自己的报告。
fn painted_progress(
    ctx: &egui::Context,
    pane: &mut TerminalPane,
    active: bool,
    time: f64,
) -> Option<egui::Rect> {
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(PANE_WIDTH, 260.0));
    let output = ctx.run(
        egui::RawInput {
            screen_rect: Some(screen),
            time: Some(time),
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ctx, |ui| {
                    pane.show(ui, active);
                });
        },
    );
    let color = ctx.style().visuals.hyperlink_color;
    output.shapes.iter().find_map(|item| match &item.shape {
        egui::Shape::Rect(shape) if shape.fill == color && shape.rect.top() == screen.top() => {
            Some(shape.rect.intersect(item.clip_rect))
        }
        _ => None,
    })
}

#[test]
fn real_terminal_progress_only_follows_reports_in_the_emitting_pane() {
    use TerminalProgress::{Indeterminate, Normal};
    let directory = tempfile::tempdir().unwrap();
    let ctx = egui::Context::default();
    let mut first = reporting_terminal(&ctx, directory.path());
    let mut second = reporting_terminal(&ctx, directory.path());
    for pane in [&mut first, &mut second] {
        wait_until(pane, |pane| {
            pane.backend.shell_is_busy() == Some(true)
                && pane
                    .backend
                    .sync()
                    .cells
                    .iter()
                    .map(|cell| cell.c)
                    .collect::<String>()
                    .contains("Download 37%")
        });
        assert!(pane.backend.progress().is_none());
        assert!(painted_progress(&ctx, pane, true, 0.0).is_none());
    }

    send_line(&mut first, "1;42");
    wait_until(&mut first, |pane| {
        pane.backend.progress().map(|(state, _)| state) == Some(Normal(42))
    });
    let bar = painted_progress(&ctx, &mut first, false, 0.0).expect("应绘制 42% 进度条");
    assert_eq!(bar.left(), 0.0);
    assert!((bar.width() - PANE_WIDTH * 0.42).abs() < 0.01, "{bar:?}");
    assert!(painted_progress(&ctx, &mut second, true, 0.0).is_none());

    send_line(&mut second, "3;0");
    wait_until(&mut second, |pane| {
        pane.backend.progress().map(|(state, _)| state) == Some(Indeterminate)
    });
    let before = painted_progress(&ctx, &mut second, true, 0.0).expect("应绘制未知进度色块");
    let after = painted_progress(&ctx, &mut second, true, 0.8).expect("下一帧应继续显示动画");
    assert!(before.is_positive() && after.left() > before.left());
    assert_eq!(after.width(), before.width());
    assert_eq!(first.backend.progress().unwrap().0, Normal(42));

    send_line(&mut first, "0;0");
    wait_until(&mut first, |pane| pane.backend.progress().is_none());
    assert!(painted_progress(&ctx, &mut first, true, 1.0).is_none());
    assert_eq!(second.backend.progress().unwrap().0, Indeterminate);

    send_line(&mut second, "finish");
    wait_until(&mut second, |pane| pane.backend.exited());
    assert!(second.backend.progress().is_none());
    assert!(painted_progress(&ctx, &mut second, true, 1.0).is_none());
}
