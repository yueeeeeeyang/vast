//! 小文件的编辑事务、保存基线及快照发布。导航和搜索始终读取已发布的版本。
use super::{Mailbox, Navigation, Request, Session};
use crate::{
    FileFormat,
    document::Document,
    edit::{EDIT_LIMIT_BYTES, EditHistory, EditSnapshot},
    position::DocumentOffset,
    storage::Source,
};
use std::{
    io,
    ops::Range,
    sync::{Arc, atomic::Ordering},
};

impl Session {
    /// 返回当前版本的编码和换行格式。文件头尚未打开或会话读取失败时返回空值。
    pub fn file_format(&self) -> Option<FileFormat> {
        if self.shared.failure.get().is_some() {
            return None;
        }
        if let Ok(snapshot) = self.current_text() {
            return Some(snapshot.file_format());
        }
        let Document::Source { body_start, .. } = self.current_document()?.as_ref() else {
            return None;
        };
        Some(self.shared.index.file_format(body_start.0 != 0))
    }

    fn current_text(&self) -> io::Result<&EditSnapshot> {
        if let Some(history) = &self.history {
            return Ok(&history.current);
        }
        let metrics = self
            .shared
            .document_metrics
            .get()
            .ok_or_else(Self::not_ready)?;
        metrics
            .editable
            .as_ref()
            .map_err(|&reason| io::Error::new(io::ErrorKind::PermissionDenied, reason))
    }

    /// 文件权限、物理大小和 UTF-8 校验都通过后才允许输入。
    pub fn is_editable(&self) -> bool {
        self.shared.failure.get().is_none() && self.current_text().is_ok()
    }

    /// 给标题或工具提示使用，打开过程中还没有只读判定。
    pub fn read_only_reason(&self) -> Option<&'static str> {
        self.shared
            .document_metrics
            .get()?
            .editable
            .as_ref()
            .err()
            .copied()
    }

    /// 撤销可回到已保存版本，重做可重新到达它。
    pub fn is_dirty(&self) -> bool {
        self.saved_revision != Some(self.revision())
    }

    /// 返回当前文档版本，初次打开的版本编号为零。
    pub fn revision(&self) -> u64 {
        self.history
            .as_ref()
            .map_or(0, |history| history.current.revision())
    }

    /// 复制固定版本的树根，后台保存可独立于后续导航和编辑。
    pub fn edit_snapshot(&self) -> io::Result<EditSnapshot> {
        Ok(self.current_text()?.clone())
    }

    /// 保存前对照最近一次替换后的磁盘身份，首次保存对照打开时的文件。
    pub(crate) fn save_source(&self) -> io::Result<Arc<Source>> {
        self.saved_source
            .clone()
            .or_else(|| {
                self.shared
                    .document_metrics
                    .get()
                    .map(|metrics| metrics.source.clone())
            })
            .ok_or_else(Self::not_ready)
    }

    /// 原子替换后切换冲突检测基线。目录同步失败时，保留需要再次确认保存的状态。
    pub(crate) fn mark_saved(&mut self, revision: Option<u64>, source: Arc<Source>) {
        self.saved_source = Some(source);
        self.saved_revision = revision;
    }

    /// 返回当前快照的逻辑字节区间。只读文件在取数期间变更时返回错误。
    pub fn read_bytes(&self, range: Range<u64>) -> io::Result<Vec<u8>> {
        let document = self.current_document().ok_or_else(Self::not_ready)?;
        if range.start > range.end
            || range.end > document.len()
            || range.end - range.start > EDIT_LIMIT_BYTES
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "The requested range is outside the document or exceeds 64 MiB",
            ));
        }
        let mut bytes = vec![0; (range.end - range.start) as usize];
        if let Ok(text) = self.current_text() {
            text.read_exact(range.start, &mut bytes)?;
        } else {
            document.validate()?;
            document.read_exact(DocumentOffset(range.start), &mut bytes)?;
            document.validate()?;
        }
        Ok(bytes)
    }

    /// 按字节取选区原文，不完整的 UTF-8 边界返回错误。
    pub fn read_text(&self, range: Range<u64>) -> io::Result<String> {
        String::from_utf8(self.read_bytes(range)?).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "The selection contains invalid UTF-8",
            )
        })
    }

    /// 可编辑快照通过文本树的行摘要定位；只读文件未索引的范围返回空值。
    pub fn line_start(&self, line: u64) -> io::Result<Option<u64>> {
        if let Ok(text) = self.current_text() {
            return text.line_start(line).map(Some);
        }
        self.shared
            .index
            .locate(self.current_document().ok_or_else(Self::not_ready)?, line)
    }

    /// 返回指定字节所在的一基行号，对 CRLF 的两个字节采用同一行尾语义。
    pub fn line_number(&self, offset: u64) -> io::Result<Option<u64>> {
        if let Ok(text) = self.current_text() {
            return text.line_number(offset).map(Some);
        }
        self.shared.index.line_number_at(
            self.current_document().ok_or_else(Self::not_ready)?,
            offset,
            None,
        )
    }

    /// 发布编辑后按最新视口尺寸加载新快照；旧查询和旧视口不能覆盖新版本。
    fn publish_edit(&mut self, mailbox: &mut Mailbox) {
        let document = Arc::new(Document::Edited(
            self.history
                .as_ref()
                .expect("已建立编辑历史")
                .current
                .clone(),
        ));
        self.shared.editing.store(true, Ordering::Release);
        self.search.cancel();
        self.drag_preview = None;
        if let Some(previous) = self.view.take() {
            self.edit_anchor = previous.anchor;
        }
        self.edit_anchor = self.edit_anchor.min(document.len());
        self.edited_document = Some(document.clone());
        self.loading = true;
        self.error = None;
        self.serial += 1;
        let (rows, columns) = self.dimensions;
        let mut request = Request::new(self.serial, rows, columns);
        request.push(Navigation::ScrollToByte(self.edit_anchor));
        mailbox.reply = None;
        mailbox.resolved_line = None;
        mailbox.edited_document = Some(document);
        mailbox.request = Some(request);
        self.shared.changed.notify_one();
    }

    /// 将字节选区原子替换成 UTF-8 文本，返回插入后光标。失败时保留原文和历史。
    pub fn replace(&mut self, range: Range<u64>, text: &str) -> io::Result<u64> {
        // 首次发布与磁盘读取失败共用邮箱锁，避免旧任务在切换后关闭已经可编辑的会话。
        let shared = self.shared.clone();
        let mut mailbox = shared.mailbox.lock().expect("请求邮箱已损坏");
        if let Some(message) = self.shared.failure.get() {
            return Err(io::Error::other(message.clone()));
        }
        if self.edited_document.is_none() {
            let snapshot = self.edit_snapshot()?;
            self.save_source()?.validate()?;
            if self.history.is_none() {
                self.history = Some(EditHistory::new(snapshot));
            }
        }
        let revision = self.revision();
        let caret = self
            .history
            .as_mut()
            .expect("编辑前已取得文本快照")
            .replace(range, text)?;
        if self.revision() != revision {
            self.publish_edit(&mut mailbox);
        }
        Ok(caret)
    }

    /// 恢复上一个版本和操作前位置；没有可撤销步骤时返回空值。
    pub fn undo(&mut self) -> io::Result<Option<u64>> {
        self.current_text()?;
        let caret = self.history.as_mut().and_then(EditHistory::undo);
        if caret.is_some() {
            let shared = self.shared.clone();
            self.publish_edit(&mut shared.mailbox.lock().expect("请求邮箱已损坏"));
        }
        Ok(caret)
    }

    /// 重做下一个版本和操作后位置；开始新分支后不能重放旧分支。
    pub fn redo(&mut self) -> io::Result<Option<u64>> {
        self.current_text()?;
        let caret = self.history.as_mut().and_then(EditHistory::redo);
        if caret.is_some() {
            let shared = self.shared.clone();
            self.publish_edit(&mut shared.mailbox.lock().expect("请求邮箱已损坏"));
        }
        Ok(caret)
    }
}
