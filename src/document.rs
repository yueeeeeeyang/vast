mod gb_boundaries;
pub(crate) use gb_boundaries::{GbBoundaries, STRIDE as GB_STRIDE};
use std::{collections::VecDeque, io, ops::Range, sync::Arc};

use crate::{
    edit::EditSnapshot,
    encoding::{TextEncoding, detect, detect_bom},
    position::{DocumentOffset, SourceOffset},
    storage::Source,
};

#[cfg(test)]
use std::path::Path;

const PAGE_BYTES: usize = 64 * 1024;
const CACHE_PAGES: usize = 32;
// 所有支持的编码每个标量最多四字节，三个后继字节足以确定切点。
pub(crate) const SCALAR_LOOKAHEAD: usize = 3;

/// 磁盘视口与编辑快照共享同一逻辑字节读取接口；两种快照的正文都不含文件头。
pub(crate) enum Document {
    Source {
        source: Arc<Source>,
        body_start: SourceOffset,
        encoding: TextEncoding,
        boundaries: GbBoundaries,
    },
    Edited(EditSnapshot),
}

impl Document {
    #[cfg(test)]
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        Self::open_with_encoding(path, None)
    }

    #[cfg(test)]
    pub(crate) fn open_with_encoding(
        path: &Path,
        preferred: Option<TextEncoding>,
    ) -> io::Result<Self> {
        Self::from_source(Arc::new(Source::open(path)?), preferred, None)
    }

    /// 根据文件头和用户选择确定快照编码。可编辑文件复用已读取的完整字节，只读文件按需取样。
    pub(crate) fn from_source(
        source: Arc<Source>,
        preferred: Option<TextEncoding>,
        file_bytes: Option<&[u8]>,
    ) -> io::Result<Self> {
        let mut header = [0; 4];
        let prefix = if let Some(bytes) = file_bytes {
            &bytes[..bytes.len().min(header.len())]
        } else {
            let size = source.len().min(header.len() as u64) as usize;
            source.read_exact(SourceOffset(0), &mut header[..size])?;
            &header[..size]
        };
        let bom = match preferred {
            // EF BB BF 也能作为合法 GB 字符的开头。用户明确指定 GB 时保留全部正文字节。
            Some(gb) if gb.is_gb() && prefix.starts_with(TextEncoding::Utf8.bom()) => None,
            // FF FE 00 00 也可以是以 NUL 开头的 UTF-16LE 正文。
            Some(TextEncoding::Utf16Le) if prefix.starts_with(TextEncoding::Utf16Le.bom()) => {
                Some(TextEncoding::Utf16Le)
            }
            _ => detect_bom(prefix)?,
        };
        if let (Some(bom), Some(chosen)) = (bom, preferred)
            && chosen != bom
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "The file has a {} BOM. Reopen it with that encoding.",
                    bom.name()
                ),
            ));
        }
        let encoding = match (preferred.or(bom), file_bytes) {
            (Some(encoding), _) => encoding,
            (None, Some(bytes)) => detect::from_bytes(bytes),
            (None, None) => detect::from_samples(source.len(), |offset, bytes| {
                source.read_exact(SourceOffset(offset), bytes)
            })?,
        };
        Ok(Self::Source {
            source,
            body_start: SourceOffset(bom.map_or(0, |encoding| encoding.bom().len() as u64)),
            encoding,
            boundaries: GbBoundaries::default(),
        })
    }

    pub(crate) fn encoding(&self) -> TextEncoding {
        match self {
            Self::Source { encoding, .. } => *encoding,
            Self::Edited(snapshot) => snapshot.encoding(),
        }
    }

    pub(crate) fn len(&self) -> u64 {
        match self {
            Self::Source {
                source, body_start, ..
            } => source.len() - body_start.0,
            Self::Edited(snapshot) => snapshot.len(),
        }
    }

    pub(crate) fn validate(&self) -> io::Result<()> {
        match self {
            Self::Source { source, .. } => source.validate(),
            Self::Edited(_) => Ok(()),
        }
    }

    /// 在固定版本中取包含指定字节的字符起点，文末位置保留。后台长距离寻找按块响应取消。
    pub(crate) fn scalar_start_cancellable(
        &self,
        at: u64,
        keep_going: impl FnMut() -> bool,
    ) -> io::Result<u64> {
        if at > self.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Position is outside the document",
            ));
        }
        if at == self.len() || at == 0 {
            return Ok(at);
        }
        if let Self::Edited(snapshot) = self {
            return snapshot.document_offset(snapshot.utf8_offset(at)?);
        }
        if let Self::Source {
            encoding,
            boundaries,
            ..
        } = self
            && encoding.is_gb()
        {
            return boundaries.resolve(
                *encoding,
                at,
                |base, size| self.read(DocumentOffset(base), size),
                true,
                keep_going,
            );
        }
        let encoding = self.encoding();
        let base = encoding.align_unit(at.saturating_sub(4));
        let bytes = self.read(DocumentOffset(base), (at - base) as usize + 4)?;
        Ok(base + encoding.unit_start(&bytes, (at - base) as usize) as u64)
    }

    pub(crate) fn scalar_start(&self, at: u64) -> io::Result<u64> {
        self.scalar_start_cancellable(at, || true)
    }

    /// 后台预览远跳只能读附近字节。若连续 GB 字节无法局部消歧，等已有行索引到达再试。
    pub(crate) fn preview_scalar_start(
        &self,
        at: u64,
        keep_going: impl FnMut() -> bool,
    ) -> io::Result<u64> {
        if let Self::Source {
            encoding,
            boundaries,
            ..
        } = self
            && encoding.is_gb()
        {
            boundaries.resolve(
                *encoding,
                at,
                |base, size| self.read(DocumentOffset(base), size),
                false,
                keep_going,
            )
        } else {
            self.scalar_start_cancellable(at, keep_going)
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

    /// 从已知标量边界按字节预算取块，最后一块保留残缺输入，交给解码器报告精确位置。
    pub(crate) fn read_scalar_block(
        &self,
        range: Range<u64>,
        budget: usize,
        scratch: &mut [u8],
    ) -> io::Result<usize> {
        let length = (range.end - range.start).min((budget + SCALAR_LOOKAHEAD) as u64) as usize;
        let bytes = &mut scratch[..length];
        self.read_exact(DocumentOffset(range.start), bytes)?;
        Ok(if length > budget {
            self.encoding().unit_start(bytes, budget)
        } else {
            length
        })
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
            Self::Source {
                source, body_start, ..
            } => source.read_exact(SourceOffset(body_start.0 + start.0), bytes),
            Self::Edited(snapshot) => snapshot.read_exact(start.0, bytes),
        }
    }
}

/// 视口独占的有限页缓存，顺序索引直接从快照读，以免逐出视口热页。
pub(crate) struct PageCache {
    document: Arc<Document>,
    pages: VecDeque<(u64, Vec<u8>)>,
    bytes_read: u64,
    pub(crate) boundary_wait: u64,
}

impl PageCache {
    /// 屏幕远跳只使用附近热页或一个已知块；没有可信边界时由索引推进后重试。
    pub(crate) fn gb_scalar_start(&mut self, at: u64) -> io::Result<u64> {
        if at == 0 || at == self.len() {
            return Ok(at);
        }
        let document = self.document.clone();
        let result = match &*document {
            Document::Edited(_) => document.scalar_start(at),
            Document::Source {
                encoding,
                boundaries,
                ..
            } => boundaries.resolve(
                *encoding,
                at,
                |base, size| self.read(base, size),
                false,
                || true,
            ),
        };
        if result
            .as_ref()
            .is_err_and(|e| e.kind() == io::ErrorKind::WouldBlock)
        {
            self.boundary_wait = at - at % GB_STRIDE as u64;
        }
        result
    }
    pub(crate) fn encoding(&self) -> TextEncoding {
        self.document.encoding()
    }

    pub(crate) fn new(document: Arc<Document>) -> Self {
        Self {
            document,
            pages: VecDeque::new(),
            bytes_read: 0,
            boundary_wait: 0,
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
    fn ambiguous_utf32le_header_needs_explicit_utf16le_to_preserve_leading_nul() {
        let mut file = NamedTempFile::new().unwrap();
        file.write_all(b"\xff\xfe\0\0A\0").unwrap();
        let error = Document::open(file.path()).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("UTF-32LE"));

        let document =
            Document::open_with_encoding(file.path(), Some(TextEncoding::Utf16Le)).unwrap();
        assert_eq!(document.encoding(), TextEncoding::Utf16Le);
        assert_eq!(document.len(), 4);
        let body = document.read(DocumentOffset(0), 4).unwrap();
        assert_eq!(body, b"\0\0A\0");
        assert_eq!(document.encoding().decode_strict(&body).unwrap(), "\0A");
    }

    #[test]
    fn explicit_encoding_must_match_an_unambiguous_bom() {
        let encodings = [
            TextEncoding::Utf8,
            TextEncoding::Utf16Le,
            TextEncoding::Utf16Be,
        ];
        for detected in encodings {
            let mut file = NamedTempFile::new().unwrap();
            file.write_all(detected.bom()).unwrap();
            for preferred in encodings {
                let result = Document::open_with_encoding(file.path(), Some(preferred));
                if preferred == detected {
                    assert_eq!(result.unwrap().encoding(), detected);
                } else {
                    let error = result.err().unwrap();
                    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
                    assert!(error.to_string().contains(detected.name()));
                }
            }
        }
    }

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
