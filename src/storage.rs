use std::fs::{File, Metadata, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::position::SourceOffset;

/// 以打开时的长度和文件标识校验后续区间读取。
pub(crate) struct Source {
    file: File,
    path: PathBuf,
    // 匿名预览只依赖文件句柄，显示的原文路径不会参与快照校验。
    identity: Option<same_file::Handle>,
    modified: SystemTime,
    length: u64,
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
        Self::from_handle(path, file, Some(identity))
    }

    /// 匿名临时文件随最后一个句柄关闭自动删除，path 仅用于显示文件名和选择语法。
    pub(crate) fn preview(path: &Path, file: File) -> io::Result<Self> {
        Self::from_handle(path, file, None)
    }

    fn from_handle(
        path: &Path,
        file: File,
        identity: Option<same_file::Handle>,
    ) -> io::Result<Self> {
        let metadata = file.metadata()?;
        Ok(Self {
            identity,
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
        self.identity.is_none()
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
            || matches!(&self.identity, Some(identity) if *identity != same_file::Handle::from_path(&self.path)?)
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
