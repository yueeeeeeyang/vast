use alacritty_terminal::{
    event::EventListener,
    grid::{Dimensions, Scroll},
    term::Term,
};

/// 当前终端网格的行数。备用屏幕独立于主屏幕，没有主屏幕的历史。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scrollback {
    pub visible_rows: usize,
    pub history_rows: usize,
    /// 视口距最新一屏的行数；零表示跟随输出。
    pub display_offset: usize,
}

impl Scrollback {
    pub(super) fn read<T>(terminal: &Term<T>) -> Self {
        let grid = terminal.grid();
        Self {
            visible_rows: grid.screen_lines(),
            history_rows: grid.history_size(),
            display_offset: grid.display_offset(),
        }
    }
}

pub(super) fn scroll_to_offset<T: EventListener>(terminal: &mut Term<T>, offset: usize) {
    let scrollback = Scrollback::read(terminal);
    let target = offset.min(scrollback.history_rows);
    if target != scrollback.display_offset {
        // Alacritty 的行号与相对滚动量均为 i32；先按真实历史长度截断外部请求。
        let delta = target as i32 - scrollback.display_offset as i32;
        terminal.scroll_display(Scroll::Delta(delta));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::{
        event::VoidListener,
        term::{test::TermSize, Config},
        vte::ansi::{ClearMode, Handler},
    };

    #[test]
    fn viewport_tracks_new_output_scrollback_limits_and_alternate_screen() {
        let size = TermSize::new(20, 4);
        let config = Config {
            scrolling_history: 6,
            ..Config::default()
        };
        let mut term = Term::new(config, &size, VoidListener);
        let metrics = |term: &Term<VoidListener>| {
            let scrollback = Scrollback::read(term);
            (
                scrollback.visible_rows,
                scrollback.history_rows,
                scrollback.display_offset,
            )
        };
        assert_eq!(metrics(&term), (4, 0, 0));
        for _ in 0..7 {
            term.newline();
        }
        assert_eq!(metrics(&term), (4, 4, 0));
        scroll_to_offset(&mut term, 2);
        term.newline();
        assert_eq!(
            metrics(&term),
            (4, 5, 3),
            "离开底部时新增输出应保留已读位置"
        );
        scroll_to_offset(&mut term, usize::MAX);
        term.newline();
        term.newline();
        assert_eq!(
            metrics(&term),
            (4, 6, 6),
            "历史到达上限时偏移仍在有效范围内"
        );

        term.swap_alt();
        term.newline();
        scroll_to_offset(&mut term, usize::MAX);
        assert_eq!(metrics(&term), (4, 0, 0));
        term.swap_alt();
        assert_eq!(metrics(&term), (4, 6, 6), "离开备用屏幕后恢复主屏幕视口");
        scroll_to_offset(&mut term, 0);
        term.newline();
        assert_eq!(metrics(&term), (4, 6, 0), "回到底部后应重新跟随输出");
        scroll_to_offset(&mut term, 2);
        term.clear_screen(ClearMode::Saved);
        assert_eq!(metrics(&term), (4, 0, 0));
        term.resize(TermSize::new(20, 8));
        assert_eq!(metrics(&term), (8, 0, 0));
    }

    #[cfg(unix)]
    #[test]
    fn exited_shell_history_stays_scrollable_by_absolute_offset_and_wheel() {
        use crate::{BackendCommand, BackendSettings, PtyEvent, TerminalBackend, TerminalView};
        use std::{sync::mpsc, time::Duration};

        let (sender, events) = mpsc::channel();
        let ctx = egui::Context::default();
        let mut backend = TerminalBackend::new(
            ctx.clone(),
            sender,
            BackendSettings {
                shell: Some("/bin/sh".into()),
                args: vec!["-c".into(), "echo FIRST; i=0; while [ \"$i\" -lt 60 ]; do echo line; i=$((i + 1)); done; echo LAST".into()],
                ..BackendSettings::default()
            },
        ).unwrap();
        loop {
            match events.recv_timeout(Duration::from_secs(5)).unwrap() {
                PtyEvent::Exit => break,
                PtyEvent::ChildExit(0) | PtyEvent::WorkingDirectory(_) => {}
                event => panic!("终端未正常退出：{event:?}"),
            }
        }
        let history = backend.scrollback().history_rows;
        assert!(history > 0);
        backend.scroll_to_offset(usize::MAX);
        backend.process_command(BackendCommand::Write(b"x".to_vec()));
        assert_eq!(backend.scrollback().display_offset, history);
        let visible = |backend: &mut TerminalBackend| {
            backend
                .sync()
                .cells
                .iter()
                .map(|cell| cell.c)
                .collect::<String>()
        };
        let beginning = visible(&mut backend);
        assert!(beginning.contains("FIRST") && !beginning.contains("LAST"));
        backend.scroll_to_offset(0);
        let end = visible(&mut backend);
        assert!(!end.contains("FIRST") && end.contains("LAST"));

        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(420.0, 240.0));
        for (rows, expected) in [(0.0, 0), (3.0, 3), (-3.0, 0)] {
            let input = egui::RawInput {
                screen_rect: Some(screen),
                events: vec![
                    egui::Event::PointerMoved(screen.center()),
                    egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Line,
                        delta: egui::vec2(0.0, rows),
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    TerminalView::new(ui, &mut backend)
                        .set_focus(true)
                        .show_with_scrollbar(ui, |_, _, scrollback| {
                            assert_eq!(
                                scrollback.display_offset, expected,
                                "滚轮事件当帧的滑块位置"
                            );
                            (None, false)
                        });
                });
            });
            assert_eq!(
                backend.last_content().display_offset,
                expected,
                "同帧绘制的正文位置"
            );
        }
    }
}
