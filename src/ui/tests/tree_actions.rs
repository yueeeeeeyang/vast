use super::*;
use egui::PointerButton;
use markdown_modes::await_label;

/// 从真实菜单选择创建命令；点击确认前名称只存在于输入框中。
fn create_at(ctx: &egui::Context, window: &mut Workspace, pos: Pos2, menu: &str, name: &str) {
    click(ctx, window, pos, PointerButton::Secondary);
    let item = await_label(ctx, window, menu);
    click(ctx, window, item, PointerButton::Primary);
    let confirm = await_label(ctx, window, "创建");
    find_input(ctx, window, vec![egui::Event::Text(name.into())]);
    click(ctx, window, confirm, PointerButton::Primary);
    await_label(ctx, window, name);
}

#[test]
fn create_in_root_folder_and_file_parent_through_the_tree_menu() {
    let directory = tempfile::tempdir().unwrap();
    let ctx = egui::Context::default();
    let mut window = Workspace::new(&ctx, Some(directory.path().to_owned()));
    ready(&ctx, &mut window);
    let blank = egui::pos2(40.0, 470.0);
    click(&ctx, &mut window, blank, PointerButton::Secondary);
    await_label(&ctx, &mut window, "New Folder…");
    assert!(
        !painted_text(&ctx, &mut window)
            .iter()
            .any(|(label, _)| label == "Delete…")
    );
    find_input(
        &ctx,
        &mut window,
        vec![key_event(Key::Escape, Modifiers::NONE)],
    );

    create_at(&ctx, &mut window, blank, "New Folder…", "模块");
    let nested = directory.path().join("模块");
    assert!(nested.is_dir());
    let folder = await_label(&ctx, &mut window, "模块");
    create_at(&ctx, &mut window, folder, "New File…", "main.rs");
    assert_eq!(std::fs::read(nested.join("main.rs")).unwrap(), b"");
    let file = await_label(&ctx, &mut window, "main.rs");
    create_at(&ctx, &mut window, file, "New Folder…", "同级目录");
    assert!(nested.join("同级目录").is_dir());
    assert!(!directory.path().join("同级目录").exists());
}

#[test]
fn delete_targets_the_right_clicked_file_or_folder_and_cancel_preserves_contents() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("示例.txt");
    let folder = directory.path().join("目录");
    std::fs::write(&file, "现有内容").unwrap();
    std::fs::create_dir(&folder).unwrap();
    let ctx = egui::Context::default();
    let mut window = Workspace::new(&ctx, Some(file.clone()));
    ready(&ctx, &mut window);
    window.open_current_path(&ctx, directory.path().to_owned());
    for target in [&folder, &file] {
        let row = await_label(
            &ctx,
            &mut window,
            target.file_name().unwrap().to_str().unwrap(),
        );
        click(&ctx, &mut window, row, PointerButton::Secondary);
        let delete = await_label(&ctx, &mut window, "Delete…");
        click(&ctx, &mut window, delete, PointerButton::Primary);
        await_label(&ctx, &mut window, "将此项目移到系统回收站？");
        await_label(&ctx, &mut window, target.to_str().unwrap());
        assert!(target.exists());
        let cancel = await_label(&ctx, &mut window, "取消");
        click(&ctx, &mut window, cancel, PointerButton::Primary);
        assert!(target.exists());
    }
    assert_eq!(window.documents.path(), Some(file.as_path()));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "现有内容");
}

#[test]
fn duplicate_file_creation_preserves_the_original_and_allows_editing_the_name() {
    let directory = tempfile::tempdir().unwrap();
    let existing = directory.path().join("已有.txt");
    std::fs::write(&existing, "原内容").unwrap();
    let ctx = egui::Context::default();
    let mut window = Workspace::new(&ctx, Some(directory.path().into()));
    ready(&ctx, &mut window);
    let file = await_label(&ctx, &mut window, "已有.txt");
    click(&ctx, &mut window, file, PointerButton::Secondary);
    let menu = await_label(&ctx, &mut window, "New File…");
    click(&ctx, &mut window, menu, PointerButton::Primary);
    await_label(&ctx, &mut window, "创建");
    find_input(
        &ctx,
        &mut window,
        vec![egui::Event::Text("已有.txt".into())],
    );
    find_input(
        &ctx,
        &mut window,
        vec![key_event(Key::Enter, Modifiers::NONE)],
    );
    await_label(&ctx, &mut window, "创建");
    find_input(
        &ctx,
        &mut window,
        vec![
            key_event(Key::A, Modifiers::COMMAND),
            egui::Event::Text("另一个.txt".into()),
        ],
    );
    find_input(
        &ctx,
        &mut window,
        vec![key_event(Key::Enter, Modifiers::NONE)],
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    let created = directory.path().join("另一个.txt");
    while window.documents.path() != Some(created.as_path()) {
        frame(&ctx, &mut window, Default::default());
        assert!(Instant::now() < deadline, "修正名称后应创建并打开文件");
    }
    assert_eq!(std::fs::read_to_string(existing).unwrap(), "原内容");
    assert_eq!(std::fs::read(created).unwrap(), b"");
}
