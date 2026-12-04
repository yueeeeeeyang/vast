//! 媒体使用独立的只读视图，后台完成文件读取和解码，纹理由当前窗格持有。
mod font;
mod image;

use eframe::egui;
use std::{
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use vast::ReadTask;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MediaKind {
    Image,
    Font,
}

impl MediaKind {
    pub(super) fn for_path(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        Self::for_extension(&extension)
    }

    /// 树图标和打开入口使用同一组小写扩展名，以便两处识别同样的文件。
    pub(super) fn for_extension(extension: &str) -> Option<Self> {
        if image::supports_extension(extension) {
            Some(Self::Image)
        } else if font::supports_extension(extension) {
            Some(Self::Font)
        } else {
            None
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Image => "图片预览",
            Self::Font => "字体预览",
        }
    }
}

pub(super) fn is_svg(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("svg"))
}

enum Decoded {
    Image(image::ImagePreview),
    Font(font::FontPreview),
}

enum LoadState {
    Loading(ReadTask<Decoded>),
    Ready(Decoded),
    Failed(String),
}

pub(super) struct MediaPreview {
    path: PathBuf,
    kind: MediaKind,
    state: LoadState,
}

impl MediaPreview {
    /// 每次打开独占一个任务；切换文件时丢弃接收端，旧任务不能覆盖新窗格。
    pub(super) fn open(ctx: &egui::Context, path: &Path, kind: MediaKind) -> io::Result<Self> {
        let path = std::path::absolute(path)?;
        let source = path.clone();
        let max_side = ctx.input(|input| input.max_texture_side);
        let repaint = ctx.clone();
        let task = ReadTask::spawn(
            "vast-media-preview",
            "媒体预览线程意外退出",
            Arc::new(move || repaint.request_repaint()),
            move |cancelled| {
                let limit = match kind {
                    MediaKind::Image => image::MAX_FILE_BYTES,
                    MediaKind::Font => font::MAX_FILE_BYTES,
                };
                let bytes = read_file(&source, limit, cancelled)?;
                match kind {
                    MediaKind::Image => image::ImagePreview::decode(&bytes, cancelled, max_side)
                        .map(Decoded::Image)
                        .map_err(io::Error::other),
                    MediaKind::Font => {
                        font::FontPreview::decode(&bytes, cancelled).map(Decoded::Font)
                    }
                }
            },
        )?;
        Ok(Self {
            path,
            kind,
            state: LoadState::Loading(task),
        })
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn kind(&self) -> MediaKind {
        self.kind
    }

    pub(super) fn poll(&mut self) {
        if let LoadState::Loading(task) = &self.state
            && let Some(result) = task.poll()
        {
            self.state = match result {
                Ok(preview) => LoadState::Ready(preview),
                Err(error) => {
                    LoadState::Failed(format!("无法预览 {}：{error}", self.path.display()))
                }
            };
        }
    }

    /// 分屏打开操作只有在解码成功后才能替换原终端或创建窗格。
    pub(super) fn open_result(&self) -> Result<bool, &str> {
        match &self.state {
            LoadState::Loading(_) => Ok(false),
            LoadState::Ready(_) => Ok(true),
            LoadState::Failed(error) => Err(error),
        }
    }

    pub(super) fn show(&mut self, ui: &mut egui::Ui) {
        match &mut self.state {
            LoadState::Ready(Decoded::Image(image)) => image.show(ui),
            LoadState::Ready(Decoded::Font(font)) => font.show(ui),
            state => {
                ui.centered_and_justified(|ui| match state {
                    LoadState::Failed(error) => {
                        ui.colored_label(ui.visuals().error_fg_color, &*error)
                    }
                    _ => ui.spinner().on_hover_text("正在加载预览…"),
                });
            }
        }
    }
}

/// 读取时再次检查长度，文件在打开后增长也不会突破预算；窗格关闭后及时中止读取。
fn read_file(path: &Path, limit: u64, cancelled: &AtomicBool) -> io::Result<Vec<u8>> {
    let too_large = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("文件超过预览上限（{} MiB）", limit / (1024 * 1024)),
        )
    };
    if !path.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "只能预览普通文件",
        ));
    }
    let mut source = File::open(path)?;
    let length = source.metadata()?.len();
    if length > limit {
        return Err(too_large());
    }
    let mut bytes = Vec::with_capacity(length as usize);
    let mut chunk = [0; 64 * 1024];
    loop {
        if cancelled.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let count = match source.read(&mut chunk) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if count == 0 {
            return Ok(bytes);
        }
        if bytes.len() as u64 + count as u64 > limit {
            return Err(too_large());
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capped_file_read_checks_size_type_and_cancellation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample");
        std::fs::write(&path, b"file").unwrap();
        let running = AtomicBool::default();
        assert_eq!(read_file(&path, 4, &running).unwrap(), b"file");
        assert_eq!(
            read_file(&path, 3, &running).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            read_file(dir.path(), 4, &running).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            read_file(&path, 4, &AtomicBool::new(true))
                .unwrap_err()
                .kind(),
            io::ErrorKind::Interrupted
        );
    }
}
