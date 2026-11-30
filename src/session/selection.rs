//! 鼠标多击只返回当前文档的字节区间，边界跨越视口时按块查找。
mod word;

use super::Session;
use crate::{document::Document, line_index::LineIndex, position::DocumentOffset};
use std::{
    io,
    ops::Range,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
};

const BLOCK: usize = 32 * 1024;

/// 多击所选择的文本单位。逻辑行包含其原始行尾。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SelectionUnit {
    Word,
    Line,
}

/// 后台边界查找由当前鼠标操作持有；释放或切换文档后结果失效。
pub struct SelectionTask<T = Range<u64>> {
    document: Weak<Document>,
    cancelled: Arc<AtomicBool>,
    result: Receiver<io::Result<T>>,
}

impl Session {
    /// 从当前快照中取得包含 byte 的词或逻辑行。坐标不含 BOM，文件尾表示最后一行的末端。
    pub fn select_unit(&self, byte: u64, unit: SelectionUnit) -> io::Result<SelectionTask> {
        if let Some(message) = self.shared.failure.get() {
            return Err(io::Error::other(message.clone()));
        }
        let document = self
            .current_document()
            .cloned()
            .ok_or_else(Self::not_ready)?;
        if byte > document.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Selection is outside the document",
            ));
        }
        let (task, sender) = SelectionTask::new(&document);
        let cancelled = task.cancelled.clone();
        // 可见行中的明确定界可当帧交付，使紧随多击到达的复制和输入操作使用新选区。
        if let Some(range) = self.view().and_then(|view| {
            view.rows.iter().find_map(|row| match unit {
                SelectionUnit::Word => word::visible_range(row, byte),
                SelectionUnit::Line => row.known_line_at(byte),
            })
        }) {
            sender.send(Ok(range)).expect("当前选区持有接收端");
            return Ok(task);
        }
        // 首次编辑前视口仍以磁盘快照标识版本，但小文件已备有 Rope。选择与随后输入
        // 共用这份内存文本，避免编辑事件为了跨屏词界等待磁盘 I/O。
        let document = match document.as_ref() {
            Document::Source { .. } if self.is_editable() => {
                Arc::new(Document::Edited(self.edit_snapshot()?))
            }
            _ => document,
        };
        let shared = self.shared.clone();
        thread::Builder::new()
            .name("vast-selection".into())
            .spawn(move || {
                let found = (|| {
                    check_cancel(&cancelled)?;
                    document.validate()?;
                    let range = match unit {
                        SelectionUnit::Word => word::range(&document, byte, &cancelled)?,
                        SelectionUnit::Line => {
                            line_range(&document, &shared.index, byte, &cancelled)?
                        }
                    };
                    document.validate()?;
                    Ok(range)
                })();
                if sender.send(found).is_ok() {
                    (shared.notify)();
                }
            })?;
        Ok(task)
    }

    /// 捕获此时的选区与版本，由后台解析字符边界及文本。释放任务或切换文档使结果失效。
    pub fn copy_selection(&self, range: Range<u64>) -> io::Result<SelectionTask<String>> {
        if let Some(error) = self.shared.failure.get() {
            return Err(io::Error::other(error.clone()));
        }
        let identity = self.current_document().ok_or_else(Self::not_ready)?;
        super::editing::validate_range(&range, identity.len())?;
        let document = self.selection_document()?;
        let (task, sender) = SelectionTask::new(identity);
        let cancelled = task.cancelled.clone();
        let notify = self.shared.notify.clone();
        thread::Builder::new()
            .name("vast-copy-selection".into())
            .spawn(move || {
                let text = super::editing::selected_text(&document, range, false, || {
                    !cancelled.load(Ordering::Relaxed)
                });
                if sender.send(text).is_ok() {
                    notify();
                }
            })?;
        Ok(task)
    }
}

impl<T> SelectionTask<T> {
    fn new(document: &Arc<Document>) -> (Self, mpsc::Sender<io::Result<T>>) {
        let (sender, result) = mpsc::channel();
        (
            Self {
                document: Arc::downgrade(document),
                cancelled: Arc::new(AtomicBool::new(false)),
                result,
            },
            sender,
        )
    }

    /// 非阻塞领取选区范围或复制文本，检查当前文档身份。取得结果后应释放任务。
    pub fn poll(&self, session: &Session) -> Option<io::Result<T>> {
        if let Err(error) = self.validate_session(session) {
            return Some(Err(error));
        }
        match self.result.try_recv() {
            Ok(range) => Some(range),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(io::Error::other(
                "Selection lookup ended without a result",
            ))),
        }
    }

    fn validate_session(&self, session: &Session) -> io::Result<()> {
        if let Some(error) = session.shared.failure.get() {
            return Err(io::Error::other(error.clone()));
        }
        if !session
            .current_document()
            .is_some_and(|doc| self.document.as_ptr() == Arc::as_ptr(doc))
        {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "The document changed. Select the text again.",
            ));
        }
        Ok(())
    }
}

impl SelectionTask<Range<u64>> {
    /// 用户紧随多击输入时，先完成可编辑快照上的边界计算。只读文档可能有数百 GiB，
    /// 只能异步领取；该方法对只读文档、过期版本及读取失败返回错误。
    pub fn finish_for_edit(&self, session: &Session) -> io::Result<Range<u64>> {
        self.validate_session(session)?;
        if !session.is_editable() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "The read-only selection is still loading",
            ));
        }
        self.result
            .recv()
            .map_err(|_| io::Error::other("Selection lookup ended without a result"))?
    }
}

impl<T> Drop for SelectionTask<T> {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

fn check_cancel(cancelled: &AtomicBool) -> io::Result<()> {
    if cancelled.load(Ordering::Relaxed) {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Selection lookup was canceled",
        ))
    } else {
        Ok(())
    }
}

/// 索引已覆盖的巨行按摘要找到两端。首次远跳时从点击处向外读，不等待文件前缀扫描。
fn line_range(
    doc: &Document,
    index: &LineIndex,
    byte: u64,
    cancelled: &AtomicBool,
) -> io::Result<Range<u64>> {
    let encoding = doc.encoding();
    let unit = encoding.unit_bytes();
    let aligned = encoding.align_unit(byte);
    let mut end = aligned;
    let known_start = index.move_lines(doc, byte, 0)?;
    if let Some(start) = known_start
        && let Some(next) = index.move_lines(doc, byte, 1)?
    {
        // 最后一行向下移动时索引会钳制到本行，其右边界是文档末尾。
        return Ok(start..if next == start { doc.len() } else { next });
    }
    // 直接命中 CRLF 的 LF 时，向左扫描要略过同一换行的 CR。
    let start = if let Some(start) = known_start {
        start
    } else {
        let mut start = aligned;
        if start >= unit as u64 {
            let base = start - unit as u64;
            let pair = doc.read(DocumentOffset(base), 2 * unit)?;
            if encoding.break_width(&pair, 0) == 2 * unit {
                start = base;
            }
        }
        while start > 0 {
            check_cancel(cancelled)?;
            let base = start.saturating_sub(BLOCK as u64);
            let bytes = doc.read(DocumentOffset(base), (start - base) as usize)?;
            if let Some(index) = encoding.rfind_break(&bytes) {
                start = base + (index + unit) as u64;
                break;
            }
            start = base;
        }
        start
    };
    while end < doc.len() {
        check_cancel(cancelled)?;
        let bytes = doc.read(DocumentOffset(end), BLOCK + unit)?;
        let body = &bytes[..BLOCK.min(bytes.len())];
        if let Some(index) = encoding.find_break(body) {
            end += (index + encoding.break_width(&bytes, index)) as u64;
            break;
        }
        end += body.len() as u64;
    }
    Ok(start..end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Seek, SeekFrom, Write},
        time::{Duration, Instant},
    };
    use tempfile::NamedTempFile;

    fn source(bytes: &[u8]) -> (NamedTempFile, Document) {
        let mut file = NamedTempFile::new().unwrap();
        file.write_all(bytes).unwrap();
        let doc = Document::open(file.path()).unwrap();
        (file, doc)
    }

    fn open_session(file: &NamedTempFile) -> Session {
        let notify = thread::current();
        let mut session = Session::open(file.path().to_owned(), move || notify.unpark()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while session.view().is_none() {
            session.poll();
            assert!(Instant::now() < deadline);
            if session.view().is_none() {
                thread::park_timeout(Duration::from_millis(10));
            }
        }
        session
    }

    #[test]
    fn words_cross_pages_and_preserve_raw_invalid_sequences_and_graphemes() {
        let prefix = ".".repeat(BLOCK - 3);
        let sample = "标记_a1\u{301}\t  👩‍💻!🇨🇳";
        let mut bytes = [prefix.as_bytes(), sample.as_bytes()].concat();
        let invalid = bytes.len();
        bytes.extend(b"\xe2\x82!");
        let (_file, doc) = source(&bytes);
        let stop = AtomicBool::new(false);
        let mut start = prefix.len();
        for unit in ["标记_a1\u{301}", "\t  ", "👩‍💻", "!", "🇨🇳"] {
            let end = start + unit.len();
            for at in start..end {
                assert_eq!(
                    word::range(&doc, at as u64, &stop).unwrap(),
                    start as u64..end as u64
                );
            }
            start = end;
        }
        for at in [invalid, invalid + 1] {
            assert_eq!(
                word::range(&doc, at as u64, &stop).unwrap(),
                invalid as u64..invalid as u64 + 2
            );
        }
        assert_eq!(
            word::range(&doc, doc.len(), &stop).unwrap(),
            doc.len()..doc.len()
        );
    }

    #[test]
    fn a_combining_cluster_and_ascii_identifier_span_many_selection_blocks() {
        let text = format!(
            "!{}e{}.",
            "a".repeat(BLOCK + 5),
            "\u{301}".repeat(BLOCK * 2)
        );
        let (_file, doc) = source(text.as_bytes());
        let stop = AtomicBool::new(false);
        for at in [BLOCK, 3 * BLOCK, text.len() - 2] {
            assert_eq!(
                word::range(&doc, at as u64, &stop).unwrap(),
                1..text.len() as u64 - 1
            );
        }
        stop.store(true, Ordering::Relaxed);
        assert_eq!(
            word::range(&doc, 1, &stop).unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
    }

    #[test]
    fn unindexed_line_at_large_offset_and_crlf_across_a_page_are_complete() {
        let mut file = NamedTempFile::new().unwrap();
        let offset = 5u64 << 30;
        let line = vec![b'X'; BLOCK - 1];
        file.seek(SeekFrom::Start(offset - 1)).unwrap();
        file.write_all(b"\n").unwrap();
        file.write_all(&line).unwrap();
        file.write_all(b"\r\nB\r\n\n").unwrap();
        let doc = Document::open(file.path()).unwrap();
        let index = LineIndex::default();
        let stop = AtomicBool::new(false);
        let next = offset + BLOCK as u64 + 1;
        for byte in [offset, offset + 1, next - 2, next - 1] {
            assert_eq!(line_range(&doc, &index, byte, &stop).unwrap(), offset..next);
        }
        assert_eq!(
            line_range(&doc, &index, next + 2, &stop).unwrap(),
            next..next + 3
        );
        assert_eq!(
            line_range(&doc, &index, next + 3, &stop).unwrap(),
            next + 3..next + 4
        );
        assert_eq!(
            line_range(&doc, &index, doc.len(), &stop).unwrap(),
            doc.len()..doc.len()
        );
    }

    #[test]
    fn utf16_unindexed_line_selection_handles_split_crlf_and_data_resembling_lf() {
        use crate::TextEncoding;
        let start = 5_u64 << 30;
        for encoding in [TextEncoding::Utf16Le, TextEncoding::Utf16Be] {
            let mut file = NamedTempFile::new().unwrap();
            file.write_all(encoding.bom()).unwrap();
            let mut raw = Vec::new();
            encoding.try_encode_into("H\n", &mut raw).unwrap();
            file.write_all(&raw).unwrap();
            // BOM 占两个物理字节。这一行从逻辑 start 开始，末尾的 CR 与 LF 恰好跨过读取块。
            file.seek(SeekFrom::Start(start)).unwrap();
            let line = "上".repeat(BLOCK / 2 - 1);
            encoding
                .try_encode_into(&format!("\n{line}\r\n😀\r\n\r尾"), &mut raw)
                .unwrap();
            file.write_all(&raw).unwrap();
            file.write_all(&[0x0a]).unwrap();
            let doc = Document::open(file.path()).unwrap();
            let index = LineIndex::default();
            let stop = AtomicBool::new(false);
            let next = start + BLOCK as u64 + 2;
            for byte in [
                start,
                start + 1,
                next - 5,
                next - 4,
                next - 3,
                next - 2,
                next - 1,
            ] {
                assert_eq!(
                    line_range(&doc, &index, byte, &stop).unwrap(),
                    start..next,
                    "{encoding:?} {byte}"
                );
            }
            for byte in next..next + 8 {
                assert_eq!(
                    line_range(&doc, &index, byte, &stop).unwrap(),
                    next..next + 8
                );
            }
            assert_eq!(
                line_range(&doc, &index, next + 9, &stop).unwrap(),
                next + 8..next + 10
            );
            for byte in next + 10..=doc.len() {
                assert_eq!(
                    line_range(&doc, &index, byte, &stop).unwrap(),
                    next + 10..doc.len()
                );
            }
        }
    }

    #[test]
    fn pending_editable_word_uses_the_pinned_rope_before_the_first_edit() {
        let mut file = NamedTempFile::new().unwrap();
        let size = 4 * BLOCK;
        file.write_all(&vec![b'a'; size]).unwrap();
        let mut session = open_session(&file);
        // 外部改写使磁盘验证必定失败；首次编辑之前的选择仍从已载入的版本取得。
        file.as_file().set_len(2).unwrap();
        let task = session
            .select_unit((size / 2) as u64, SelectionUnit::Word)
            .unwrap();
        assert_eq!(task.finish_for_edit(&session).unwrap(), 0..size as u64);
        assert!(session.replace(0..size as u64, "x").is_err());
    }

    #[test]
    fn read_only_tasks_cannot_block_an_editing_command() {
        let mut file = NamedTempFile::new().unwrap();
        file.write_all(b"x\n").unwrap();
        file.as_file().set_len(crate::EDIT_LIMIT_BYTES + 1).unwrap();
        let session = open_session(&file);
        let task = session.select_unit(0, SelectionUnit::Line).unwrap();
        assert_eq!(
            task.finish_for_edit(&session).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(task.poll(&session).unwrap().unwrap(), 0..2);
    }

    #[test]
    fn fresh_clicks_use_the_view_and_edits_invalidate_previous_tasks() {
        let (file, _doc) = source("原始\r\n末行".as_bytes());
        let mut session = open_session(&file);
        for (unit, range) in [(SelectionUnit::Word, 0..6), (SelectionUnit::Line, 0..8)] {
            let task = session.select_unit(3, unit).unwrap();
            assert_eq!(
                task.poll(&session).expect("可见范围应同步交付").unwrap(),
                range
            );
        }
        let pending = session.select_unit(3, SelectionUnit::Word).unwrap();
        session.replace(0..6, "未保存").unwrap();
        assert_eq!(
            pending.poll(&session).unwrap().unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
        for (unit, range) in [(SelectionUnit::Word, 0..9), (SelectionUnit::Line, 0..11)] {
            let task = session.select_unit(3, unit).unwrap();
            assert_eq!(task.finish_for_edit(&session).unwrap(), range);
        }
        assert!(
            matches!(session.select_unit(u64::MAX, SelectionUnit::Word), Err(e) if e.kind() == io::ErrorKind::InvalidInput)
        );
    }
}
