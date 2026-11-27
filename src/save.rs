//! 小文件保存。后台写出一个固定版本，只有成功替换目标后才推进保存基线。
mod platform;

use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufWriter, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
};

use crate::{Session, storage::Source};

struct SavePermit(Arc<AtomicBool>);

impl Drop for SavePermit {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

struct Replacement {
    source: Arc<Source>,
    sync_result: io::Result<()>,
}

/// 一次后台安全保存。窗口在收到唤醒后调用 poll，保存期间仍可继续编辑。
pub struct SaveTask {
    permit: Arc<SavePermit>,
    revision: u64,
    completed: Receiver<io::Result<Replacement>>,
}

impl SaveTask {
    /// 固定当前修改版本并启动写入。无修改时返回 InvalidInput，已有保存时返回 WouldBlock。
    pub fn start(session: &Session, notify: impl FnOnce() + Send + 'static) -> io::Result<Self> {
        let snapshot = session.edit_snapshot()?;
        if !session.is_dirty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "There are no changes to save",
            ));
        }
        let baseline = session.save_source()?;
        session
            .save_in_progress
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| {
                io::Error::new(io::ErrorKind::WouldBlock, "A save is already in progress")
            })?;
        let permit = Arc::new(SavePermit(session.save_in_progress.clone()));
        let worker_permit = permit.clone();
        let revision = snapshot.revision();
        let (sender, completed) = mpsc::channel();
        thread::Builder::new()
            .name("vast-save".into())
            .spawn(move || {
                // 即使调用者提前释放任务，也要等正在执行的替换结束才能开始下一次保存。
                let result = write_version(&baseline, |writer| snapshot.write_to(writer));
                drop(worker_permit);
                if sender.send(result).is_ok() {
                    notify();
                }
            })?;
        Ok(Self {
            permit,
            revision,
            completed,
        })
    }

    /// 返回 None 表示仍在写入；返回 Some 后应释放任务。只有提交的版本被标记为已保存。
    pub fn poll(&self, session: &mut Session) -> Option<io::Result<()>> {
        if !Arc::ptr_eq(&self.permit.0, &session.save_in_progress) {
            return Some(Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "The save result belongs to another document",
            )));
        }
        let result = match self.completed.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => {
                return Some(Err(io::Error::other("The save ended without a result")));
            }
        };
        Some(result.and_then(|replacement| {
            let confirmed = replacement.sync_result.is_ok().then_some(self.revision);
            session.mark_saved(confirmed, replacement.source);
            replacement.sync_result
        }))
    }
}

/// 写入、权限处理和快照校验都在替换前完成。同步目录失败须区分为“已替换”。
fn write_version(
    expected: &Source,
    write: impl FnOnce(&mut BufWriter<&File>) -> io::Result<()>,
) -> io::Result<Replacement> {
    expected.validate()?;
    // 跟随用户打开的符号链接写入其目标，保留链接本身。相对路径在此也取得完整父目录。
    let path = fs::canonicalize(expected.path())?;
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Could not determine the file’s parent folder"))?;
    if expected.is_read_only()? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "The destination file is read-only",
        ));
    }
    let original = OpenOptions::new().read(true).write(true).open(&path)?;
    #[cfg(unix)]
    let (output, temp_path) = tempfile::Builder::new()
        .prefix(".vast-")
        .tempfile_in(parent)?
        .into_parts();
    #[cfg(windows)]
    let (output, temp_path) = platform::prepare_output(original, &path, parent)?;
    {
        let mut writer = BufWriter::new(&output);
        write(&mut writer)?;
        writer.flush()?;
    }
    #[cfg(unix)]
    {
        platform::permissions(&original, &output)?;
        drop(original);
    }
    output.sync_all()?;
    let readable = File::open(&temp_path)?;
    if same_file::Handle::from_file(output.try_clone()?)?
        != same_file::Handle::from_file(readable.try_clone()?)?
    {
        return Err(io::Error::other("The temporary save file was replaced"));
    }
    drop(output);
    let new_source = Source::from_file(expected.path(), readable)?;
    #[cfg(unix)]
    let directory = File::open(parent)?;
    expected.validate()?;
    if fs::canonicalize(expected.path())? != path {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The destination path changed during the save",
        ));
    }
    if expected.is_read_only()? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "The destination file became read-only",
        ));
    }
    platform::replace(temp_path, &path)?;
    #[cfg(unix)]
    let sync_result = directory.sync_all().map_err(|e| {
        io::Error::new(
            e.kind(),
            format!("The file was replaced, but the folder could not be synced to disk: {e}"),
        )
    });
    #[cfg(windows)]
    let sync_result = Ok(());
    Ok(Replacement {
        source: Arc::new(new_source),
        sync_result,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_write_keeps_the_original_and_removes_the_partial_file() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("输入.txt");
        fs::write(&target, "原文").unwrap();
        let source = Source::open(&target).unwrap();
        let result = write_version(&source, |writer| {
            writer.write_all(b"partial")?;
            Err(io::Error::new(io::ErrorKind::StorageFull, "磁盘空间不足"))
        });
        assert!(matches!(result, Err(e) if e.kind() == io::ErrorKind::StorageFull));
        assert_eq!(fs::read_to_string(&target).unwrap(), "原文");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_same_length_external_replacement_wins_even_after_writing_starts() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("文本.txt");
        fs::write(&target, b"old").unwrap();
        let source = Source::open(&target).unwrap();
        let result = write_version(&source, |writer| {
            writer.write_all(b"edit")?;
            let mut outside = tempfile::NamedTempFile::new_in(directory.path())?;
            outside.write_all(b"new")?;
            let mut outside = outside.into_temp_path();
            fs::rename(&outside, &target)?;
            outside.disable_cleanup(true);
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&target).unwrap(), b"new");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[test]
    fn changing_to_read_only_during_save_keeps_the_original() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("变为只读.txt");
        fs::write(&target, b"old").unwrap();
        let source = Source::open(&target).unwrap();
        let previous = fs::metadata(&target).unwrap().permissions();
        let mut read_only = previous.clone();
        read_only.set_readonly(true);
        let result = write_version(&source, |writer| {
            fs::set_permissions(&target, read_only)?;
            writer.write_all(b"new")
        });
        fs::set_permissions(&target, previous).unwrap();
        assert!(matches!(result, Err(e) if e.kind() == io::ErrorKind::PermissionDenied));
        assert_eq!(fs::read(&target).unwrap(), b"old");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    fn open_editable(path: &std::path::Path) -> Session {
        let reader = thread::current();
        let mut session = Session::open(path.into(), move || reader.unpark()).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !session.is_editable() {
            assert!(std::time::Instant::now() < deadline, "等待文件打开超时");
            thread::park_timeout(deadline.saturating_duration_since(std::time::Instant::now()));
            session.poll();
            assert!(session.error().is_none(), "{:?}", session.error());
        }
        session
    }

    #[test]
    fn saving_a_clean_document_keeps_its_original_file_identity() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let session = open_editable(file.path());
        let identity = same_file::Handle::from_path(file.path()).unwrap();
        assert!(
            matches!(SaveTask::start(&session, || {}), Err(e) if e.kind() == io::ErrorKind::InvalidInput)
        );
        assert_eq!(same_file::Handle::from_path(file.path()).unwrap(), identity);
    }

    #[test]
    fn uncertain_sync_adopts_the_new_file_identity_and_allows_retry() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("持久化确认.txt");
        fs::write(&target, b"old").unwrap();
        let mut session = open_editable(&target);
        session.replace(0..3, "new").unwrap();
        let snapshot = session.edit_snapshot().unwrap();
        let mut replacement = write_version(&session.save_source().unwrap(), |writer| {
            snapshot.write_to(writer)
        })
        .unwrap();
        replacement.sync_result = Err(io::Error::other("文件已替换，目录同步失败"));
        let (sender, completed) = mpsc::channel();
        assert!(
            sender.send(Ok(replacement)).is_ok(),
            "保存结果接收器仍在等待"
        );
        let task = SaveTask {
            permit: Arc::new(SavePermit(session.save_in_progress.clone())),
            revision: snapshot.revision(),
            completed,
        };
        assert!(task.poll(&mut session).unwrap().is_err());
        assert!(session.is_dirty());
        assert_eq!(fs::read(&target).unwrap(), b"new");
        drop(task);
        let (notify, ready) = mpsc::channel();
        let retry = SaveTask::start(&session, move || notify.send(()).unwrap()).unwrap();
        ready
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        retry.poll(&mut session).unwrap().unwrap();
        assert!(!session.is_dirty());
        assert_eq!(fs::read(&target).unwrap(), b"new");
    }

    #[test]
    #[cfg(windows)]
    fn replacing_the_default_stream_preserves_named_ntfs_streams() {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Security::{
            DACL_SECURITY_INFORMATION, GetSecurityDescriptorControl,
            PROTECTED_DACL_SECURITY_INFORMATION, SE_DACL_PROTECTED, SetFileSecurityW,
        };
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("正文.txt");
        fs::write(&target, b"old").unwrap();
        let mut stream = target.as_os_str().to_owned();
        stream.push(":说明");
        fs::write(&stream, b"attribute").unwrap();
        let mut security = platform::security_descriptor(&File::open(&target).unwrap()).unwrap();
        let wide = target
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>();
        // 给原件设置受保护的 DACL，以便检测保存时误用父目录继承权限的问题。
        assert_ne!(
            unsafe {
                SetFileSecurityW(
                    wide.as_ptr(),
                    DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                    security.as_mut_ptr().cast(),
                )
            },
            0
        );
        let source = Source::open(&target).unwrap();
        let saved = write_version(&source, |writer| writer.write_all(b"new")).unwrap();
        saved.sync_result.unwrap();
        saved.source.validate().unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new");
        assert_eq!(fs::read(&stream).unwrap(), b"attribute");
        let mut security = platform::security_descriptor(&File::open(&target).unwrap()).unwrap();
        let mut control = 0;
        let mut revision = 0;
        assert_ne!(
            unsafe {
                GetSecurityDescriptorControl(
                    security.as_mut_ptr().cast(),
                    &mut control,
                    &mut revision,
                )
            },
            0
        );
        assert_ne!(control & SE_DACL_PROTECTED, 0);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn replacement_preserves_linux_user_attributes_and_posix_acl() {
        use rustix::fs::{XattrFlags, fgetxattr, fsetxattr};
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("带标签的文档");
        fs::write(&target, "原文").unwrap();
        let file = File::open(&target).unwrap();
        // Linux POSIX ACL 扩展属性由版本号和一组短整型标记、权限、用户或组标识构成。
        let mut acl = 2u32.to_le_bytes().to_vec();
        for (tag, mode, id) in [
            (1u16, 6u16, u32::MAX),
            (2, 4, 301),
            (4, 0, u32::MAX),
            (16, 4, u32::MAX),
            (32, 0, u32::MAX),
        ] {
            acl.extend(tag.to_le_bytes());
            acl.extend(mode.to_le_bytes());
            acl.extend(id.to_le_bytes());
        }
        fsetxattr(&file, c"system.posix_acl_access", &acl, XattrFlags::empty()).unwrap();
        fsetxattr(&file, c"user.category", b"draft", XattrFlags::empty()).unwrap();
        let source = Source::open(&target).unwrap();
        let saved = write_version(&source, |writer| writer.write_all(b"edited")).unwrap();
        saved.sync_result.unwrap();
        let reopened = File::open(&target).unwrap();
        let mut value = [0; 128];
        let size = fgetxattr(&reopened, c"system.posix_acl_access", value.as_mut_slice()).unwrap();
        assert_eq!(&value[..size], acl.as_slice());
        let size = fgetxattr(&reopened, c"user.category", value.as_mut_slice()).unwrap();
        assert_eq!(&value[..size], b"draft");
    }

    #[cfg(unix)]
    #[test]
    fn retargeting_a_symlink_to_another_hard_link_stops_the_save() {
        use std::os::unix::fs::symlink;
        let directory = tempfile::tempdir().unwrap();
        let first = directory.path().join("文件一");
        let second = directory.path().join("文件二");
        let link = directory.path().join("当前");
        fs::write(&first, "原文").unwrap();
        fs::hard_link(&first, &second).unwrap();
        symlink(&first, &link).unwrap();
        let baseline = Source::open(&link).unwrap();
        let result = write_version(&baseline, |writer| {
            fs::remove_file(&link)?;
            symlink(&second, &link)?;
            writer.write_all("编辑".as_bytes())
        });
        assert!(matches!(result, Err(e) if e.kind() == io::ErrorKind::InvalidData));
        assert_eq!(fs::read_to_string(&first).unwrap(), "原文");
        assert_eq!(fs::read_link(&link).unwrap(), second);
    }

    #[cfg(unix)]
    #[test]
    fn replacing_a_symlink_target_keeps_permissions_and_the_link() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("原文.txt");
        let link = directory.path().join("链接.txt");
        fs::write(&target, "旧").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
        symlink(&target, &link).unwrap();
        let source = Source::open(&link).unwrap();
        let result =
            write_version(&source, |writer| writer.write_all("新文字".as_bytes())).unwrap();
        result.sync_result.unwrap();
        result.source.validate().unwrap();
        assert!(link.is_symlink());
        assert_eq!(fs::read_to_string(&link).unwrap(), "新文字");
        assert_eq!(
            target.metadata().unwrap().permissions().mode() & 0o777,
            0o640
        );
    }
}
