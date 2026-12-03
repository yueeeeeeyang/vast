#[cfg(windows)]
mod sparse;

use std::fs::{File, Metadata, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::position::SourceOffset;

/// 写入目标目录中的临时文件，同步后复核源快照或准备保存基线，再以不覆盖方式发布。
/// 外层错误表示尚未发布；成功后连同准备结果返回目录同步结果，供调用方决定如何更新会话。
pub(crate) fn create_new_file<T>(
    path: &Path,
    write: impl FnOnce(&File) -> io::Result<()>,
    before_publish: impl FnOnce(&tempfile::NamedTempFile) -> io::Result<T>,
) -> io::Result<(T, io::Result<()>)> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("目标文件没有父目录"))?;
    // 单个相对文件名的父路径为空，临时文件和目录句柄仍须指向当前目录。
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    #[cfg(unix)]
    let directory = File::open(parent)?;
    let temporary = tempfile::Builder::new()
        .prefix(".vast-")
        .tempfile_in(parent)?;
    write(temporary.as_file())?;
    temporary.as_file().sync_all()?;
    let prepared = before_publish(&temporary)?;
    temporary.persist_noclobber(path)?;
    #[cfg(unix)]
    let sync_result = sync_published_directory(directory);
    #[cfg(windows)]
    let sync_result = Ok(());
    Ok((prepared, sync_result))
}

/// 目录刷盘失败时目标已存在，保留这一事实及底层错误类型供保存与转码分别处理。
#[cfg(unix)]
pub(crate) fn sync_published_directory(directory: File) -> io::Result<()> {
    directory.sync_all().map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("目标文件已写入，但目录同步失败：{error}"),
        )
    })
}

/// 以打开时的长度和文件标识校验后续区间读取。
pub(crate) struct Source {
    file: File,
    path: PathBuf,
    origin: SourceOrigin,
    modified: SystemTime,
    length: u64,
}

enum SourceOrigin {
    Disk(same_file::Handle),
    Preview,
    // 保留原始字节码的身份，即使文件后来改名也能识别指向它的另存目标。
    Decompiled(same_file::Handle),
}

impl Source {
    /// 打开本地普通文件。目录、特殊文件和无法读取的路径返回错误。
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        if !path.metadata()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Choose a regular file",
            ));
        }
        let source = Self::from_file(path, File::open(path)?)?;
        source.validate()?;
        Ok(source)
    }

    /// 从已打开的文件记录其身份，允许临时文件在原子替换前建立新的保存基线。
    pub(crate) fn from_file(path: &Path, file: File) -> io::Result<Self> {
        let identity = same_file::Handle::from_file(file.try_clone()?)?;
        Self::from_handle(path, file, SourceOrigin::Disk(identity))
    }

    /// 匿名临时文件随最后一个句柄关闭自动删除，path 仅用于显示文件名和选择语法。
    pub(crate) fn preview(path: &Path, file: File) -> io::Result<Self> {
        Self::from_handle(path, file, SourceOrigin::Preview)
    }

    /// 反编译期间原件必须保持不变；之后仅从匿名源码快照读取。
    pub(crate) fn with_decompiled_text(self, text: File) -> io::Result<Self> {
        self.validate()?;
        let SourceOrigin::Disk(original) = self.origin else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "反编译需要磁盘原件",
            ));
        };
        Self::from_handle(&self.path, text, SourceOrigin::Decompiled(original))
    }

    fn from_handle(path: &Path, file: File, origin: SourceOrigin) -> io::Result<Self> {
        let metadata = file.metadata()?;
        Ok(Self {
            origin,
            path: path.to_owned(),
            modified: metadata.modified()?,
            length: metadata.len(),
            file,
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn is_preview(&self) -> bool {
        !matches!(self.origin, SourceOrigin::Disk(_))
    }

    pub(crate) fn is_decompiled(&self) -> bool {
        matches!(self.origin, SourceOrigin::Decompiled(_))
    }

    /// 检查另存目标的打开句柄，覆盖同名路径、符号链接和硬链接。
    pub(crate) fn is_original_class(&self, target: &Self) -> bool {
        matches!((&self.origin, &target.origin),
            (SourceOrigin::Decompiled(original), SourceOrigin::Disk(target)) if original == target)
    }

    pub(crate) fn is_read_only(&self) -> io::Result<bool> {
        if self.is_preview() || self.file.metadata()?.permissions().readonly() {
            return Ok(true);
        }
        // 权限位不足以判断当前用户的 ACL、挂载卷或 Windows 共享模式。只申请句柄，保留内容。
        match OpenOptions::new().write(true).open(&self.path) {
            Ok(_) => Ok(false),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem
                ) =>
            {
                Ok(true)
            }
            #[cfg(windows)]
            Err(error)
                if error.raw_os_error()
                    == Some(windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION as i32) =>
            {
                Ok(true)
            }
            Err(error) => Err(error),
        }
    }

    pub(crate) fn len(&self) -> u64 {
        self.length
    }

    /// 校验已打开的文件及路径现在指向的文件，以便缓存命中时也能发现外部改写。
    pub(crate) fn validate(&self) -> io::Result<()> {
        let metadata: Metadata = self.file.metadata()?;
        if metadata.len() != self.length
            || metadata.modified()? != self.modified
            || matches!(&self.origin, SourceOrigin::Disk(identity) if *identity != same_file::Handle::from_path(&self.path)?)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "The file changed on disk. Reopen it to continue.",
            ));
        }
        Ok(())
    }

    /// 从固定快照复制到空临时文件，保留 BOM、非法字节与逻辑长度。源文件变化时终止发布。
    pub(crate) fn copy_to(&self, writer: &mut io::BufWriter<&File>) -> io::Result<()> {
        const BLOCK_BYTES: usize = 1024 * 1024;
        self.validate()?;
        let mut block = vec![0; self.length.min(BLOCK_BYTES as u64) as usize];
        #[cfg(windows)]
        if sparse::copy_if_sparse(self, writer, &mut block)? {
            return self.validate();
        }
        self.copy_range(0..self.length, writer, &mut block)?;
        self.validate()
    }

    /// 源句柄同时被索引和视口使用，按显式位置读取，目标连续写入。
    fn copy_range(
        &self,
        range: std::ops::Range<u64>,
        writer: &mut impl io::Write,
        block: &mut [u8],
    ) -> io::Result<()> {
        let mut offset = range.start;
        while offset < range.end {
            let count = (range.end - offset).min(block.len() as u64) as usize;
            self.read_exact(SourceOffset(offset), &mut block[..count])?;
            writer.write_all(&block[..count])?;
            offset += count as u64;
        }
        Ok(())
    }

    /// 从物理位置填满指定缓冲。系统短读会继续，提前结束表示快照已失效。
    pub(crate) fn read_exact(
        &self,
        mut offset: SourceOffset,
        mut bytes: &mut [u8],
    ) -> io::Result<()> {
        while !bytes.is_empty() {
            #[cfg(unix)]
            let count = std::os::unix::fs::FileExt::read_at(&self.file, bytes, offset.0);
            #[cfg(windows)]
            let count = std::os::windows::fs::FileExt::seek_read(&self.file, bytes, offset.0);
            let count = count?;
            if count == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "Unexpected end of file. The file may have been truncated.",
                ));
            }
            offset.0 += count as u64;
            bytes = &mut bytes[count..];
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn dense_copy_publishes_every_block_after_file_sync() {
        use std::{cell::Cell, io::Read, time::Instant};
        const BLOCK: usize = 1024 * 1024;
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("连续原件");
        let target = dir.path().join("连续副本");
        let mut file = File::create(&original).unwrap();
        let mut block = vec![0; BLOCK];
        for number in 1..=64 {
            block.fill(number);
            file.write_all(&block).unwrap();
        }
        file.write_all(b"\ntail").unwrap();
        drop(file);
        let source = Source::open(&original).unwrap();
        let start = Instant::now();
        let written = Cell::new(start);
        let (synced, directory_sync) = create_new_file(
            &target,
            |file| {
                let mut output = io::BufWriter::new(file);
                source.copy_to(&mut output)?;
                output.flush()?;
                written.set(Instant::now());
                Ok(())
            },
            |_| Ok(Instant::now()),
        )
        .unwrap();
        directory_sync.unwrap();
        eprintln!(
            "连续 64 MiB 副本：复制并刷新缓冲 {:?}，同步文件 {:?}，发布及目录同步 {:?}",
            written.get() - start,
            synced - written.get(),
            synced.elapsed()
        );
        let mut copy = File::open(target).unwrap();
        for number in 1..=64 {
            copy.read_exact(&mut block).unwrap();
            assert!(block.iter().all(|&b| b == number), "第 {number} 块内容不符");
        }
        let mut tail = Vec::new();
        copy.read_to_end(&mut tail).unwrap();
        assert_eq!(tail, b"\ntail");
    }

    #[test]
    fn raw_copy_keeps_disjoint_data_ranges_and_an_unallocated_tail() {
        use std::io::{Read, Seek, SeekFrom};
        const STRIDE: u64 = 256 * 1024;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("源");
        let mut input = File::create(&path).unwrap();
        crate::test_support::mark_sparse(&input);
        for i in 1..=40 {
            input.seek(SeekFrom::Start(i * STRIDE)).unwrap();
            input.write_all(&[i as u8]).unwrap();
        }
        let length = 42 * STRIDE;
        input.set_len(length).unwrap();
        drop(input);
        let source = Source::open(&path).unwrap();
        let mut output = tempfile::tempfile().unwrap();
        let mut writer = io::BufWriter::new(&output);
        source.copy_to(&mut writer).unwrap();
        writer.flush().unwrap();
        drop(writer);
        assert_eq!(output.metadata().unwrap().len(), length);
        for i in 1..=41 {
            let mut bytes = [0; 3];
            output.seek(SeekFrom::Start(i * STRIDE - 1)).unwrap();
            output.read_exact(&mut bytes).unwrap();
            assert_eq!(bytes, [0, if i == 41 { 0 } else { i as u8 }, 0]);
        }
    }

    #[test]
    fn new_file_is_published_only_after_the_last_validation_succeeds() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("新文件");
        let result = create_new_file(
            &path,
            |mut file| file.write_all(b"complete"),
            |temporary| {
                assert_eq!(std::fs::read(temporary.path())?, b"complete");
                assert!(!path.exists());
                Err::<(), _>(io::Error::from(io::ErrorKind::InvalidData))
            },
        );
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    }

    #[test]
    fn detecting_read_only_files_preserves_their_contents() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("只读.txt");
        std::fs::write(&path, b"view only").unwrap();
        let source = Source::open(&path).unwrap();
        assert!(!source.is_read_only().unwrap());
        let original = path.metadata().unwrap().permissions();
        let mut readonly = original.clone();
        readonly.set_readonly(true);
        std::fs::set_permissions(&path, readonly).unwrap();
        assert!(source.is_read_only().unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), b"view only");
        std::fs::set_permissions(&path, original).unwrap();
    }
}
