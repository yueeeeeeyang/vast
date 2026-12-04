//! 重新解释无文件头的文本，以及后台创建独立编码副本的桌面入口。
use super::{Departure, Reader};
use crate::ui::submenu;
use eframe::egui;
use std::path::{Path, PathBuf};
use vast::{FileFormat, Session, TextEncoding, TranscodeTask};

const ENCODINGS: [TextEncoding; 5] = [
    TextEncoding::Utf8,
    TextEncoding::Utf16Le,
    TextEncoding::Utf16Be,
    TextEncoding::Gbk,
    TextEncoding::Gb18030,
];

impl Reader {
    /// 状态栏与右键菜单共用重开条件，防止重新读盘覆盖未保存的编辑。
    pub(in crate::ui) fn encoding_reopen_blocker(
        &self,
        format: Option<FileFormat>,
    ) -> Option<&'static str> {
        let Some(source) = self
            .documents
            .source()
            .filter(|session| session.path().is_some())
        else {
            return Some("请先保存文件，再选择编码重新打开。");
        };
        if source.is_decompiled() {
            return Some("反编译源码使用 UTF-8，原字节码没有文本编码。");
        }
        if self.files.task.is_some() {
            return Some("文件保存中，完成后可重新选择编码。");
        }
        if source.is_dirty() {
            return Some("请先保存已有修改，再选择编码重新打开。");
        }
        // UTF-8 文件头也可能是 GB 正文，允许用户显式选择 GB 来消解歧义。
        if format.is_some_and(|f| f.has_bom && f.encoding != TextEncoding::Utf8) {
            return Some("文件头已确定此文件的编码。");
        }
        None
    }

    /// 选项针对原始磁盘文件，JSON 格式化预览也应从同一路径重新解码。
    pub(in crate::ui) fn reopen_encoding_choices(
        &mut self,
        ui: &mut egui::Ui,
        format: Option<FileFormat>,
    ) {
        let Some(path) = self.documents.source().and_then(Session::path) else {
            return;
        };
        for encoding in ENCODINGS {
            let compatible =
                format.is_none_or(|f| !f.has_bom || f.encoding == encoding || encoding.is_gb());
            let current = format.is_some_and(|f| f.encoding == encoding);
            let choice = egui::Button::selectable(current, encoding.name());
            if ui.add_enabled(compatible, choice).clicked() {
                egui::Popup::close_all(ui.ctx());
                ui.close();
                self.load_file(ui.ctx(), path.to_owned(), Some(encoding));
                return;
            }
        }
    }

    pub(in crate::ui) fn encoding_menu(&mut self, ui: &mut egui::Ui) {
        let Some(session) = self.documents.source() else {
            return;
        };
        let format = session.file_format();
        let can_encode_copy = format.is_some() && !session.is_decompiled();
        if session.path().is_some() {
            ui.add_enabled_ui(self.encoding_reopen_blocker(format).is_none(), |ui| {
                submenu::button(ui, "Reopen with Encoding", |ui| {
                    self.reopen_encoding_choices(ui, format)
                });
            });
        }
        if let Some(job) = &self.copy_job {
            if ui.button("Cancel Encoded Copy").clicked() {
                job.cancel();
                ui.close();
            }
        } else if can_encode_copy {
            submenu::button(ui, "Save Encoded Copy", |ui| {
                for encoding in ENCODINGS {
                    if encoding.is_gb() {
                        if ui.button(format!("{}…", encoding.name())).clicked() {
                            self.choose_copy_path(ui, encoding, false);
                        }
                        continue;
                    }
                    submenu::button(ui, encoding.name(), |ui| {
                        for (label, bom) in [("With BOM…", true), ("Without BOM…", false)] {
                            if ui.button(label).clicked() {
                                self.choose_copy_path(ui, encoding, bom);
                            }
                        }
                    });
                }
            });
        }
    }

    fn choose_copy_path(&mut self, ui: &mut egui::Ui, encoding: TextEncoding, bom: bool) {
        ui.close();
        let mut dialog = rfd::FileDialog::new().set_title("Save Encoded Copy to a New File");
        if let Some(parent) = self
            .documents
            .source()
            .and_then(Session::path)
            .and_then(Path::parent)
        {
            dialog = dialog.set_directory(parent);
        }
        if let Some(target) = dialog.save_file() {
            self.start_copy(ui.ctx(), target, encoding, bom);
        }
    }

    pub(in crate::ui) fn start_copy(
        &mut self,
        ctx: &egui::Context,
        path: PathBuf,
        encoding: TextEncoding,
        bom: bool,
    ) {
        let Some(session) = self.documents.source() else {
            return;
        };
        let repaint = ctx.clone();
        match TranscodeTask::start(session, path, encoding, bom, move || {
            repaint.request_repaint()
        }) {
            Ok(task) => {
                self.copy_job = Some(task);
                self.notifications.copy_status = Some(format!("Saving {} copy…", encoding.name()));
            }
            Err(error) => self.notifications.message = Some(error.to_string()),
        }
    }

    /// 临时文件已清理后才移除任务；关窗期间的失败留在确认框中供用户处理。
    pub(super) fn poll_copy(&mut self) {
        let Some(result) = self.copy_job.as_ref().and_then(TranscodeTask::poll) else {
            return;
        };
        self.copy_job = None;
        self.show_copy_result(result);
    }

    /// 主动取消显示在状态栏；读写故障保留在当前窗格或待处理的离开对话框中。
    fn show_copy_result(&mut self, result: std::io::Result<()>) {
        self.notifications.copy_status = None;
        match result {
            Ok(()) => self.notifications.copy_status = Some("Encoded copy saved.".to_owned()),
            Err(error) if TranscodeTask::is_cancellation(&error) => {
                self.notifications.copy_status = Some("Encoded copy cancelled.".to_owned());
            }
            Err(error) => {
                let message = format!("无法保存编码副本：{error}");
                if self
                    .files
                    .pending
                    .as_ref()
                    .is_some_and(Departure::closes_editor)
                {
                    self.files.failure = Some(message);
                } else {
                    self.notifications.message = Some(message);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    #[test]
    fn interrupted_io_remains_visible_as_a_copy_failure() {
        let mut reader = Reader::default();
        reader.show_copy_result(Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "副本写入被中断",
        )));
        assert_eq!(
            reader.notifications.message.as_deref(),
            Some("无法保存编码副本：副本写入被中断")
        );
        assert!(reader.notifications.copy_status.is_none());
    }
}
