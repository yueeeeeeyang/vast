use super::*;
use egui::{Event, PointerButton};
use markdown_modes::await_label;

#[test]
fn nested_encoding_menu_accepts_pointer_entry_at_window_edge_and_reopens_cleanly() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let ctx = egui::Context::default();
    let mut window = Workspace::new(&ctx, Some(file.path().into()));
    ready(&ctx, &mut window);
    let edge = egui::pos2(ctx.content_rect().right() - 10.0, 50.0);
    click(&ctx, &mut window, edge, PointerButton::Secondary);

    let copy = await_label(&ctx, &mut window, "Save Encoded Copy");
    find_input(&ctx, &mut window, vec![Event::PointerMoved(copy)]);
    let encoding = await_label(&ctx, &mut window, "UTF-16LE");
    assert!(encoding.x < copy.x, "靠右打开时编码列表应向左展开");
    find_input(&ctx, &mut window, vec![Event::PointerMoved(encoding)]);
    let bom = await_label(&ctx, &mut window, "Without BOM…");
    find_input(&ctx, &mut window, vec![Event::PointerMoved(bom)]);
    assert_eq!(await_label(&ctx, &mut window, "Without BOM…"), bom);

    let reopen = await_label(&ctx, &mut window, "Reopen with Encoding");
    find_input(&ctx, &mut window, vec![Event::PointerMoved(reopen)]);
    await_label(&ctx, &mut window, "GBK");
    assert!(
        painted_text(&ctx, &mut window)
            .iter()
            .all(|(label, _)| label != "Without BOM…")
    );
    click(
        &ctx,
        &mut window,
        egui::pos2(20.0, 540.0),
        PointerButton::Primary,
    );
    assert!(!egui::Popup::is_any_open(&ctx));
    click(&ctx, &mut window, edge, PointerButton::Secondary);
    let copy = await_label(&ctx, &mut window, "Save Encoded Copy");
    assert!(
        painted_text(&ctx, &mut window)
            .iter()
            .all(|(label, _)| label != "UTF-16LE")
    );
    find_input(&ctx, &mut window, vec![Event::PointerMoved(copy)]);
    await_label(&ctx, &mut window, "UTF-16LE");
    assert!(
        painted_text(&ctx, &mut window)
            .iter()
            .all(|(label, _)| label != "Without BOM…")
    );
}
