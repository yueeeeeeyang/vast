//! 文档保存。后台写出一个固定版本，只有成功替换目标后才推进保存基线。
mod platform;

use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufWriter, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
};

use crate::{
    Session, document::Document, highlight::SyntaxLanguage, storage::Source, task::WritePaths,
};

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

enum Destination {
    Existing(Arc<Source>),
    Unchanged(Arc<Source>),
    New(PathBuf),
}

/// 一次后台安全保存。窗口在收到唤醒后调用 poll，保存期间仍可继续编辑。
pub struct SaveTask {
    paths: WritePaths,
    permit: Arc<SavePermit>,
    revision: u64,
    target_language: Option<SyntaxLanguage>,
    completed: Receiver<io::Result<Replacement>>,
}

impl SaveTask {
    /// 固定当前修改版本并启动写入。无修改时返回 InvalidInput，已有保存时返回 WouldBlock。
    pub fn start(session: &Session, notify: impl FnOnce() + Send + 'static) -> io::Result<Self> {
        let snapshot = session.edit_snapshot()?;
        if session.path().is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Choose a filename for the untitled document",
            ));
        }
        if !session.is_dirty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "There are no changes to save",
            ));
        }
        Self::spawn(
            session,
            Arc::new(Document::Edited(snapshot)),
            Destination::Existing(session.save_source()?),
            None,
            notify,
        )
    }

    /// 将当前版本保存到对话框确认的路径。只读快照按原字节复制；失败时保留原来的文档绑定。
    pub fn start_as(
        session: &Session,
        path: PathBuf,
        notify: impl FnOnce() + Send + 'static,
    ) -> io::Result<Self> {
        let path = std::path::absolute(path)?;
        let document = session.selection_document()?;
        if matches!(document.as_ref(), Document::Source { source, .. } if source.is_preview() && !source.is_decompiled())
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "请从原文档保存，预览仅用于显示",
            ));
        }
        if session.is_decompiled() && crate::class_preview::is_class(&path) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "请选择源码文件名，反编译文本不能保存为 .class 文件。",
            ));
        }
        let language = SyntaxLanguage::detect(&path, &document, None)?;
        let target = if session.path() == Some(path.as_path()) {
            // 选择当前路径也必须对照打开时的身份，不能把磁盘上的新版本当作覆盖基线。
            let source = session.save_source()?;
            if session.is_dirty() {
                Destination::Existing(source)
            } else {
                Destination::Unchanged(source)
            }
        } else {
            match fs::symlink_metadata(&path) {
                Ok(_) => {
                    let target = Arc::new(Source::open(&path)?);
                    if session.is_decompiled()
                        && (session.save_source()?.is_original_class(&target)
                            || crate::class_preview::is_class(&fs::canonicalize(&path)?))
                    {
                        return Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "不能用反编译源码覆盖字节码文件。",
                        ));
                    }
                    if let Some(current) = session.path()
                        && same_file_if_present(current, &path)?
                    {
                        session.save_source()?.validate()?;
                    }
                    Destination::Existing(target)
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => Destination::New(path),
                Err(error) => return Err(error),
            }
        };
        Self::spawn(session, document, target, language, notify)
    }

    fn spawn(
        session: &Session,
        document: Arc<Document>,
        target: Destination,
        target_language: Option<SyntaxLanguage>,
        notify: impl FnOnce() + Send + 'static,
    ) -> io::Result<Self> {
        session
            .save_in_progress
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| {
                io::Error::new(io::ErrorKind::WouldBlock, "A save is already in progress")
            })?;
        let permit = Arc::new(SavePermit(session.save_in_progress.clone()));
        let worker_permit = permit.clone();
        let revision = session.revision();
        let destination = match &target {
            Destination::Existing(source) | Destination::Unchanged(source) => source.path(),
            Destination::New(path) => path,
        };
        let paths = WritePaths::new(session.path(), destination);
        let (sender, completed) = mpsc::channel();
        thread::Builder::new()
            .name("vast-save".into())
            .spawn(move || {
                // 即使调用者提前释放任务，也要等正在执行的替换结束才能开始下一次保存。
                let write = |writer: &mut BufWriter<&File>| match document.as_ref() {
                    Document::Edited(snapshot) => snapshot.write_to(writer),
                    Document::Source { source, .. } => source.copy_to(writer),
                };
                let result = match target {
                    Destination::Existing(source) => write_version(&source, write),
                    Destination::New(path) => create_version(&path, write),
                    Destination::Unchanged(source) => source.validate().map(|()| Replacement {
                        source,
                        sync_result: Ok(()),
                    }),
                };
                drop(worker_permit);
                if sender.send(result).is_ok() {
                    notify();
                }
            })?;
        Ok(Self {
            paths,
            permit,
            revision,
            target_language,
            completed,
        })
    }

    /// 启动时的源路径；首次从未命名草稿保存时为空。
    pub fn source_path(&self) -> Option<&Path> {
        self.paths.source.as_deref()
    }

    /// 回收该文件或目录时，是否需要先领取此保存任务的结果。
    pub fn uses_path(&self, path: &Path) -> bool {
        self.paths.uses(path)
    }

    /// 返回 None 表示仍在写入；返回 Some 后应释放任务。只有提交的版本被标记为已保存。
    pub fn poll(&self, session: &mut Session) -> Option<io::Result<()>> {
        if !Arc::ptr_eq(&self.permit.0, &session.save_in_progress) {
            return Some(Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "The save result belongs to another document",
            )));
        }
        let result = crate::task::poll_result(&self.completed, "The save ended without a result")?;
        Some(result.and_then(|replacement| {
            let Replacement {
                source,
                sync_result,
            } = replacement;
            let same_path = session.path() == Some(source.path());
            match sync_result {
                Ok(()) => session.mark_saved(Some(self.revision), source, self.target_language),
                Err(error) if same_path => {
                    session.mark_saved(None, source, self.target_language)?;
                    Err(error)
                }
                Err(error) => Err(io::Error::new(
                    error.kind(),
                    format!(
                        "目标文件 {} 已写入，目录同步失败，当前文档仍保留原保存位置：{error}",
                        source.path().display()
                    ),
                )),
            }
        }))
    }
}

/// 原路径消失时仍可将编辑快照保存到别处；权限等其他查询错误需要报告。
fn same_file_if_present(current: &Path, target: &Path) -> io::Result<bool> {
    match same_file::is_same_file(current, target) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        result => result,
    }
}

/// 新文件先在目标目录写完并同步，再以不覆盖方式发布。提交前准备好新基线，失败时草稿仍可重试。
fn create_version(
    path: &Path,
    write: impl FnOnce(&mut BufWriter<&File>) -> io::Result<()>,
) -> io::Result<Replacement> {
    let (source, sync_result) = crate::storage::create_new_file(
        path,
        |file| {
            let mut writer = BufWriter::new(file);
            write(&mut writer)?;
            writer.flush()
        },
        |temporary| Source::from_file(path, temporary.reopen()?).map(Arc::new),
    )?;
    Ok(Replacement {
        source,
        sync_result,
    })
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
    let (output, temp_path, identities) = platform::prepare_output(original, &path, parent)?;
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
    #[cfg(unix)]
    platform::replace(temp_path, &path)?;
    #[cfg(windows)]
    platform::replace(temp_path, &path, identities)?;
    #[cfg(unix)]
    let sync_result = crate::storage::sync_published_directory(directory);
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

    fn await_save(task: SaveTask, session: &mut Session) -> io::Result<()> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Some(result) = task.poll(session) {
                return result;
            }
            assert!(std::time::Instant::now() < deadline, "等待保存任务完成超时");
            thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    #[test]
    fn first_save_and_reopen_detect_a_thread_dump_without_overriding_the_switch() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("capture.txt");
        let mut draft = Session::untitled(|| {}).unwrap();
        draft
            .replace(
                0..0,
                "Full thread dump OpenJDK 64-Bit Server VM (mixed mode):\n",
            )
            .unwrap();
        let save = SaveTask::start_as(&draft, path.clone(), || {}).unwrap();
        await_save(save, &mut draft).unwrap();
        assert!(draft.supports_highlighting() && draft.is_highlight_enabled());

        let mut reopened = Session::open(path, || {}).unwrap();
        reopened.set_highlight_enabled(false);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while reopened.is_loading() {
            reopened.poll();
            assert!(std::time::Instant::now() < deadline, "等待正文识别超时");
            thread::yield_now();
        }
        assert!(reopened.error().is_none());
        assert!(reopened.supports_highlighting() && !reopened.is_highlight_enabled());
        reopened.set_highlight_enabled(true);
        assert!(reopened.is_highlight_enabled());
    }

    #[test]
    fn first_save_binds_the_snapshot_without_losing_later_edits_or_undo_history() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("草稿.sql");
        let mut session = Session::untitled(|| {}).unwrap();
        assert!(session.path().is_none() && session.is_editable() && !session.is_dirty());
        assert_eq!(session.length(), Some(0));
        assert_eq!(session.line_count(), Some(1));
        assert_eq!(session.line_number_digits(), Some(1));
        let format = session.file_format().unwrap();
        assert!(format.encoding == crate::TextEncoding::Utf8 && !format.has_bom);
        assert!(!session.supports_highlighting());
        session.replace(0..0, "SELECT").unwrap();
        let task = SaveTask::start_as(&session, path.clone(), || {}).unwrap();
        assert!(
            matches!(SaveTask::start_as(&session, path.clone(), || {}), Err(e) if e.kind() == io::ErrorKind::WouldBlock)
        );
        session.replace(6..6, " 文字").unwrap();
        assert!(session.path().is_none());
        await_save(task, &mut session).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "SELECT");
        assert_eq!(session.path(), Some(path.as_path()));
        assert!(session.is_dirty() && session.is_highlight_enabled());
        session.undo().unwrap();
        assert!(!session.is_dirty());
        session.redo().unwrap();
        assert!(session.is_dirty());
        let save = SaveTask::start(&session, || {}).unwrap();
        await_save(save, &mut session).unwrap();
        assert_eq!(fs::read_to_string(path).unwrap(), "SELECT 文字");
        assert!(!session.is_dirty());
    }

    #[test]
    fn named_save_as_keeps_original_edits_and_undo_history_on_the_new_path() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("原件.sql");
        let target = dir.path().join("副本.md");
        fs::write(&original, "old").unwrap();
        fs::write(&target, "destination").unwrap();
        let mut session = open_editable(&original);
        session.replace(0..3, "# one").unwrap();
        let saving = SaveTask::start_as(&session, target.clone(), || {}).unwrap();
        session.replace(5..5, "!").unwrap();
        await_save(saving, &mut session).unwrap();
        assert_eq!(session.path(), Some(target.as_path()));
        assert!(session.is_markdown() && session.is_dirty());
        assert_eq!(fs::read_to_string(&target).unwrap(), "# one");
        assert_eq!(session.undo().unwrap(), Some(5));
        assert!(!session.is_dirty());
        session.redo().unwrap();
        let saving = SaveTask::start(&session, || {}).unwrap();
        await_save(saving, &mut session).unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "# one!");
        assert_eq!(fs::read_to_string(&original).unwrap(), "old");
    }

    #[test]
    fn clean_save_as_detaches_the_original_and_clears_its_language() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("原件.md");
        let target = dir.path().join("副本.txt");
        fs::write(&original, "原文").unwrap();
        let mut session = open_editable(&original);
        let saving = SaveTask::start_as(&session, target.clone(), || {}).unwrap();
        await_save(saving, &mut session).unwrap();
        fs::remove_file(original).unwrap();
        session.navigate(crate::Navigation::Refresh, 3, 20);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while session.is_loading() {
            session.poll();
            assert!(std::time::Instant::now() < deadline);
            thread::yield_now();
        }
        assert_eq!(session.view().unwrap().rows[0].text, "原文");
        assert!(!session.is_markdown() && !session.is_highlight_enabled());
        session.replace(0..0, "新").unwrap();
        let save = SaveTask::start(&session, || {}).unwrap();
        await_save(save, &mut session).unwrap();
        assert_eq!(fs::read_to_string(target).unwrap(), "新原文");
    }

    #[test]
    fn same_path_save_as_detects_conflict_and_allows_saving_edits_elsewhere() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("原件");
        fs::write(&original, "old").unwrap();
        let mut session = open_editable(&original);
        session.replace(0..3, "new").unwrap();
        fs::write(&original, "external").unwrap();
        let saving = SaveTask::start_as(&session, original.clone(), || {}).unwrap();
        assert!(await_save(saving, &mut session).is_err());
        assert_eq!(session.path(), Some(original.as_path()));
        assert!(session.is_dirty());
        #[cfg(unix)]
        {
            let alias = dir.path().join("链接");
            std::os::unix::fs::symlink(&original, &alias).unwrap();
            assert!(SaveTask::start_as(&session, alias, || {}).is_err());
        }
        let target = dir.path().join("副本");
        let saving = SaveTask::start_as(&session, target.clone(), || {}).unwrap();
        await_save(saving, &mut session).unwrap();
        assert_eq!(fs::read_to_string(target).unwrap(), "new");
        assert_eq!(fs::read_to_string(original).unwrap(), "external");
    }

    #[test]
    fn readonly_save_as_preserves_invalid_bytes_explicit_encoding_and_view_preferences() {
        use crate::TextEncoding;
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("原件.sql");
        let target = dir.path().join("副本.sql");
        let mut bytes = vec![0xff, 0xfe];
        bytes.extend((0..150_000).flat_map(|_| [0x41, 0]));
        bytes.push(0x81);
        fs::write(&original, &bytes).unwrap();
        let mut session =
            Session::open_with_encoding(original.clone(), Some(TextEncoding::Utf16Le), || {})
                .unwrap();
        let wait = |session: &mut Session| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while session.is_loading() {
                session.poll();
                assert!(std::time::Instant::now() < deadline);
                thread::yield_now();
            }
            assert!(session.error().is_none());
        };
        wait(&mut session);
        assert!(!session.is_editable());
        session.set_word_wrap(true);
        session.set_highlight_enabled(false);
        let saving = SaveTask::start_as(&session, target.clone(), || {}).unwrap();
        await_save(saving, &mut session).unwrap();
        fs::remove_file(original).unwrap();
        wait(&mut session);
        assert_eq!(fs::read(&target).unwrap(), bytes);
        assert_eq!(session.path(), Some(target.as_path()));
        assert_eq!(
            session.file_format().unwrap().encoding,
            TextEncoding::Utf16Le
        );
        assert!(session.word_wrap() && !session.is_highlight_enabled() && !session.is_editable());
        assert_eq!(session.read_bytes(0..2).unwrap(), [0x41, 0]);
    }

    #[test]
    fn save_as_copies_past_the_edit_limit_and_reads_the_new_tail_after_original_removal() {
        use crate::{EDIT_LIMIT_BYTES, TextEncoding};
        use std::io::{Seek, SeekFrom};
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("原件");
        let target = dir.path().join("副本");
        let mut file = File::create(&original).unwrap();
        crate::test_support::mark_sparse(&file);
        file.write_all(b"head\n").unwrap();
        file.seek(SeekFrom::Start(EDIT_LIMIT_BYTES)).unwrap();
        file.write_all(b"\ntail").unwrap();
        drop(file);
        let mut session =
            Session::open_with_encoding(original.clone(), Some(TextEncoding::Utf8), || {}).unwrap();
        let wait = |session: &mut Session| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while session.length().is_none() {
                session.poll();
                assert!(session.error().is_none() && std::time::Instant::now() < deadline);
                thread::yield_now();
            }
        };
        wait(&mut session);
        assert!(!session.is_editable());
        let started = std::time::Instant::now();
        let (notify, notified) = mpsc::channel();
        let saving = SaveTask::start_as(&session, target.clone(), move || {
            notify.send(()).expect("保存验收仍在等候完成通知");
        })
        .unwrap();
        notified
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("等待大文件写完、同步、发布并通知超时");
        eprintln!("大文件另存至完成通知耗时 {:?}", started.elapsed());
        saving
            .poll(&mut session)
            .expect("通知到达时结果应已可领取")
            .unwrap();
        drop(saving);
        fs::remove_file(&original).unwrap();
        wait(&mut session);
        assert_eq!(session.path(), Some(target.as_path()));
        assert_eq!(session.length(), Some(EDIT_LIMIT_BYTES + 5));
        assert!(!session.is_editable());
        assert_eq!(session.read_bytes(0..5).unwrap(), b"head\n");
        assert_eq!(
            session
                .read_bytes(EDIT_LIMIT_BYTES..EDIT_LIMIT_BYTES + 5)
                .unwrap(),
            b"\ntail"
        );
        assert_eq!(fs::metadata(&target).unwrap().len(), EDIT_LIMIT_BYTES + 5);
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            use windows_sys::Win32::Storage::FileSystem::GetCompressedFileSizeW;

            let path: Vec<u16> = target.as_os_str().encode_wide().chain([0]).collect();
            let mut high = 0;
            // 路径以空字符结尾，high 在调用期间可写，核验空洞没有被写成实占的零字节。
            let low = unsafe { GetCompressedFileSizeW(path.as_ptr(), &mut high) };
            assert_ne!(
                low,
                u32::MAX,
                "读取目标实际占用失败：{}",
                io::Error::last_os_error()
            );
            assert!((u64::from(high) << 32 | u64::from(low)) < EDIT_LIMIT_BYTES / 4);
        }
    }

    #[test]
    fn first_save_can_retry_an_empty_draft_and_replace_a_chosen_file() {
        let directory = tempfile::tempdir().unwrap();
        let mut session = Session::untitled(|| {}).unwrap();
        let missing_parent = directory.path().join("不存在").join("草稿");
        let failed = SaveTask::start_as(&session, missing_parent, || {}).unwrap();
        assert_eq!(
            await_save(failed, &mut session).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert!(session.path().is_none() && session.is_editable());
        let existing = directory.path().join("选中的文件.txt");
        fs::write(&existing, "已有内容").unwrap();
        let save = SaveTask::start_as(&session, existing.clone(), || {}).unwrap();
        await_save(save, &mut session).unwrap();
        assert_eq!(session.path(), Some(existing.as_path()));
        assert!(fs::read(existing).unwrap().is_empty());
        assert!(!session.is_dirty());
    }

    #[test]
    fn a_file_created_while_the_first_save_is_writing_wins_the_name() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("并发创建.txt");
        let result = create_version(&path, |writer| {
            writer.write_all(b"draft")?;
            fs::write(&path, b"other")
        });
        assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::AlreadyExists));
        assert_eq!(fs::read(&path).unwrap(), b"other");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    }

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
            paths: WritePaths::new(session.path(), &target),
            permit: Arc::new(SavePermit(session.save_in_progress.clone())),
            revision: snapshot.revision(),
            target_language: None,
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
    fn uncertain_sync_for_a_new_target_reports_the_written_copy_and_keeps_the_original_binding() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("原件");
        let target = dir.path().join("副本");
        fs::write(&original, b"old").unwrap();
        let mut session = open_editable(&original);
        session.replace(0..3, "new").unwrap();
        let mut copy = create_version(&target, |writer| writer.write_all(b"new")).unwrap();
        copy.sync_result = Err(io::Error::other("目录同步失败"));
        let (sender, completed) = mpsc::channel();
        assert!(sender.send(Ok(copy)).is_ok());
        let task = SaveTask {
            paths: WritePaths::new(session.path(), &target),
            permit: Arc::new(SavePermit(session.save_in_progress.clone())),
            revision: session.revision(),
            target_language: None,
            completed,
        };
        let error = task.poll(&mut session).unwrap().unwrap_err();
        assert!(error.to_string().contains("已写入"));
        assert_eq!(session.path(), Some(original.as_path()));
        assert!(session.is_dirty());
        assert_eq!(fs::read(&target).unwrap(), b"new");
        assert_eq!(fs::read(&original).unwrap(), b"old");
    }

    /// 给测试文件设置指定的受保护 DACL，并检查实际调用设置成功。
    #[cfg(windows)]
    fn set_protected_test_dacl(target: &Path, sddl: &str) {
        use std::{
            os::windows::ffi::OsStrExt,
            ptr::{null, null_mut},
        };
        use windows_sys::Win32::{
            Foundation::LocalFree,
            Security::{
                Authorization::{
                    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
                    SE_FILE_OBJECT, SetNamedSecurityInfoW,
                },
                DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl,
                PROTECTED_DACL_SECURITY_INFORMATION,
            },
        };
        let sddl: Vec<_> = sddl.encode_utf16().chain([0]).collect();
        let mut descriptor = null_mut();
        assert_ne!(
            unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    sddl.as_ptr(),
                    SDDL_REVISION_1,
                    &mut descriptor,
                    null_mut(),
                )
            },
            0
        );
        let mut present = 0;
        let mut acl = null_mut();
        let mut defaulted = 0;
        assert_ne!(
            unsafe {
                GetSecurityDescriptorDacl(descriptor, &mut present, &mut acl, &mut defaulted)
            },
            0
        );
        assert!(present != 0 && !acl.is_null());
        let wide: Vec<_> = target.as_os_str().encode_wide().chain([0]).collect();
        let error = unsafe {
            SetNamedSecurityInfoW(
                wide.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                acl,
                null(),
            )
        };
        unsafe {
            LocalFree(descriptor);
        }
        assert_eq!(error, 0, "设置测试文件 DACL 失败");
    }

    #[test]
    #[cfg(windows)]
    fn replacing_the_default_stream_preserves_named_ntfs_streams() {
        let directory = tempfile::tempdir().unwrap();
        for protected in [false, true] {
            let target = directory.path().join(format!("正文-{protected}.txt"));
            fs::write(&target, b"old").unwrap();
            let mut stream = target.as_os_str().to_owned();
            stream.push(":说明");
            fs::write(&stream, b"attribute").unwrap();
            if protected {
                // 仅保留所有者和系统的显式 ACE，误继承父目录授权时即使保护位相同也会被检测出来。
                set_protected_test_dacl(&target, "D:P(A;;FA;;;OW)(A;;FA;;;SY)");
            }
            let before = platform::security_descriptor(&File::open(&target).unwrap()).unwrap();
            let expected = platform::FileAccess::from_descriptor(&before).unwrap();
            assert_eq!(expected.protected, protected, "保存前的继承状态与夹具不符");
            let source = Source::open(&target).unwrap();
            let saved = write_version(&source, |writer| writer.write_all(b"new")).unwrap();
            saved.sync_result.unwrap();
            saved.source.validate().unwrap();
            assert_eq!(fs::read(&target).unwrap(), b"new");
            assert_eq!(fs::read(&stream).unwrap(), b"attribute");
            let after = platform::security_descriptor(&File::open(&target).unwrap()).unwrap();
            assert_eq!(
                platform::FileAccess::from_descriptor(&after).unwrap(),
                expected
            );
        }
    }

    #[test]
    #[cfg(windows)]
    fn tighter_permissions_during_save_keep_the_original_contents_and_dacl() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("正文");
        fs::write(&target, b"original").unwrap();
        let source = Source::open(&target).unwrap();
        let result = write_version(&source, |writer| {
            writer.write_all(b"edited")?;
            set_protected_test_dacl(&target, "D:P(A;;FA;;;OW)(A;;FA;;;SY)");
            Ok(())
        });
        assert_eq!(
            result.err().unwrap().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(fs::read(&target).unwrap(), b"original");
        let after = platform::security_descriptor(&File::open(&target).unwrap()).unwrap();
        assert!(
            platform::FileAccess::from_descriptor(&after)
                .unwrap()
                .protected
        );
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[test]
    #[cfg(windows)]
    fn a_denied_dacl_update_aborts_preparation_without_replacing_the_original() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("原件");
        let pending = directory.path().join("临时文件");
        fs::write(&target, b"original").unwrap();
        fs::write(&pending, b"").unwrap();
        // 拒绝所有主体变更 DACL。所有者权利 ACE 也取消所有者隐式获得 WRITE_DAC 的特例。
        set_protected_test_dacl(&pending, "D:P(D;;WD;;;WD)(A;;FA;;;OW)(A;;FA;;;SY)");
        let template = platform::security_descriptor(&File::open(&target).unwrap()).unwrap();
        let temporary = File::open(&pending).unwrap();
        let before = platform::security_descriptor(&temporary).unwrap();
        let error = platform::preserve_access(&template, &temporary).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        let after = platform::security_descriptor(&temporary).unwrap();
        assert_eq!(
            platform::FileAccess::from_descriptor(&before).unwrap(),
            platform::FileAccess::from_descriptor(&after).unwrap()
        );
        assert_eq!(fs::read(target).unwrap(), b"original");
        assert_eq!(temporary.metadata().unwrap().len(), 0);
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
