use std::{collections::VecDeque, io, path::Path, sync::Arc};

use crate::{
    edit::EditSnapshot,
    encoding::utf8_header_len,
    position::{DocumentOffset, SourceOffset},
    storage::Source,
};

const PAGE_BYTES: usize = 64 * 1024;
const CACHE_PAGES: usize = 32;

/// 磁盘视口与编辑快照共享同一逻辑字节读取接口；两种快照的正文都不含文件头。
pub(crate) enum Document {
    Source {
        source: Arc<Source>,
        body_start: SourceOffset,
    },
    Edited(EditSnapshot),
}

impl Document {
    /// 只检查文件元数据与最多四字节的文件头，返回正文快照或编码错误。
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        let source = Source::open(path)?;
        let mut prefix = [0; 4];
        let length = source.len().min(prefix.len() as u64) as usize;
        source.read_exact(SourceOffset(0), &mut prefix[..length])?;
        let body_start = SourceOffset(utf8_header_len(&prefix[..length])? as u64);
        Ok(Self::Source {
            source: Arc::new(source),
            body_start,
        })
    }

    pub(crate) fn len(&self) -> u64 {
        match self {
            Self::Source { source, body_start } => source.len() - body_start.0,
            Self::Edited(snapshot) => snapshot.len(),
        }
    }

    pub(crate) fn validate(&self) -> io::Result<()> {
        match self {
            Self::Source { source, .. } => source.validate(),
            Self::Edited(_) => Ok(()),
        }
    }

    /// 按逻辑位置读取，尾部截短到正文边界。底层提前 EOF 会作为错误上报。
    pub(crate) fn read(&self, start: DocumentOffset, length: usize) -> io::Result<Vec<u8>> {
        let start = start.0.min(self.len());
        let count = (self.len() - start).min(length as u64) as usize;
        let mut bytes = vec![0; count];
        self.read_exact(DocumentOffset(start), &mut bytes)?;
        Ok(bytes)
    }

    /// 从正文偏移填满调用方的缓冲，使后台扫描可复用内存。越界和短读均返回错误。
    pub(crate) fn read_exact(&self, start: DocumentOffset, bytes: &mut [u8]) -> io::Result<()> {
        if start.0 > self.len() || bytes.len() as u64 > self.len() - start.0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Read range is outside the document",
            ));
        }
        match self {
            Self::Source { source, body_start } => {
                source.read_exact(SourceOffset(body_start.0 + start.0), bytes)
            }
            Self::Edited(snapshot) => snapshot.read_exact(start.0, bytes),
        }
    }
}

/// 视口独占的有限页缓存，顺序索引直接从快照读，以免逐出视口热页。
pub(crate) struct PageCache {
    document: Arc<Document>,
    pages: VecDeque<(u64, Vec<u8>)>,
    bytes_read: u64,
}

impl PageCache {
    pub(crate) fn new(document: Arc<Document>) -> Self {
        Self {
            document,
            pages: VecDeque::new(),
            bytes_read: 0,
        }
    }

    pub(crate) fn len(&self) -> u64 {
        self.document.len()
    }

    pub(crate) fn bytes_read(&self) -> u64 {
        self.bytes_read
    }

    /// 从缓存拼出一个局部窗口，在缺页时按页读取并淘汰最久未使用的页。
    pub(crate) fn read(&mut self, start: u64, length: usize) -> io::Result<Vec<u8>> {
        let count = self.len().saturating_sub(start).min(length as u64) as usize;
        let mut bytes = Vec::with_capacity(count);
        while bytes.len() < count {
            let offset = start + bytes.len() as u64;
            let base = offset / PAGE_BYTES as u64 * PAGE_BYTES as u64;
            let within = (offset - base) as usize;
            let entry = match self.pages.iter().position(|(key, _)| *key == base) {
                Some(index) => self.pages.remove(index).expect("页索引来自当前队列"),
                None => {
                    let page = self.document.read(DocumentOffset(base), PAGE_BYTES)?;
                    self.bytes_read += page.len() as u64;
                    if self.pages.len() == CACHE_PAGES {
                        self.pages.pop_back();
                    }
                    (base, page)
                }
            };
            let take = (count - bytes.len()).min(entry.1.len() - within);
            bytes.extend_from_slice(&entry.1[within..within + take]);
            self.pages.push_front(entry);
        }
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    #[test]
    fn reading_into_a_buffer_respects_body_and_eof_boundaries() {
        let mut file = NamedTempFile::new().unwrap();
        file.write_all(b"\xef\xbb\xbfx").unwrap();
        let document = Document::open(file.path()).unwrap();
        let mut byte = [0];
        document.read_exact(DocumentOffset(0), &mut byte).unwrap();
        assert_eq!(byte, [b'x']);
        document.read_exact(DocumentOffset(1), &mut []).unwrap();
        assert_eq!(
            document
                .read_exact(DocumentOffset(1), &mut byte)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            document
                .read_exact(DocumentOffset(u64::MAX), &mut [])
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
    }
}
