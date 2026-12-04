//! 右键菜单只选择操作对象；输入名称或确认移动到回收站后才提交文件系统任务。
use super::{Entry, FolderTree};
use crate::ui::dialog;
use eframe::egui;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) enum TreeAction {
    NewFile { parent: PathBuf, name: String },
    NewFolder { parent: PathBuf, name: String },
    Trash(PathBuf),
}

pub(super) struct ActionDialog {
    action: TreeAction,
    focus_name: bool,
    submitted: bool,
    error: Option<String>,
}

impl ActionDialog {
    fn new(action: TreeAction) -> Self {
        Self {
            action,
            focus_name: true,
            submitted: false,
            error: None,
        }
    }
}

impl FolderTree {
    /// 按下右键时记录的条目决定操作路径，鼠标移到弹出菜单后仍指向同一项目。
    pub(super) fn context_menu(
        &mut self,
        ui: &egui::Ui,
        open: bool,
        selected: Option<&Path>,
    ) -> Result<(), String> {
        let id = ui.id().with("目录树右键菜单");
        if !ui.is_enabled() {
            egui::Popup::close_id(ui.ctx(), id);
            self.context_entry = None;
            return Ok(());
        }
        let active_file = selected.filter(|file| self.contains_file(file));
        let menu = egui::Popup::context_menu(&ui.response())
            .id(id)
            .open_memory(open.then_some(egui::SetOpenCommand::Bool(true)))
            .show(|ui| {
                let parent = match &self.context_entry {
                    Some(Entry::Directory(path)) => path,
                    Some(entry) => entry.path().parent().expect("树内条目必须有父目录"),
                    None => self.root(),
                };
                let action = if ui.button("New File…").clicked() {
                    Some(TreeAction::NewFile {
                        parent: parent.to_owned(),
                        name: String::new(),
                    })
                } else if ui.button("New Folder…").clicked() {
                    Some(TreeAction::NewFolder {
                        parent: parent.to_owned(),
                        name: String::new(),
                    })
                } else if let Some(entry) = &self.context_entry
                    && ui.button("Delete…").clicked()
                {
                    Some(TreeAction::Trash(entry.path().to_owned()))
                } else {
                    None
                };
                if let Some(action) = action {
                    self.action_dialog = Some(ActionDialog::new(action));
                    ui.close();
                    ui.ctx().request_repaint();
                }
                ui.separator();
                if ui
                    .add_enabled(
                        active_file.is_some(),
                        egui::Button::new("Reveal Active File"),
                    )
                    .clicked()
                {
                    ui.close();
                    self.reveal_file(active_file.expect("可定位的活动文件"))?;
                    ui.ctx().request_repaint();
                }
                if ui
                    .add_enabled(
                        self.directories.len() > 1 || self.reveal.is_some(),
                        egui::Button::new("Collapse All"),
                    )
                    .clicked()
                {
                    self.collapse_all();
                    ui.close();
                    ui.ctx().request_repaint();
                }
                Ok(())
            });
        if !egui::Popup::is_id_open(ui.ctx(), id) {
            self.context_entry = None;
        }
        menu.map_or(Ok(()), |menu| menu.inner)
    }

    pub(in crate::ui) fn has_action_dialog(&self) -> bool {
        self.action_dialog.is_some()
    }

    /// 提交后保留模态并等待后台结果，避免重复点击再次提交同一操作。
    pub(in crate::ui) fn show_action_dialog(&mut self, ctx: &egui::Context) -> Option<TreeAction> {
        let dialog_state = self.action_dialog.as_mut()?;
        let (heading, location, confirm) = match &dialog_state.action {
            TreeAction::NewFile { parent, .. } => ("新建文件", parent, "创建"),
            TreeAction::NewFolder { parent, .. } => ("新建文件夹", parent, "创建"),
            TreeAction::Trash(path) => ("将此项目移到系统回收站？", path, "移到回收站"),
        };
        let location = location.display().to_string();
        let modal = egui::Modal::new(egui::Id::new("目录树操作"))
            .frame(dialog::surface(&ctx.style().visuals).inner_margin(16))
            .show(ctx, |ui| {
                ui.set_width((ctx.content_rect().width() - 48.0).clamp(1.0, 400.0));
                ui.heading(heading);
                ui.add(egui::Label::new(&location).wrap());
                ui.add_space(8.0);
                if dialog_state.submitted {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("正在处理…");
                    });
                    return (false, false);
                }
                let mut enter = false;
                let mut can_submit = true;
                if let TreeAction::NewFile { name, .. } | TreeAction::NewFolder { name, .. } =
                    &mut dialog_state.action
                {
                    let edit = ui.add(
                        egui::TextEdit::singleline(name)
                            .hint_text("名称")
                            .desired_width(f32::INFINITY),
                    );
                    if std::mem::take(&mut dialog_state.focus_name) {
                        edit.request_focus();
                    }
                    if edit.changed() {
                        dialog_state.error = None;
                    }
                    can_submit = !name.is_empty();
                    enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                }
                if let Some(error) = &dialog_state.error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                ui.add_space(8.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let submit = ui
                        .add_enabled_ui(can_submit, |ui| {
                            dialog::action(ui, confirm, true).clicked()
                        })
                        .inner;
                    let cancel = dialog::action(ui, "取消", false).clicked();
                    (submit || can_submit && enter, cancel)
                })
                .inner
            });
        let (submit, cancel) = modal.inner;
        if !dialog_state.submitted && (cancel || modal.should_close()) {
            self.action_dialog = None;
            ctx.request_repaint();
        } else if submit {
            dialog_state.submitted = true;
            dialog_state.error = None;
            ctx.request_repaint();
            return Some(dialog_state.action.clone());
        }
        None
    }

    /// 失败保留目标、名称和错误供修正或取消，成功后关闭浮层并交还焦点。
    pub(in crate::ui) fn finish_action(&mut self, error: Option<String>) {
        if let Some(error) = error
            && let Some(dialog) = &mut self.action_dialog
        {
            dialog.submitted = false;
            dialog.focus_name = true;
            dialog.error = Some(error);
        } else {
            self.action_dialog = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirmed_trash_emits_only_one_request_and_failure_allows_retry() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("待回收");
        std::fs::write(&file, "样本").unwrap();
        let mut tree = FolderTree::new(directory.path().to_owned());
        let action = TreeAction::Trash(file.clone());
        tree.action_dialog = Some(ActionDialog::new(action.clone()));
        let ctx = egui::Context::default();
        let render = |tree: &mut FolderTree, events| {
            let mut request = None;
            let output = ctx.run(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ctx| {
                    if let Some(action) = tree.show_action_dialog(ctx) {
                        assert!(request.replace(action).is_none());
                    }
                },
            );
            (output, request)
        };
        for attempt in 0..2 {
            render(&mut tree, vec![]);
            let (output, request) = render(&mut tree, vec![]);
            assert!(request.is_none());
            let position = output
                .shapes
                .iter()
                .find_map(|item| match &item.shape {
                    egui::Shape::Text(text) if text.galley.text() == "移到回收站" => {
                        Some(text.pos + text.galley.size() * 0.5)
                    }
                    _ => None,
                })
                .expect("确认按钮应可见");
            for pressed in [true, false] {
                let (_, request) = render(
                    &mut tree,
                    vec![
                        egui::Event::PointerMoved(position),
                        egui::Event::PointerButton {
                            pos: position,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                );
                assert_eq!(request.as_ref(), (!pressed).then_some(&action));
            }
            assert!(render(&mut tree, vec![]).1.is_none());
            tree.finish_action((attempt == 0).then(|| "回收站暂不可用".into()));
        }
        assert!(!tree.has_action_dialog());
        assert_eq!(std::fs::read_to_string(file).unwrap(), "样本");
    }
}
