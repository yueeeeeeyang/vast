use super::*;
use egui::PointerButton;
use markdown_modes::await_label;

/// 通过菜单按钮实际发出的点击事件判断能否执行，覆盖只剩隐式根目录时的禁用状态。
fn click_collapse(ctx: &egui::Context, window: &mut Workspace) -> bool {
    let pos = await_label(ctx, window, "Collapse All");
    let mut clicked = false;
    for pressed in [true, false] {
        let output = scroll_frame(
            ctx,
            window,
            ctx.content_rect().size(),
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                },
            ],
        );
        clicked |= output.platform_output.events.iter().any(|event| {
            matches!(event, egui::output::OutputEvent::Clicked(item)
                if item.label.as_deref() == Some("Collapse All"))
        });
    }
    clicked
}

#[test]
fn tree_context_menu_collapses_from_a_row_and_reveals_from_empty_space() {
    let directory = tempfile::tempdir().unwrap();
    let nested = directory.path().join("第一层").join("第二层");
    std::fs::create_dir_all(&nested).unwrap();
    for i in 0..80 {
        std::fs::write(nested.join(format!("{i:02}.txt")), "").unwrap();
    }
    let file = nested.join("z-active.txt");
    std::fs::write(&file, "源文档").unwrap();
    std::fs::write(directory.path().join("顶层文件.txt"), "").unwrap();
    let ctx = egui::Context::default();
    let mut window = Workspace::new(&ctx, Some(file.clone()));
    ready(&ctx, &mut window);
    window
        .documents
        .source_mut()
        .unwrap()
        .replace(0..0, "编辑")
        .unwrap();
    let active = window.active;
    window.open_current_path(&ctx, directory.path().into());
    let folder = await_label(&ctx, &mut window, "第一层");
    click(&ctx, &mut window, folder, PointerButton::Primary);
    await_label(&ctx, &mut window, "第二层");
    click(&ctx, &mut window, folder, PointerButton::Secondary);
    assert!(
        click_collapse(&ctx, &mut window),
        "有展开的子目录时应允许收起"
    );
    let root_name = directory.path().file_name().unwrap().to_string_lossy();
    let labels = painted_text(&ctx, &mut window);
    for first_level in ["第一层", "顶层文件.txt"] {
        assert!(labels.iter().any(|(text, _)| text == first_level));
    }
    assert!(
        labels
            .iter()
            .all(|(text, _)| text != &root_name && text != "第二层")
    );
    let blank = egui::pos2(50.0, 480.0);
    click(&ctx, &mut window, blank, PointerButton::Secondary);
    assert!(
        !click_collapse(&ctx, &mut window),
        "已收起全部子目录时该操作应禁用"
    );
    click(&ctx, &mut window, blank, PointerButton::Secondary);
    let reveal = await_label(&ctx, &mut window, "Reveal Active File");
    click(&ctx, &mut window, reveal, PointerButton::Primary);
    let target = await_label(&ctx, &mut window, "z-active.txt");
    assert!((0.0..220.0).contains(&target.x));
    assert!((0.0..600.0).contains(&target.y), "文件行应已滚入视口");
    assert_eq!(window.active, active);
    let doc = window.documents.source().unwrap();
    assert_eq!(doc.path(), Some(file.as_path()));
    assert!(doc.is_dirty());
    assert_eq!(
        doc.read_text(0..doc.length().unwrap()).unwrap(),
        "编辑源文档"
    );
}
