use super::*;
use std::time::Instant;

pub(super) fn settle(tree: &mut FolderTree) {
    let ctx = egui::Context::default();
    let deadline = Instant::now() + Duration::from_secs(5);
    while tree
        .directories
        .values()
        .any(|directory| matches!(directory.state, ListingState::Loading(_)))
    {
        assert!(Instant::now() < deadline, "目录读取超时");
        tree.poll(&ctx);
        thread::yield_now();
    }
}

fn paths(tree: &FolderTree) -> Vec<&Path> {
    tree.rows
        .iter()
        .filter_map(|(_, row)| match row {
            Row::Entry(entry) => Some(entry.path()),
            _ => None,
        })
        .collect()
}

fn tree_frame(
    ctx: &egui::Context,
    tree: &mut FolderTree,
    events: Vec<egui::Event>,
) -> (egui::FullOutput, Option<PathBuf>) {
    let mut opened = None;
    let output = ctx.run(
        egui::RawInput {
            events,
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| opened = tree.show(ui, None).unwrap());
        },
    );
    (output, opened)
}

fn primary_button(pos: egui::Pos2, pressed: bool) -> egui::Event {
    egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    }
}

fn await_reveal(tree: &mut FolderTree, file: &Path) -> Result<usize, String> {
    let ctx = egui::Context::default();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(index) = tree.poll_reveal(&ctx, Some(file))? {
            return Ok(index);
        }
        assert!(Instant::now() < deadline, "定位文件超时");
        thread::yield_now();
    }
}

#[test]
fn reveal_opens_only_the_target_branch_without_reading_every_page() {
    let temp = tempfile::tempdir().unwrap();
    let unrelated = temp.path().join("其他目录");
    fs::create_dir(&unrelated).unwrap();
    let nested = temp.path().join("目录").join("子目录");
    fs::create_dir_all(&nested).unwrap();
    for index in 0..PAGE_SIZE + 10 {
        fs::write(nested.join(index.to_string()), "").unwrap();
    }
    let mut tree = FolderTree::new(temp.path().into());
    settle(&mut tree);
    tree.load(nested.parent().unwrap().into());
    tree.load(nested.clone());
    settle(&mut tree);
    let target = (0..PAGE_SIZE + 10)
        .map(|index| nested.join(index.to_string()))
        .find(|path| !paths(&tree).contains(&path.as_path()))
        .unwrap();
    tree.reveal_file(&target).unwrap();
    let index = await_reveal(&mut tree, &target).unwrap();
    assert!(matches!(&tree.rows[index].1, Row::Entry(Entry::File(path)) if path == &target));
    let directory = &tree.directories[&nested];
    assert_eq!(directory.entries.len(), PAGE_SIZE + 1);
    assert!(matches!(directory.state, ListingState::More(_)));
    assert!(!tree.directories.contains_key(&unrelated));
    tree.load(nested.clone());
    settle(&mut tree);
    assert_eq!(tree.directories[&nested].entries.len(), PAGE_SIZE + 10);
}

#[test]
fn stale_or_changed_active_files_never_expand_the_tree() {
    let temp = tempfile::tempdir().unwrap();
    let directory = temp.path().join("目录");
    fs::create_dir(&directory).unwrap();
    let missing = directory.join("已移动.txt");
    let mut tree = FolderTree::new(temp.path().into());
    settle(&mut tree);
    assert!(!tree.contains_file(temp.path()));
    assert!(!tree.contains_file(&temp.path().join("../其他文件")));
    assert!(!tree.contains_file(temp.path().parent().unwrap()));
    assert!(tree.reveal_file(temp.path().parent().unwrap()).is_err());
    tree.reveal_file(&missing).unwrap();
    assert!(
        await_reveal(&mut tree, &missing)
            .unwrap_err()
            .contains("已移动.txt")
    );
    assert!(!tree.directories.contains_key(&directory));
    fs::write(&missing, "正文").unwrap();
    tree.reveal_file(&missing).unwrap();
    assert_eq!(
        tree.poll_reveal(&egui::Context::default(), None).unwrap(),
        None
    );
    assert!(tree.reveal.is_none());
    assert!(!tree.directories.contains_key(&directory));
}

#[test]
fn tree_reads_open_directories_and_sorts_folders_before_files() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("目录");
    let nested = dir.join("说明.txt");
    let first = temp.path().join("a.rs");
    let last = temp.path().join("z.rs");
    fs::create_dir(&dir).unwrap();
    for path in [&last, &nested, &first] {
        fs::write(path, "").unwrap();
    }
    let mut tree = FolderTree::new(temp.path().into());
    settle(&mut tree);
    assert_eq!(paths(&tree), [&dir, &first, &last]);
    assert!(tree.rows.iter().all(|(depth, _)| *depth == 0));
    tree.load(dir.clone());
    settle(&mut tree);
    assert_eq!(paths(&tree), [&dir, &nested, &first, &last]);
    assert_eq!(tree.rows[1].0, 1);
    tree.collapse(&dir);
    assert_eq!(paths(&tree), [&dir, &first, &last]);
    fs::remove_file(nested).unwrap();
    tree.load(dir);
    settle(&mut tree);
    assert!(
        tree.rows
            .iter()
            .any(|(depth, row)| *depth == 1 && matches!(row, Row::Hint("空文件夹")))
    );
}

#[test]
fn large_directory_continues_from_its_cursor_without_skipping_files() {
    let temp = tempfile::tempdir().unwrap();
    for index in 0..PAGE_SIZE + 2 {
        fs::write(temp.path().join(index.to_string()), "").unwrap();
    }
    let mut tree = FolderTree::new(temp.path().into());
    settle(&mut tree);
    assert_eq!(paths(&tree).len(), PAGE_SIZE);
    assert!(matches!(tree.rows.last(), Some((0, Row::More(path))) if path == temp.path()));
    tree.collapse_all();
    tree.load(temp.path().into());
    settle(&mut tree);
    assert_eq!(paths(&tree).len(), PAGE_SIZE + 2);
    assert!(paths(&tree).is_sorted());
    assert!(!tree.rows.iter().any(|(_, row)| matches!(row, Row::More(_))));
}

#[test]
fn missing_directory_offers_retry_and_can_recover() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("目录");
    let mut tree = FolderTree::new(dir.clone());
    assert!(matches!(
        tree.rows.as_slice(),
        [(0, Row::Hint("正在读取…"))]
    ));
    tree.collapse_all();
    settle(&mut tree);
    assert!(
        matches!(tree.rows.as_slice(), [(0, Row::Retry(path, reason))] if path == &dir && !reason.is_empty())
    );
    let ctx = egui::Context::default();
    crate::ui::fonts::install_fonts(&ctx).unwrap();
    let (output, _) = tree_frame(&ctx, &mut tree, vec![]);
    let retry = output
        .shapes
        .iter()
        .find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.text().starts_with("重试") => {
                Some(text.visual_bounding_rect().center())
            }
            _ => None,
        })
        .expect("根目录读取失败时第一行应可点击重试");
    fs::create_dir(&dir).unwrap();
    tree_frame(
        &ctx,
        &mut tree,
        vec![
            egui::Event::PointerMoved(retry),
            primary_button(retry, true),
        ],
    );
    tree_frame(&ctx, &mut tree, vec![primary_button(retry, false)]);
    settle(&mut tree);
    assert!(matches!(tree.rows.as_slice(), [(0, Row::Hint("空文件夹"))]));
}

#[test]
fn collapse_all_cancels_reveal_and_keeps_top_level_children() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("目录");
    let child = dir.join("说明.txt");
    let first = temp.path().join("第一层.txt");
    fs::create_dir(&dir).unwrap();
    fs::write(&child, "").unwrap();
    fs::write(&first, "").unwrap();
    let mut tree = FolderTree::new(temp.path().into());
    settle(&mut tree);
    tree.load(dir.clone());
    settle(&mut tree);
    tree.reveal_file(&child).unwrap();
    tree.collapse_all();
    assert!(tree.reveal.is_none());
    assert_eq!(paths(&tree), [&dir, &first]);
    assert_eq!(tree.directories.keys().collect::<Vec<_>>(), [temp.path()]);
    tree.reveal_file(&first).unwrap();
    assert_eq!(await_reveal(&mut tree, &first).unwrap(), 1);
    tree.reveal_file(&child).unwrap();
    assert_eq!(await_reveal(&mut tree, &child).unwrap(), 1);
    assert!(matches!(&tree.rows[1], (1, Row::Entry(Entry::File(path))) if path == &child));
}

#[cfg(unix)]
#[test]
fn directory_links_cannot_expand_into_ancestors_and_broken_links_keep_their_names() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let cycle = temp.path().join("返回");
    let missing = temp.path().join("失效");
    symlink(temp.path(), &cycle).unwrap();
    symlink(temp.path().join("不存在"), &missing).unwrap();
    let mut tree = FolderTree::new(temp.path().into());
    settle(&mut tree);
    assert!(tree.rows.iter().any(
        |(_, row)| matches!(row, Row::Entry(Entry::Unavailable(path, _)) if path == &missing)
    ));
    tree.load(cycle.clone());
    settle(&mut tree);
    assert!(tree.rows.iter().any(|(_, row)| matches!(row, Row::Retry(path, reason) if path == &cycle && reason.contains("上级目录"))));
}

#[test]
fn reordering_rows_during_a_click_does_not_open_the_replacement_file() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("b.txt"), "").unwrap();
    let mut tree = FolderTree::new(temp.path().into());
    settle(&mut tree);
    let ctx = egui::Context::default();
    crate::ui::fonts::install_fonts(&ctx).unwrap();
    let frame = |tree: &mut FolderTree, events| tree_frame(&ctx, tree, events);
    let (initial, _) = frame(&mut tree, vec![]);
    let pos = initial
        .shapes
        .iter()
        .find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.text() == "b.txt" => {
                Some(text.visual_bounding_rect().center())
            }
            _ => None,
        })
        .unwrap();
    let press = |pressed| primary_button(pos, pressed);
    frame(&mut tree, vec![egui::Event::PointerMoved(pos), press(true)]);
    let first = temp.path().join("a.txt");
    tree.directories
        .get_mut(temp.path())
        .unwrap()
        .entries
        .insert(Entry::File(first.clone()));
    tree.rebuild_rows();
    frame(&mut tree, vec![]);
    assert_eq!(frame(&mut tree, vec![press(false)]).1, None);
    frame(&mut tree, vec![press(true)]);
    assert_eq!(frame(&mut tree, vec![press(false)]).1, Some(first));
}
