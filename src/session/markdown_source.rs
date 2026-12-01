//! 全篇 Markdown 渲染需要同一快照的正文，读取与解码不占用绘制线程。

use super::{Session, Shared, editing::decode_range};
use crate::document::Document;
use std::{
    io,
    path::Path,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
};

/// 保留最后一次完成的解析结果，连续编辑时最多有一个后台任务和一份已展示的文档。
pub struct MarkdownSource<T> {
    session: Weak<Shared>,
    completed: Option<(u64, Result<T, String>)>,
    pending: Option<PendingRead<T>>,
}

impl<T> Default for MarkdownSource<T> {
    fn default() -> Self {
        Self {
            session: Weak::new(),
            completed: None,
            pending: None,
        }
    }
}

struct PendingRead<T> {
    revision: u64,
    cancelled: Arc<AtomicBool>,
    result: Receiver<io::Result<T>>,
}

impl<T: Send + 'static> MarkdownSource<T> {
    /// 用 prepare 在后台解析当前快照的完整 UTF-8 正文及可选路径，返回已就绪的版本号与结果。
    /// 首次未就绪时返回空值，更新期间仍可绘制上次成功的版本。失败返回原因，重新编辑或打开预览可重试。
    pub fn update<'a>(
        &'a mut self,
        session: &'a Session,
        prepare: fn(String, Option<&Path>) -> io::Result<T>,
    ) -> Result<Option<(u64, &'a T)>, &'a str> {
        if self.session.as_ptr() != Arc::as_ptr(&session.shared) {
            *self = Self {
                session: Arc::downgrade(&session.shared),
                ..Self::default()
            };
        }
        if let Some(error) = session.shared.failure.get() {
            self.pending = None;
            self.completed = None;
            return Err(error);
        }
        let revision = session.revision();
        if let Some(task) = &self.pending {
            if task.revision != revision {
                task.cancelled.store(true, Ordering::Relaxed);
            }
            if let Some(result) = task.poll() {
                if !task.cancelled.load(Ordering::Relaxed) {
                    self.completed = Some((revision, result.map_err(|error| error.to_string())));
                }
                self.pending = None;
            }
        }
        if self.pending.is_none()
            && self
                .completed
                .as_ref()
                .is_none_or(|(done, _)| *done != revision)
            && session.current_document().is_some()
        {
            match PendingRead::start(session, revision, prepare) {
                Ok(task) => self.pending = Some(task),
                Err(error) => self.completed = Some((revision, Err(error.to_string()))),
            }
        }
        match &self.completed {
            Some((done, Ok(source))) => Ok(Some((*done, source))),
            Some((done, Err(error))) if *done == revision => Err(error),
            _ => Ok(None),
        }
    }
}

impl<T: Send + 'static> PendingRead<T> {
    /// 固定当前快照后再入后台。即使后续版本取代了这个请求，结束通知也会唤醒界面读取最新版本。
    fn start(
        session: &Session,
        revision: u64,
        prepare: fn(String, Option<&Path>) -> io::Result<T>,
    ) -> io::Result<Self> {
        let document = session.selection_document()?;
        let path = session.path().map(Path::to_owned);
        let notify = session.shared.notify.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        let (sender, result) = mpsc::channel();
        thread::Builder::new()
            .name("vast-markdown-source".into())
            .spawn(move || {
                let prepared =
                    read_source(&document, || !stop.load(Ordering::Relaxed)).and_then(|text| {
                        if stop.load(Ordering::Relaxed) {
                            Err(io::Error::new(
                                io::ErrorKind::Interrupted,
                                "已取消 Markdown 解析",
                            ))
                        } else {
                            prepare(text, path.as_deref())
                        }
                    });
                if sender.send(prepared).is_ok() {
                    notify();
                }
            })?;
        Ok(Self {
            revision,
            cancelled,
            result,
        })
    }

    fn poll(&self) -> Option<io::Result<T>> {
        match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                Some(Err(io::Error::other("Markdown 正文读取线程意外结束")))
            }
        }
    }
}

impl<T> Drop for PendingRead<T> {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

/// 文本树已经是 UTF-8，直接按树块拼接。只读磁盘快照复用选区解码器，保留原换行及无效字节的替代字符。
fn read_source(document: &Document, mut keep_going: impl FnMut() -> bool) -> io::Result<String> {
    if let Document::Edited(snapshot) = document {
        let mut text = String::new();
        text.try_reserve_exact(snapshot.utf8_len() as usize)?;
        for chunk in snapshot.utf8_chunks() {
            if !keep_going() {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "已取消 Markdown 正文读取",
                ));
            }
            text.push_str(chunk);
        }
        Ok(text)
    } else {
        decode_range(document, 0..document.len(), false, keep_going)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EDIT_LIMIT_BYTES, TextEncoding};
    use std::{
        fs,
        io::{Seek, SeekFrom, Write},
        time::{Duration, Instant},
    };

    fn plain(text: String, _: Option<&Path>) -> io::Result<String> {
        Ok(text)
    }

    fn wait_for_source(cache: &mut MarkdownSource<String>, session: &Session, expected: &str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some((revision, text)) = cache.update(session, plain).unwrap()
                && revision == session.revision()
            {
                assert_eq!(text, expected);
                return;
            }
            assert!(Instant::now() < deadline, "等待读取 Markdown 版本超时");
            thread::yield_now();
        }
    }

    #[test]
    fn editing_undo_and_switching_sessions_only_publish_matching_snapshots() {
        let mut cache = MarkdownSource::default();
        let mut doc = Session::untitled(|| {}).unwrap();
        wait_for_source(&mut cache, &doc, "");
        let end = doc.replace(0..0, "# 标题").unwrap();
        let _ = cache.update(&doc, plain).unwrap();
        doc.replace(end..end, "\r\n最后一段").unwrap();
        wait_for_source(&mut cache, &doc, "# 标题\r\n最后一段");
        for _ in 0..3 {
            assert_eq!(
                cache.update(&doc, plain).unwrap().unwrap().1,
                "# 标题\r\n最后一段"
            );
            assert!(cache.pending.is_none());
        }
        doc.undo().unwrap();
        wait_for_source(&mut cache, &doc, "# 标题");
        doc.redo().unwrap();
        wait_for_source(&mut cache, &doc, "# 标题\r\n最后一段");

        let mut next = Session::untitled(|| {}).unwrap();
        next.replace(0..0, "另一份文档").unwrap();
        assert!(cache.update(&next, plain).unwrap().is_none());
        wait_for_source(&mut cache, &next, "另一份文档");
    }

    #[test]
    fn background_prepare_receives_the_file_path_and_recovers_on_the_next_revision() {
        fn prepare(text: String, path: Option<&Path>) -> io::Result<String> {
            assert_eq!(thread::current().name(), Some("vast-markdown-source"));
            let name = path.unwrap().file_name().unwrap().to_str().unwrap();
            if text.is_empty() {
                Err(io::Error::other("测试解析错误"))
            } else {
                Ok(format!("{name}: {text}"))
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("手册.md");
        fs::write(&path, []).unwrap();
        let mut session = Session::open(path, || {}).unwrap();
        let mut cache = MarkdownSource::default();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Err(message) = cache.update(&session, prepare) {
                assert_eq!(message, "测试解析错误");
                break;
            }
            assert!(Instant::now() < deadline, "应交付解析错误");
            thread::yield_now();
        }
        assert_eq!(cache.update(&session, prepare), Err("测试解析错误"));
        assert!(cache.pending.is_none());
        session.replace(0..0, "# 新版").unwrap();
        loop {
            if let Some((revision, text)) = cache.update(&session, prepare).unwrap() {
                assert_eq!(revision, session.revision());
                assert_eq!(text, "手册.md: # 新版");
                break;
            }
            assert!(Instant::now() < deadline, "新版本应重新解析");
            thread::yield_now();
        }
    }

    #[test]
    fn disk_source_decodes_all_encodings_at_block_edges_and_reports_file_changes() {
        for encoding in [
            TextEncoding::Utf8,
            TextEncoding::Utf16Le,
            TextEncoding::Utf16Be,
            TextEncoding::Gbk,
            TextEncoding::Gb18030,
        ] {
            let glyph = if encoding == TextEncoding::Gbk {
                "中"
            } else {
                "🌊"
            };
            let pad = "x".repeat(64 * 1024 / encoding.unit_bytes() - 1);
            let body = format!("{pad}{glyph}\r\n[链接]: /a");
            let mut encoded = Vec::new();
            encoding.try_encode_into(&body, &mut encoded).unwrap();
            let mut bytes = [encoding.bom(), &encoded].concat();
            // 残缺字节与只读源码视口采用相同的替换字符。
            bytes.push(0xff);
            let file = tempfile::NamedTempFile::new().unwrap();
            fs::write(file.path(), &bytes).unwrap();
            let doc = Document::open_with_encoding(file.path(), Some(encoding)).unwrap();
            assert_eq!(read_source(&doc, || true).unwrap(), format!("{body}�"));
            let mut blocks = 0;
            let error = read_source(&doc, || {
                blocks += 1;
                blocks < 2
            })
            .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::Interrupted);
            fs::write(file.path(), []).unwrap();
            assert!(read_source(&doc, || true).is_err());
        }
    }

    #[test]
    fn disk_source_reaches_references_past_the_editing_limit() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(b"See [last].\n").unwrap();
        file.seek(SeekFrom::Start(EDIT_LIMIT_BYTES)).unwrap();
        file.write_all(b"\n[last]: /end\n").unwrap();
        let doc = Document::open_with_encoding(file.path(), Some(TextEncoding::Utf8)).unwrap();
        let text = read_source(&doc, || true).unwrap();
        assert!(text.starts_with("See [last].\n"));
        assert_eq!(&text[EDIT_LIMIT_BYTES as usize..], "\n[last]: /end\n");
    }
}
