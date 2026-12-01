//! 重新解释无文件头的文本，以及后台创建独立编码副本的桌面入口。
use super::{Departure, Reader};
use eframe::egui;
use std::path::{Path, PathBuf};
use vast::{FileFormat, TextEncoding, TranscodeTask};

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
            .source_session()
            .filter(|session| session.path().is_some())
        else {
            return Some("请先保存文件，再选择编码重新打开。");
        };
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
        let Some(path) = self.source_session().and_then(|session| session.path()) else {
            return;
        };
        for encoding in ENCODINGS {
            let compatible =
                format.is_none_or(|f| !f.has_bom || f.encoding == encoding || encoding.is_gb());
            if ui
                .add_enabled_ui(compatible, |ui| {
                    ui.selectable_label(
                        format.is_some_and(|f| f.encoding == encoding),
                        encoding.name(),
                    )
                })
                .inner
                .clicked()
            {
                egui::Popup::close_all(ui.ctx());
                ui.close();
                self.load_file(ui.ctx(), path.to_owned(), Some(encoding));
                return;
            }
        }
    }

    pub(in crate::ui) fn encoding_menu(&mut self, ui: &mut egui::Ui) {
        let Some(session) = self.source_session() else {
            return;
        };
        let format = session.file_format();
        let path = session.path().map(Path::to_owned);
        if path.is_some() {
            ui.add_enabled_ui(self.encoding_reopen_blocker(format).is_none(), |ui| {
                ui.menu_button("Reopen with Encoding", |ui| {
                    self.reopen_encoding_choices(ui, format)
                });
            });
        }
        if let Some(job) = &self.copy_job {
            if ui.button("Cancel Encoded Copy").clicked() {
                job.cancel();
                ui.close();
            }
        } else if format.is_some() {
            ui.menu_button("Save Encoded Copy", |ui| {
                for encoding in ENCODINGS {
                    if encoding.is_gb() {
                        if ui.button(format!("{}…", encoding.name())).clicked() {
                            self.choose_copy_path(ui, path.as_deref(), encoding, false);
                        }
                        continue;
                    }
                    ui.menu_button(encoding.name(), |ui| {
                        for (label, bom) in [("With BOM…", true), ("Without BOM…", false)] {
                            if ui.button(label).clicked() {
                                self.choose_copy_path(ui, path.as_deref(), encoding, bom);
                            }
                        }
                    });
                }
            });
        }
    }

    fn choose_copy_path(
        &mut self,
        ui: &mut egui::Ui,
        source: Option<&Path>,
        encoding: TextEncoding,
        bom: bool,
    ) {
        ui.close();
        let mut dialog = rfd::FileDialog::new().set_title("Save Encoded Copy to a New File");
        if let Some(parent) = source.and_then(Path::parent) {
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
        let Some(session) = self.source_session() else {
            return;
        };
        let repaint = ctx.clone();
        match TranscodeTask::start(session, path, encoding, bom, move || {
            repaint.request_repaint()
        }) {
            Ok(task) => {
                self.copy_job = Some(task);
                self.copy_status = Some(format!("Saving {} copy…", encoding.name()));
            }
            Err(error) => self.notice = Some(error.to_string()),
        }
    }

    /// 关闭窗口时先取消转码并等待临时文件清理，再走原有的未保存确认。
    pub(super) fn poll_copy(&mut self, ctx: &egui::Context) -> bool {
        let Some(task) = &self.copy_job else {
            return false;
        };
        if ctx.input(|i| i.viewport().close_requested()) {
            self.close_after_copy = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            task.cancel();
        }
        if let Some(result) = task.poll() {
            self.copy_job = None;
            self.copy_status = None;
            match result {
                Ok(()) => self.copy_status = Some("Encoded copy saved.".to_owned()),
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
                    self.copy_status = Some("Encoded copy cancelled.".to_owned());
                }
                Err(error) => {
                    self.notice = Some(format!("Could not save the encoded copy: {error}"))
                }
            }
            if std::mem::take(&mut self.close_after_copy) {
                self.request_departure(ctx, Departure::Quit);
                return true;
            }
        }
        self.close_after_copy
    }
}
