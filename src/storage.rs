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

    /// 固定块复制原始快照，保留 BOM 和不可解码字节。源文件变化时终止临时文件的发布。
    pub(crate) fn copy_to(&self, writer: &mut impl io::Write) -> io::Result<()> {
        const BLOCK_BYTES: usize = 256 * 1024;
        self.validate()?;
        let mut offset = 0;
        let mut block = vec![0; self.length.min(BLOCK_BYTES as u64) as usize];
        while offset < self.length {
            let count = (self.length - offset).min(block.len() as u64) as usize;
            self.read_exact(SourceOffset(offset), &mut block[..count])?;
            writer.write_all(&block[..count])?;
            offset += count as u64;
        }
        self.validate()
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
