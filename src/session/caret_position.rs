//! 视口不能直接给出光标坐标时，复用行索引找到行首，在后台按原文测量显示列。

use super::Session;
use crate::{document::Document, encoding, position::DocumentOffset};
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
        let mut end = encoding::unit_start(&bytes, budget);
        if let Some(line_end) = memchr::memchr2(b'\r', b'\n', &bytes[..end]) {
            end = line_end;
        }
        let (used, next_column) = encoding::measure(&bytes, end, column, u64::MAX);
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
