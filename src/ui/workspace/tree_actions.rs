use super::{Pane, Workspace};
use crate::ui::folder_tree::{TreeAction, TreeChange};
use eframe::egui;
use std::{
    io,
    thread::{self, JoinHandle},
    time::Duration,
};

pub(super) enum TreeTask {
    Queued(TreeAction),
    Working(JoinHandle<io::Result<TreeChange>>),
}

impl Workspace {
    /// 一个确认只提交一次。回收前先让已发起的保存完成，避免写回和移动在同一路径上竞争。
    pub(super) fn update_tree_actions(&mut self, ctx: &egui::Context) {
        let Some(tree) = &mut self.folder else { return };
        if let Some(action) = tree.show_action_dialog(ctx) {
            self.tree_task = Some(TreeTask::Queued(action));
        }
        let Some(task) = self.tree_task.take() else {
            return;
        };
        let result = match task {
            TreeTask::Queued(action) => {
                if let TreeAction::Trash(path) = &action
                    && self
                        .panes
                        .values()
                        .filter_map(Pane::reader)
                        .any(|reader| reader.has_write_under(path))
                {
                    self.tree_task = Some(TreeTask::Queued(action));
                    ctx.request_repaint_after(Duration::from_millis(50));
                    return;
                }
                let root = tree.root().to_owned();
                match thread::Builder::new()
                    .name("vast-tree-action".into())
                    .spawn(move || action.apply(&root))
                {
                    Ok(task) => {
                        self.tree_task = Some(TreeTask::Working(task));
                        ctx.request_repaint();
                        return;
                    }
                    Err(error) => Err(io::Error::new(
                        error.kind(),
                        format!("无法启动目录操作：{error}"),
                    )),
                }
            }
            TreeTask::Working(task) => {
                if !task.is_finished() {
                    self.tree_task = Some(TreeTask::Working(task));
                    ctx.request_repaint_after(Duration::from_millis(50));
                    return;
                }
                task.join().unwrap_or_else(|_| {
                    Err(io::Error::other("目录操作线程意外退出，请核对目标路径"))
                })
            }
        };
        match result {
            Ok(change) => {
                tree.finish_action(None);
                tree.apply_change(&change);
                match change {
                    TreeChange::FileCreated(path) => self.open_current_path(ctx, path),
                    TreeChange::FolderCreated(_) => {}
                    TreeChange::Trashed(path) => {
                        for reader in self.panes.values_mut().filter_map(Pane::reader_mut) {
                            reader.on_tree_trashed(ctx, &path);
                        }
                    }
                }
            }
            Err(error) => tree.finish_action(Some(error.to_string())),
        }
        ctx.request_repaint();
    }
}
