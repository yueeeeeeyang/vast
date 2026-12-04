//! 系统回收站按原始目录项操作，文件夹和符号链接均作为单个项目交给平台。
use std::{io, path::Path};

#[cfg(windows)]
#[path = "trash/windows.rs"]
mod windows;

/// 只接受树中明确选择的绝对路径；保留末级符号链接，由系统返回回收失败的原因。
pub(super) fn move_to_trash(path: &Path) -> io::Result<()> {
    if !path.is_absolute()
        || path.file_name().is_none()
        || path
            .components()
            .any(|part| part == std::path::Component::ParentDir)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "请选择要移到回收站的文件或文件夹",
        ));
    }
    let metadata = path.symlink_metadata()?;
    if !(metadata.is_file() || metadata.is_dir() || metadata.is_symlink()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "此目录项不支持移到回收站",
        ));
    }
    recycle(path)
}

#[cfg(target_os = "macos")]
fn recycle(path: &Path) -> io::Result<()> {
    use objc2_foundation::{NSFileManager, NSURL};
    let url = NSURL::from_file_path(path)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "回收站无法识别此路径"))?;
    NSFileManager::defaultManager()
        .trashItemAtURL_resultingItemURL_error(&url, None)
        .map_err(|error| io::Error::other(error.to_string()))
}

#[cfg(windows)]
use windows::recycle;

#[cfg(target_os = "linux")]
fn recycle(path: &Path) -> io::Result<()> {
    gio_trash(async_process::Command::new("gio"), path)
}

#[cfg(target_os = "linux")]
fn gio_trash(mut command: async_process::Command, path: &Path) -> io::Result<()> {
    use std::time::Duration;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()?;
    command.args(["trash", "--"]).arg(path).kill_on_drop(true);
    // GIO 将恢复信息写入桌面回收站。挂载点不支持回收时，保留其错误供用户查看。
    let output = runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(60), command.output())
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "系统回收站未及时返回结果"))?
            .map_err(|error| io::Error::new(error.kind(), format!("无法运行 gio trash：{error}")))
    })?;
    if output.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "系统回收失败（{}）：{}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )))
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn recycle(_: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "当前平台不支持系统回收站",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_and_missing_paths_do_not_touch_existing_entries() {
        let directory = tempfile::tempdir().unwrap();
        let existing = directory.path().join("保留.txt");
        std::fs::write(&existing, b"original").unwrap();
        let root = directory.path().ancestors().last().unwrap();
        let parent_reference = directory.path().join("../item");
        for path in [
            root,
            Path::new(""),
            Path::new("relative"),
            &parent_reference,
        ] {
            assert_eq!(
                move_to_trash(path).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
        assert_eq!(
            move_to_trash(&directory.path().join("missing"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
        assert_eq!(std::fs::read(existing).unwrap(), b"original");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn desktop_trash_keeps_contents_links_and_restore_information() {
        use std::{fs, os::unix::fs::symlink};
        let directory = tempfile::tempdir().unwrap();
        // 子进程使用独立的桌面数据目录，测试产生的回收记录也由临时目录清理。
        let data_home = directory.path().join("desktop");
        fs::create_dir(&data_home).unwrap();
        let source = directory.path().join("folder");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("item"), b"original").unwrap();
        let link = directory.path().join("link");
        symlink(&source, &link).unwrap();
        for path in [&link, &source] {
            let mut gio = async_process::Command::new("gio");
            gio.env("XDG_DATA_HOME", &data_home)
                .env("HOME", directory.path());
            gio_trash(gio, path).unwrap();
            assert_eq!(
                path.symlink_metadata().unwrap_err().kind(),
                io::ErrorKind::NotFound
            );
            let filename = path.file_name().unwrap().to_str().unwrap();
            let info =
                fs::read_to_string(data_home.join(format!("Trash/info/{filename}.trashinfo")))
                    .unwrap();
            assert!(
                info.lines()
                    .any(|line| line.starts_with("Path=") && line.ends_with(filename))
            );
            assert!(info.lines().any(|line| line.starts_with("DeletionDate=")));
        }
        let files = data_home.join("Trash/files");
        assert_eq!(fs::read_link(files.join("link")).unwrap(), source);
        assert_eq!(fs::read(files.join("folder/item")).unwrap(), b"original");
    }
}
