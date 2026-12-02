use super::*;

const WINDOW: Vec2 = Vec2::new(900.0, 600.0);

// 每次回车才切换阶段，让断言能观察真实 PTY 的普通屏幕、历史和备用屏幕。
const HISTORY_SCRIPT: &str = r#"
stty -echo
printf '\033[2J\033[H\033[3J短\n'
read -r step
printf '始\n'
n=0
while [ "$n" -lt 120 ]; do
    printf 'row %s\n' "$n"
    n=$((n + 1))
done
printf '末\n定'
read -r step
printf '\033[?1049h\033[2J\033[H屏'
read -r step
printf '\033[?1049l'
read -r step
"#;

/// 活动终端接受命令；测试只通过屏幕和指针观察滚动结果。
fn command(ctx: &egui::Context, workspace: &mut Workspace, text: &str) {
    let mut events = Vec::new();
    if !text.is_empty() {
        events.push(Event::Text(text.into()));
    }
    events.push(key_event(Key::Enter, Modifiers::NONE));
    scroll_frame(ctx, workspace, WINDOW, events);
}

fn shows(output: &egui::FullOutput, marker: &str, pane_x: std::ops::Range<f32>) -> bool {
    output.shapes.iter().any(|item| {
        matches!(&item.shape, egui::Shape::Text(text)
        if text.galley.text() == marker && pane_x.contains(&text.pos.x)
            && item.clip_rect.contains(text.visual_bounding_rect().center()))
    })
}

fn wait_for_marker(
    ctx: &egui::Context,
    workspace: &mut Workspace,
    marker: &str,
    point: Pos2,
) -> egui::FullOutput {
    let pane = workspace
        .layout
        .rects(Rect::from_min_size(Pos2::ZERO, WINDOW))
        .panes
        .into_iter()
        .find(|(_, pane)| pane.contains(point))
        .unwrap()
        .1;
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let output = scroll_frame(ctx, workspace, WINDOW, vec![Event::PointerMoved(point)]);
        if shows(&output, marker, pane.left()..pane.right()) {
            return output;
        }
        assert!(Instant::now() < deadline, "终端未显示标记 {marker}");
        thread::sleep(Duration::from_millis(5));
    }
}

fn history(ctx: &egui::Context, workspace: &mut Workspace, point: Pos2) -> egui::FullOutput {
    command(ctx, workspace, "sh ./history.sh");
    let short = wait_for_marker(ctx, workspace, "短", point);
    assert_eq!(painted_thumb_areas(&short), [None, None]);
    command(ctx, workspace, "");
    // 纵条先于正文读取 PTY。等末次换行后的“定”被画出，再取下一帧的滑块尺寸。
    wait_for_marker(ctx, workspace, "定", point);
    wait_for_marker(ctx, workspace, "末", point)
}

fn vertical_thumb(output: &egui::FullOutput) -> (Rect, Rect) {
    let [None, Some(track)] = painted_thumb_areas(output) else {
        panic!("有历史输出时应显示编辑器的纵向滑块")
    };
    let thumb = thumb_in_area(output, track);
    assert_eq!(thumb.width(), 7.0);
    assert_eq!(thumb.right(), track.right());
    (track, thumb)
}

#[test]
fn real_terminal_history_can_be_dragged_and_an_alternate_screen_hides_the_thumb() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("history.sh"), HISTORY_SCRIPT).unwrap();
    let ctx = egui::Context::default();
    let mut workspace =
        Workspace::new_terminal_window(&ctx, directory.path().into(), Default::default());
    let point = egui::pos2(100.0, 60.0);
    let bottom = history(&ctx, &mut workspace, point);
    let (track, thumb) = vertical_thumb(&bottom);
    assert!((thumb.bottom() - track.bottom()).abs() < 0.01);
    assert!(!shows(&bottom, "始", 0.0..WINDOW.x));
    let outside = scroll_frame(&ctx, &mut workspace, WINDOW, vec![Event::PointerGone]);
    assert_eq!(painted_thumb_areas(&outside), [None, None]);

    click(&ctx, &mut workspace, track.center(), PointerButton::Primary);
    let still_bottom = wait_for_marker(&ctx, &mut workspace, "末", point);
    assert_eq!(vertical_thumb(&still_bottom).1, thumb);
    drag_primary(&ctx, &mut workspace, thumb.center(), track.center_top());
    let top = wait_for_marker(&ctx, &mut workspace, "始", point);
    let (_, at_top) = vertical_thumb(&top);
    assert!((at_top.top() - track.top()).abs() < 0.01);
    assert!(!shows(&top, "末", 0.0..WINDOW.x));
    drag_primary(&ctx, &mut workspace, at_top.center(), track.center_bottom());
    assert_eq!(
        vertical_thumb(&wait_for_marker(&ctx, &mut workspace, "末", point)).1,
        thumb
    );

    command(&ctx, &mut workspace, "");
    let alternate = wait_for_marker(&ctx, &mut workspace, "屏", point);
    assert_eq!(painted_thumb_areas(&alternate), [None, None]);
    command(&ctx, &mut workspace, "");
    assert_eq!(
        vertical_thumb(&wait_for_marker(&ctx, &mut workspace, "末", point)).1,
        thumb
    );
}

#[test]
fn terminal_splits_scroll_only_the_target_pane() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("history.sh"), HISTORY_SCRIPT).unwrap();
    let ctx = egui::Context::default();
    let mut workspace =
        Workspace::new_terminal_window(&ctx, directory.path().into(), Default::default());
    let left = egui::pos2(100.0, 60.0);
    let right = egui::pos2(700.0, 60.0);
    history(&ctx, &mut workspace, left);
    choose_split(&ctx, &mut workspace, left, "Right");
    let other = history(&ctx, &mut workspace, right);
    assert_eq!(vertical_thumb(&other).0.right(), WINDOW.x);

    let hovered = wait_for_marker(&ctx, &mut workspace, "末", left);
    let (track, thumb) = vertical_thumb(&hovered);
    assert!((track.right() - WINDOW.x * 0.5).abs() <= 1.0);
    // 从未激活的左窗格抓取滑块并拖过分隔线，右边终端仍应停在自己的底部。
    drag_primary(
        &ctx,
        &mut workspace,
        thumb.center(),
        egui::pos2(right.x, track.top()),
    );
    let scrolled = wait_for_marker(&ctx, &mut workspace, "始", left);
    assert!(shows(&scrolled, "末", WINDOW.x * 0.5..WINDOW.x));
    let right_hovered = wait_for_marker(&ctx, &mut workspace, "末", right);
    assert_eq!(vertical_thumb(&right_hovered), vertical_thumb(&other));
    assert!(shows(&right_hovered, "始", 0.0..WINDOW.x * 0.5));
}
