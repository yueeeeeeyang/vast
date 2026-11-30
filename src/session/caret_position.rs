//! 视口不能直接给出光标坐标时，复用行索引找到行首，在后台按原文测量显示列。

use super::Session;
use crate::{document::Document, position::DocumentOffset};
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
};

const COLUMN_BLOCK: usize = 64 * 1024;

pub struct CaretPositionTask {
    cancelled: Arc<AtomicBool>,
    result: Receiver<io::Result<(u64, u64)>>,
}

impl Session {
    /// 查询逻辑字节处的一基行号和显示列。索引未覆盖时返回空，读取错误通过任务交付。
    pub fn resolve_caret(&self, byte: u64) -> io::Result<Option<CaretPositionTask>> {
        let mut document = self
            .current_document()
            .cloned()
            .ok_or_else(Self::not_ready)?;
        if byte > document.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Cursor position is outside the document",
            ));
        }
        if self.is_editable() {
            document = Arc::new(Document::Edited(self.edit_snapshot()?));
        } else if self.shared.index.scanned() < byte {
            return Ok(None);
        }
        let shared = self.shared.clone();
        let (send, result) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        thread::Builder::new()
            .name("vast-caret".into())
            .spawn(move || {
                let position = (|| {
                    document.validate()?;
                    let line = shared
                        .index
                        .line_number_at(&document, byte, None)?
                        .ok_or_else(Self::not_ready)?;
                    let start = shared
                        .index
                        .locate(&document, line)?
                        .ok_or_else(Self::not_ready)?;
                    let column = caret_column(&document, start, byte, &stop)?;
                    document.validate()?;
                    Ok((line, column))
                })();
                if send.send(position).is_ok() {
                    (shared.notify)();
                }
            })?;
        Ok(Some(CaretPositionTask { cancelled, result }))
    }
}

impl CaretPositionTask {
    /// 非阻塞领取本次请求的精确坐标，任务尚在读取时返回空。
    pub fn poll(&self) -> Option<io::Result<(u64, u64)>> {
        match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(io::Error::other(
                "Cursor position lookup ended without a result",
            ))),
        }
    }
}

impl Drop for CaretPositionTask {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

/// 复用视口的制表位、宽字符及非法 UTF-8 规则。字节跳转允许停在字形内部或 CRLF 的 LF 上。
fn caret_column(doc: &Document, mut start: u64, byte: u64, stop: &AtomicBool) -> io::Result<u64> {
    let encoding = doc.encoding();
    let mut column = 0;
    while start < byte {
        if stop.load(Ordering::Relaxed) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "The cursor position changed",
            ));
        }
        let budget = (byte - start).min(COLUMN_BLOCK as u64) as usize;
        let bytes = doc.read(DocumentOffset(start), budget + 3)?;
        let mut end = encoding.unit_start(&bytes, budget);
        if let Some(line_end) = encoding.find_break(&bytes[..end]) {
            end = line_end;
        }
        let (used, next_column) = encoding.measure(&bytes, end, column, u64::MAX);
        column = next_column;
        if used == 0 || budget as u64 == byte - start {
            break;
        }
        start += used as u64;
    }
    Ok(column + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn offscreen_column_preserves_wide_characters_invalid_bytes_tabs_and_crlf() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let mut bytes = vec![b'x'; COLUMN_BLOCK - 1];
        bytes.extend_from_slice("中\tA".as_bytes());
        bytes.extend_from_slice(b"\xe2\x82\r\n");
        std::fs::write(file.path(), &bytes).unwrap();
        let doc = Document::open(file.path()).unwrap();
        let base = COLUMN_BLOCK as u64;
        let stop = AtomicBool::new(false);
        for (byte, column) in [
            (base, base),
            (base + 2, base + 2),
            (base + 3, base + 5),
            (base + 4, base + 6),
            (base + 6, base + 7),
            (base + 7, base + 7),
        ] {
            assert_eq!(caret_column(&doc, 0, byte, &stop).unwrap(), column);
        }
        stop.store(true, Ordering::Relaxed);
        assert_eq!(
            caret_column(&doc, 0, base, &stop).unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
    }

    #[test]
    fn utf16_offscreen_caret_counts_source_bytes_across_a_split_surrogate_pair() {
        use crate::TextEncoding;
        let prefix = COLUMN_BLOCK / 2 - 1;
        let text = format!("头\r\n{}😀上\te\u{301}\r\n尾", "x".repeat(prefix));
        for encoding in [TextEncoding::Utf16Le, TextEncoding::Utf16Be] {
            let mut body = Vec::new();
            encoding.try_encode_into(&text, &mut body).unwrap();
            let file = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(file.path(), [encoding.bom(), &body].concat()).unwrap();
            let doc = Document::open(file.path()).unwrap();
            let stop = AtomicBool::new(false);
            let start = 6;
            let pair = start + 2 * prefix as u64;
            let first_column = prefix as u64 + 1;
            for (inside, column) in [
                (0, 0),
                (1, 0),
                (2, 0),
                (3, 0),
                (4, 2),
                (5, 2),
                (6, 4),
                (7, 4),
                (8, 5),
                (10, 6),
                (11, 6),
                (12, 6),
                (13, 6),
                (14, 6),
                (15, 6),
            ] {
                assert_eq!(
                    caret_column(&doc, start, pair + inside, &stop).unwrap(),
                    first_column + column,
                    "{encoding:?} {inside}"
                );
            }
            // 从公共会话入口异步解析代理对内部、CRLF 末字节以及下一行行首。
            let notify = thread::current();
            let mut session = Session::open(file.path().into(), move || notify.unpark()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while session.is_loading() {
                session.poll();
                assert!(Instant::now() < deadline, "打开 UTF-16 文档超时");
                if session.is_loading() {
                    thread::park_timeout(Duration::from_millis(10));
                }
            }
            for (byte, position) in [
                (pair + 3, (2, first_column)),
                (pair + 15, (2, first_column + 6)),
                (pair + 16, (3, 1)),
            ] {
                let task = session.resolve_caret(byte).unwrap().unwrap();
                loop {
                    if let Some(result) = task.poll() {
                        assert_eq!(result.unwrap(), position);
                        break;
                    }
                    assert!(Instant::now() < deadline, "等候 UTF-16 光标超时");
                    thread::park_timeout(Duration::from_millis(10));
                }
            }
        }
    }

    #[test]
    fn background_position_uses_edited_snapshot_and_checks_bounds() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), "a\r\n中\tX").unwrap();
        let notify = thread::current();
        let mut session = Session::open(file.path().into(), move || notify.unpark()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while session.view().is_none() {
            session.poll();
            assert!(Instant::now() < deadline);
            thread::park_timeout(Duration::from_millis(1));
        }
        session.replace(0..1, "a\n").unwrap();
        let task = session.resolve_caret(8).unwrap().unwrap();
        loop {
            if let Some(result) = task.poll() {
                assert_eq!(result.unwrap(), (3, 5));
                break;
            }
            assert!(Instant::now() < deadline);
            thread::park_timeout(Duration::from_millis(1));
        }
        assert!(
            matches!(session.resolve_caret(u64::MAX), Err(e) if e.kind() == io::ErrorKind::InvalidInput)
        );
    }
}
