//! 格式化读取固定快照，匿名临时文件交给原有只读视口、搜索与高亮使用。
use super::{Session, Shared};
use crate::{
    TextEncoding,
    document::{Document, SCALAR_LOOKAHEAD},
    json_format::format_json,
    storage::Source,
};
use std::{
    fs::File,
    io::{self, Read},
    path::PathBuf,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
};

const BLOCK_BYTES: usize = 64 * 1024;

/// 格式化任务绑定原文件、路径和编辑版本。释放任务会取消后台工作。
pub struct JsonFormatTask {
    owner: Weak<Shared>,
    path: PathBuf,
    revision: u64,
    cancelled: Arc<AtomicBool>,
    result: Receiver<io::Result<File>>,
}

impl JsonFormatTask {
    /// 从已就绪的当前快照启动。读盘、解析和写临时文件都在后台，错误通过 poll 交付。
    pub fn start(session: &Session) -> io::Result<Self> {
        if let Some(error) = session.shared.failure.get() {
            return Err(io::Error::other(error.clone()));
        }
        let document = session.selection_document()?;
        let path = session
            .path
            .as_ref()
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "JSON 格式化预览需要已命名的文档",
                )
            })?
            .clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&cancelled);
        let (sender, result) = mpsc::channel();
        let notify = session.shared.notify.clone();
        thread::Builder::new()
            .name("vast-json-preview".into())
            .spawn(move || {
                let ready = format_snapshot(&document, &stop);
                if sender.send(ready).is_ok() {
                    notify();
                }
            })?;
        Ok(Self {
            owner: Arc::downgrade(&session.shared),
            path,
            revision: session.revision(),
            cancelled,
            result,
        })
    }

    /// 调用者可据此判断源文档编辑后是否要重新格式化。
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// 未就绪返回空值；成功交付独立只读会话。原文切换或修改后返回取消错误。
    pub fn poll(&self, session: &Session) -> Option<io::Result<Session>> {
        if self.owner.as_ptr() != Arc::as_ptr(&session.shared)
            || self.revision != session.revision()
            || Some(self.path.as_path()) != session.path()
        {
            self.cancelled.store(true, Ordering::Release);
            return Some(Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "原文已切换或修改",
            )));
        }
        if let Some(error) = session.shared.failure.get() {
            self.cancelled.store(true, Ordering::Release);
            return Some(Err(io::Error::other(error.clone())));
        }
        let file = match self.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => {
                return Some(Err(io::Error::other("JSON 格式化线程未返回结果")));
            }
        };
        Some(file.and_then(|file| {
            let source = Source::preview(&self.path, file)?;
            Session::start(
                Some(self.path.clone()),
                Some(TextEncoding::Utf8),
                Some(Arc::new(source)),
                session.shared.notify.clone(),
            )
        }))
    }
}

impl Drop for JsonFormatTask {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

/// 只有完整 JSON 且源快照仍然有效才开放预览；匿名文件在所有失败和取消路径自动清理。
fn format_snapshot(document: &Document, cancelled: &AtomicBool) -> io::Result<File> {
    document.validate()?;
    let mut output = tempfile::tempfile()?;
    let input = Utf8Input {
        document,
        cancelled,
        offset: 0,
        consumed: 0,
        decoded: String::new(),
        scratch: Vec::new(),
    };
    format_json(input, &mut output)?;
    document.validate()?;
    Ok(output)
}

/// 编辑快照直接取已解码的树块。只读源文件从已知标量边界严格解码，保留一个块的 UTF-8。
struct Utf8Input<'a> {
    document: &'a Document,
    cancelled: &'a AtomicBool,
    offset: u64,
    consumed: usize,
    decoded: String,
    scratch: Vec<u8>,
}

impl Read for Utf8Input<'_> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if self.cancelled.load(Ordering::Acquire) {
            // Interrupted 会被部分标准库读操作自动重试，取消请求必须结束本次读操作。
            return Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "已取消 JSON 格式化",
            ));
        }
        if output.is_empty() {
            return Ok(0);
        }
        if let Document::Edited(snapshot) = self.document {
            if self.offset == snapshot.utf8_len() {
                return Ok(0);
            }
            let (chunk, start) = snapshot.utf8_chunk(self.offset)?;
            let count = (&chunk.as_bytes()[(self.offset - start) as usize..]).read(output)?;
            self.offset += count as u64;
            return Ok(count);
        }
        if self.consumed == self.decoded.len() {
            let end = self.document.len();
            if self.offset == end {
                return Ok(0);
            }
            self.scratch.resize(
                (end - self.offset).min((BLOCK_BYTES + SCALAR_LOOKAHEAD) as u64) as usize,
                0,
            );
            let count = self.document.read_scalar_block(
                self.offset..end,
                BLOCK_BYTES,
                &mut self.scratch,
            )?;
            let decoded = self
                .document
                .encoding()
                .decode_strict_at(&self.scratch[..count], self.offset)?;
            self.decoded = decoded.into_owned();
            self.offset += count as u64;
            self.consumed = 0;
        }
        let count = (&self.decoded.as_bytes()[self.consumed..]).read(output)?;
        self.consumed += count;
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SaveTask;
    use std::{
        fs,
        io::{Seek, Write},
        time::{Duration, Instant},
    };

    fn ready(session: &mut Session) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while session.view().is_none() {
            session.poll();
            assert!(session.error().is_none(), "{:?}", session.error());
            assert!(Instant::now() < deadline, "等待读取视口超时");
            thread::yield_now();
        }
    }

    fn result(task: &JsonFormatTask, source: &Session) -> io::Result<Session> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(result) = task.poll(source) {
                return result;
            }
            assert!(Instant::now() < deadline, "等待格式化结果超时");
            thread::yield_now();
        }
    }

    #[test]
    fn preview_uses_the_active_revision_and_keeps_original_save_and_undo_independent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("原文.json");
        fs::write(&path, r#"{"k":1}"#).unwrap();
        let mut source = Session::open(path.clone(), || {}).unwrap();
        ready(&mut source);
        let old = JsonFormatTask::start(&source).unwrap();
        source.replace(5..6, "20").unwrap();
        assert!(
            matches!(old.poll(&source), Some(Err(error)) if error.kind() == io::ErrorKind::Interrupted)
        );
        let task = JsonFormatTask::start(&source).unwrap();
        assert_eq!(task.revision(), source.revision());
        let mut view = result(&task, &source).unwrap();
        ready(&mut view);
        assert_eq!(view.path(), Some(path.as_path()));
        assert_eq!(
            view.read_text(0..view.length().unwrap()).unwrap(),
            "{\n  \"k\": 20\n}"
        );
        assert!(!view.is_editable() && !view.is_dirty());
        assert!(view.replace(0..1, "x").is_err());
        let copy = dir.path().join("副本.json");
        assert!(SaveTask::start_as(&view, copy.clone(), || {}).is_err());
        assert!(!copy.exists());
        assert!(source.is_dirty());
        source.undo().unwrap();
        assert!(!source.is_dirty());
        assert_eq!(fs::read_to_string(path).unwrap(), r#"{"k":1}"#);
    }

    #[test]
    fn disk_input_decodes_complete_characters_at_block_boundaries_for_each_encoding() {
        for encoding in [
            TextEncoding::Utf8,
            TextEncoding::Utf16Le,
            TextEncoding::Utf16Be,
            TextEncoding::Gbk,
            TextEncoding::Gb18030,
        ] {
            let prefix = "x".repeat(BLOCK_BYTES / encoding.unit_bytes() - 3);
            let glyph = if encoding == TextEncoding::Gbk {
                "汉"
            } else {
                "🌊"
            };
            let text = format!("[\"{prefix}{glyph}\"]");
            let mut bytes = encoding.bom().to_vec();
            encoding.try_encode_into(&text, &mut bytes).unwrap();
            let file = tempfile::NamedTempFile::new().unwrap();
            fs::write(file.path(), bytes).unwrap();
            let document = Document::open_with_encoding(file.path(), Some(encoding)).unwrap();
            let mut output = format_snapshot(&document, &AtomicBool::new(false)).unwrap();
            output.rewind().unwrap();
            let mut pretty = String::new();
            output.read_to_string(&mut pretty).unwrap();
            assert_eq!(pretty, format!("[\n  \"{prefix}{glyph}\"\n]"));
        }
    }

    #[test]
    fn invalid_syntax_encoding_and_cancelled_reads_return_no_preview() {
        let file = tempfile::NamedTempFile::new().unwrap();
        for invalid in [&b"{\"key\":}"[..], b"\"\xff\""] {
            fs::write(file.path(), invalid).unwrap();
            let doc = Document::open_with_encoding(file.path(), Some(TextEncoding::Utf8)).unwrap();
            assert_eq!(
                format_snapshot(&doc, &AtomicBool::new(false))
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidData
            );
        }
        fs::write(file.path(), "[1]").unwrap();
        let doc = Document::open(file.path()).unwrap();
        assert_eq!(
            format_snapshot(&doc, &AtomicBool::new(true))
                .unwrap_err()
                .kind(),
            io::ErrorKind::ConnectionAborted
        );
    }

    #[test]
    fn formatting_a_file_over_the_edit_limit_reaches_the_last_value() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("大文件.json");
        let mut file = File::create(&path).unwrap();
        let space = vec![b' '; 1024 * 1024];
        for _ in 0..crate::EDIT_LIMIT_BYTES / space.len() as u64 {
            file.write_all(&space).unwrap();
        }
        file.write_all(b"[123]").unwrap();
        drop(file);
        let mut source = Session::open(path, || {}).unwrap();
        ready(&mut source);
        assert!(!source.is_editable());
        let mut view = result(&JsonFormatTask::start(&source).unwrap(), &source).unwrap();
        ready(&mut view);
        assert_eq!(
            view.read_text(0..view.length().unwrap()).unwrap(),
            "[\n  123\n]"
        );
    }
}
