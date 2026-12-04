use super::{Entry, FolderTree, ListingState, Page, canonical_directory, read_page};
use eframe::egui;
use std::{
    fs, io,
    path::{Path, PathBuf},
    thread::{self, JoinHandle},
    time::Duration,
};

pub(super) struct RevealFile {
    path: PathBuf,
    task: JoinHandle<io::Result<Vec<Branch>>>,
}

struct Branch {
    parent: PathBuf,
    child: Entry,
    first_page: Option<Page>,
}

/// 已知文件的完整路径，只读祖先目录的首页并直接补入路径上的子项，避免枚举目录的其余页。
fn read_branch(file: &Path, children: Vec<(PathBuf, bool)>) -> io::Result<Vec<Branch>> {
    if !fs::metadata(file)?.is_file() {
        return Err(io::Error::other("目标不是普通文件"));
    }
    let mut ancestors = Vec::with_capacity(children.len());
    let mut branches = Vec::with_capacity(children.len());
    for (child, needs_page) in children {
        let parent = child.parent().expect("树内子项必须有父目录").to_owned();
        let first_page = if needs_page {
            let page = read_page(&parent, &ancestors, None)?;
            ancestors.push(page.canonical.clone());
            Some(page)
        } else {
            ancestors.push(canonical_directory(&parent, &ancestors)?);
            None
        };
        let child = if child == file {
            Entry::File(child)
        } else {
            Entry::Directory(child)
        };
        branches.push(Branch {
            parent,
            child,
            first_page,
        });
    }
    Ok(branches)
}

impl FolderTree {
    /// 外部文件、草稿和终端在这棵树中没有可定位的行。
    pub(super) fn contains_file(&self, path: &Path) -> bool {
        super::is_tree_child(&self.root, path)
    }

    /// 校验活动路径并合并同一文件的定位请求，后台线程只处理这条路径的祖先。
    pub(super) fn reveal_file(&mut self, file: &Path) -> Result<(), String> {
        if !self.contains_file(file) {
            return Err(format!("无法定位 {}：文件不在当前目录中", file.display()));
        }
        if self
            .reveal
            .as_ref()
            .is_some_and(|pending| pending.path == file)
        {
            return Ok(());
        }
        let mut children: Vec<_> = file
            .ancestors()
            .take_while(|path| *path != self.root)
            .map(|child| {
                let parent = child.parent().expect("树内子项必须有父目录");
                let needs_page = self.directories.get(parent).is_none_or(|directory| {
                    directory.canonical.is_none()
                        || matches!(directory.state, ListingState::Failed(_))
                });
                (child.to_owned(), needs_page)
            })
            .collect();
        children.reverse();
        let path = file.to_owned();
        let task = thread::Builder::new()
            .name("vast-folder-reveal".into())
            .spawn(move || read_branch(&path, children))
            .map_err(|error| format!("无法启动文件定位 {}：{error}", file.display()))?;
        self.reveal = Some(RevealFile {
            path: file.to_owned(),
            task,
        });
        Ok(())
    }

    /// 只提交仍属于活动文档的结果，返回可见行索引供虚拟滚动区定位。
    pub(super) fn poll_reveal(
        &mut self,
        ctx: &egui::Context,
        selected: Option<&Path>,
    ) -> Result<Option<usize>, String> {
        let Some(request) = &self.reveal else {
            return Ok(None);
        };
        if Some(request.path.as_path()) != selected {
            self.reveal = None;
            return Ok(None);
        }
        if !request.task.is_finished() {
            ctx.request_repaint_after(Duration::from_millis(50));
            return Ok(None);
        }
        let request = self.reveal.take().expect("定位任务已完成");
        let branches = request
            .task
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("文件定位线程意外退出")))
            .map_err(|error| format!("无法定位 {}：{error}", request.path.display()))?;
        for branch in branches {
            let directory = self.directories.entry(branch.parent).or_default();
            if let Some(page) = branch.first_page {
                directory.merge_page(page);
            }
            if !directory.entries.contains(&branch.child) {
                directory
                    .entries
                    .retain(|entry| entry.path() != branch.child.path());
                directory.entries.insert(branch.child);
            }
        }
        self.rebuild_rows();
        let index = self.rows.iter().position(|(_, row)| {
            matches!(row, super::Row::Entry(Entry::File(path)) if *path == request.path)
        }).ok_or_else(|| format!("无法定位 {}：目录树中找不到文件", request.path.display()))?;
        Ok(Some(index))
    }
}
