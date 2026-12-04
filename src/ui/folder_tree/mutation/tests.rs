use super::*;
use crate::ui::folder_tree::{PAGE_SIZE, Row};

#[test]
fn creation_accepts_one_name_and_never_overwrites_existing_entries() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let create = |name: &str| {
        TreeAction::NewFile {
            parent: root.into(),
            name: name.into(),
        }
        .apply(root)
    };
    for name in [
        "",
        "  ",
        ".",
        "..",
        "a/b",
        "../outside",
        "bad/",
        "/abs",
        "a\0b",
    ] {
        assert_eq!(
            create(name).unwrap_err().kind(),
            io::ErrorKind::InvalidInput,
            "{name:?}"
        );
    }
    #[cfg(windows)]
    for name in [r"a\b", "CON.txt", "Lpt2", "other:stream", "trim."] {
        assert_eq!(
            create(name).unwrap_err().kind(),
            io::ErrorKind::InvalidInput,
            "{name:?}"
        );
    }
    let path = root.join(".样本");
    assert_eq!(
        create(".样本").unwrap(),
        TreeChange::FileCreated(path.clone())
    );
    fs::write(&path, "现有内容").unwrap();
    assert_eq!(
        create(".样本").unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read_to_string(path).unwrap(), "现有内容");
    assert!(
        TreeAction::Trash(root.into())
            .apply_with(root, |_| panic!("不得回收根目录"))
            .is_err()
    );
}

#[test]
fn failed_recycling_leaves_the_item_and_success_purges_stale_pages() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("项目");
    fs::create_dir(&root).unwrap();
    let folder = root.join("目录");
    fs::create_dir(&folder).unwrap();
    for n in 0..PAGE_SIZE + 4 {
        fs::File::create(folder.join(n.to_string())).unwrap();
    }
    let mut tree = FolderTree::new(root.clone());
    tree.load(folder.clone());
    crate::ui::folder_tree::tests::settle(&mut tree);
    let file = tree.directories[&folder]
        .entries
        .first()
        .unwrap()
        .path()
        .to_owned();
    let action = TreeAction::Trash(file.clone());
    let failure = action
        .clone()
        .apply_with(&root, |_| Err(io::ErrorKind::PermissionDenied.into()))
        .unwrap_err();
    assert_eq!(failure.kind(), io::ErrorKind::PermissionDenied);
    assert!(file.exists());
    tree.load(folder.clone());
    tree.reveal_file(&file).unwrap();
    let change = action
        .apply_with(&root, |path| {
            fs::rename(path, temp.path().join("回收的文件"))
        })
        .unwrap();
    tree.apply_change(&change);
    crate::ui::folder_tree::tests::settle(&mut tree);
    assert!(tree.reveal.is_none());
    tree.load(folder.clone());
    crate::ui::folder_tree::tests::settle(&mut tree);
    assert!(
        tree.rows
            .iter()
            .all(|(_, row)| !matches!(row, Row::Entry(entry) if entry.path() == file))
    );
    let change = TreeAction::Trash(folder.clone())
        .apply_with(&root, |path| {
            fs::rename(path, temp.path().join("回收的目录"))
        })
        .unwrap();
    tree.apply_change(&change);
    assert!(!tree.directories.contains_key(&folder));
    assert!(matches!(&tree.rows[..], [(0, Row::Hint("空文件夹"))]));
}

#[cfg(unix)]
#[test]
fn trash_treats_a_symlink_as_an_entry_and_protects_the_workspace_root() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("项目");
    fs::create_dir(&root).unwrap();
    let link = root.join("上级链接");
    std::os::unix::fs::symlink(temp.path(), &link).unwrap();
    let same_root = link.join("项目");
    assert!(
        TreeAction::Trash(same_root)
            .apply_with(&root, |_| panic!("不得回收根目录"))
            .is_err()
    );
    TreeAction::Trash(link.clone())
        .apply_with(&root, |path| {
            assert_eq!(path, link);
            fs::rename(path, temp.path().join("回收的链接"))
        })
        .unwrap();
    assert!(root.is_dir() && !link.exists());
}
