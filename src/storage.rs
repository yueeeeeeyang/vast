use std::fs::{File, Metadata};
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::position::SourceOffset;

/// 以打开时的长度和文件标识校验后续区间读取。
pub(crate) struct Source {
    file: File,
    path: PathBuf,
    identity: same_file::Handle,
    modified: SystemTime,
    length: u64,
}

impl Source {
    /// 打开本地普通文件。目录、特殊文件和无法读取的路径返回错误。
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        if !path.metadata()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "请选择普通文件",
            ));
        }
        let file = File::open(path)?;
        let metadata = file.metadata()?;
        let source = Self {
            identity: same_file::Handle::from_file(file.try_clone()?)?,
            path: path.to_owned(),
            modified: metadata.modified()?,
            length: metadata.len(),
            file,
        };
        source.validate()?;
        Ok(source)
    }

    pub(crate) fn len(&self) -> u64 {
        self.length
    }

    /// 校验已打开的文件及路径现在指向的文件，以便缓存命中时也能发现外部改写。
    pub(crate) fn validate(&self) -> io::Result<()> {
        let metadata: Metadata = self.file.metadata()?;
        if metadata.len() != self.length
            || metadata.modified()? != self.modified
            || self.identity != same_file::Handle::from_path(&self.path)?
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "文件已在外部更改，请重新打开",
            ));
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
                    "读取提前结束，文件可能已截断",
                ));
            }
            offset.0 += count as u64;
            bytes = &mut bytes[count..];
        }
        Ok(())
    }
}
