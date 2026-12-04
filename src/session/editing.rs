//! 小文件的编辑事务、保存基线及快照发布。导航和搜索始终读取已发布的版本。
use super::{EditFrame, Mailbox, Navigation, Request, Session};
use crate::{
    FileFormat,
    document::{Document, PageCache, SCALAR_LOOKAHEAD},
    edit::{EditHistory, EditSnapshot},
    highlight::SyntaxLanguage,
    position::DocumentOffset,
    storage::Source,
    viewport::{Row, WrappedLayout},
};
use std::{
    io,
    ops::Range,
    sync::{Arc, atomic::Ordering},
};

const COPY_BLOCK: usize = 64 * 1024;
// 单次复制按源字节计量，磁盘只读快照和可编辑快照使用相同预算。
const COPY_LIMIT_BYTES: u64 = 64 * 1024 * 1024;

pub(super) fn validate_range(range: &Range<u64>, len: u64) -> io::Result<()> {
    if range.start > range.end || range.end > len {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "所选范围超出文档边界",
        ));
    }
    if range.end - range.start > COPY_LIMIT_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "单次复制的原文最多为 {} MiB，请缩短选区。",
                COPY_LIMIT_BYTES / (1024 * 1024)
            ),
        ));
    }
    Ok(())
}

/// 在同一快照上核对边界、按块解码并最终校验源文件。巨行的边界补扫与正文读取都可取消。
pub(super) fn selected_text(
    document: &Document,
    range: Range<u64>,
    strict: bool,
    keep_going: impl FnMut() -> bool,
) -> io::Result<String> {
    validate_range(&range, document.len())?;
    decode_range(document, range, strict, keep_going)
}

/// 从同一快照按完整标量分块解码。调用者分别验证选区或预览页的范围。
pub(super) fn decode_range(
    document: &Document,
    range: Range<u64>,
    strict: bool,
    mut keep_going: impl FnMut() -> bool,
) -> io::Result<String> {
    let encoding = document.encoding();
    if !range.is_empty() && !range.start.is_multiple_of(encoding.unit_bytes() as u64) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The selection begins inside an encoded unit",
        ));
    }
    document.validate()?;
    if encoding.is_gb() && !range.is_empty() {
        for edge in [range.start, range.end] {
            if document.scalar_start_cancellable(edge, &mut keep_going)? != edge {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "The selection would split an encoded character",
                ));
            }
        }
    }
    let mut at = range.start;
    let length = usize::try_from(range.end - at)
        .map_err(|_| io::Error::other("文档文本超出本机可寻址的内存范围"))?;
    // 最长标量占四字节。跨块时利用后继字节把切点退回完整标量的起点。
    let mut bytes = vec![0; length.min(COPY_BLOCK + SCALAR_LOOKAHEAD)];
    let mut result = String::new();
    result.try_reserve(length.min(COPY_BLOCK))?;
    while at < range.end {
        if !keep_going() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "已取消文本读取"));
        }
        let end = document.read_scalar_block(at..range.end, COPY_BLOCK, &mut bytes)?;
        let block = &bytes[..end];
        let decoded = if strict {
            encoding.decode_strict_at(block, at)?
        } else {
            encoding.decode_lossy(block)
        };
        result.try_reserve(decoded.len())?;
        result.push_str(&decoded);
        at += end as u64;
    }
    document.validate()?;
    Ok(result)
}

impl Session {
    /// 返回当前版本的编码和换行格式。文件头尚未打开或会话读取失败时返回空值。
    pub fn file_format(&self) -> Option<FileFormat> {
        if self.shared.failure.get().is_some() {
            return None;
        }
        if let Ok(snapshot) = self.current_text() {
            return Some(snapshot.file_format());
        }
        let document = self.current_document()?;
        let Document::Source { body_start, .. } = document.as_ref() else {
            return None;
        };
        Some(
            self.shared
                .index
                .file_format(document.encoding(), body_start.0 != 0),
        )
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

    /// 文件权限、物理大小和原编码校验都通过后才允许输入。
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

    /// 文件被移到回收站后，将尚未保存的编辑保留为未命名草稿。返回是否解除了路径绑定。
    /// 调用前应先领取在途保存结果，避免旧任务把草稿重新绑定到原路径。
    pub fn detach_unsaved_file(&mut self) -> bool {
        if !self.is_dirty() || self.path.is_none() {
            return false;
        }
        // 保留快照和撤销栈。即使撤销回原文件的最后一次保存，磁盘上也没有这个草稿。
        self.path = None;
        self.saved_source = None;
        self.saved_revision = None;
        self.set_detected_language(None);
        true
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

    /// 从当前编辑快照按窗口宽度定位光标及相邻视觉行，供光标越过已绘制区域时使用。
    pub fn wrapped_caret_rows(&self, byte: u64) -> io::Result<Vec<Row>> {
        let document = Arc::new(Document::Edited(self.edit_snapshot()?));
        let mut cache = PageCache::new(document);
        let view =
            WrappedLayout::default().load(&mut cache, byte, -1, 3, self.dimensions.1, false)?;
        Ok(view.rows)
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
    pub(crate) fn mark_saved(
        &mut self,
        revision: Option<u64>,
        source: Arc<Source>,
        target_language: Option<SyntaxLanguage>,
    ) -> io::Result<()> {
        if self.path.as_deref() != Some(source.path()) {
            let path = source.path().to_owned();
            if self.edited_document.is_none() {
                if self.is_editable() {
                    // 首次编辑前视口仍依赖原路径，切到已验证的文本快照才能独立浏览新文件。
                    let shared = self.shared.clone();
                    let mut mailbox = shared.mailbox.lock().expect("请求邮箱已损坏");
                    if shared.failure.get().is_some() {
                        drop(mailbox);
                        return self.reopen_saved_copy(source);
                    }
                    self.history = Some(EditHistory::new(self.edit_snapshot()?));
                    self.publish_edit(&mut mailbox, 0);
                } else {
                    return self.reopen_saved_copy(source);
                }
            }
            self.path = Some(path);
            self.set_detected_language(target_language);
        }
        self.saved_source = Some(source);
        self.saved_revision = revision;
        Ok(())
    }

    /// 只读视口和行索引均持有旧文件。用新句柄重建并沿用当前编码、首行和横向滚动位置。
    fn reopen_saved_copy(&mut self, source: Arc<Source>) -> io::Result<()> {
        let encoding = self
            .current_document()
            .ok_or_else(Self::not_ready)?
            .encoding();
        let mut reopened = Self::start(
            Some(source.path().to_owned()),
            Some(encoding),
            Some(source),
            self.shared.notify.clone(),
        )?;
        reopened.copy_highlight_settings(self);
        reopened.word_wrap = self.word_wrap;
        let (rows, columns) = self.dimensions;
        let anchor = self.view.as_ref().map_or(0, |view| view.anchor);
        reopened.navigate(Navigation::ScrollToByte(anchor), rows, columns);
        reopened.vertical_scroll_target = None;
        if let Some(view) = &self.view
            && view.horizontal_offset != 0
            && !self.word_wrap
        {
            reopened.navigate(
                Navigation::HorizontalTo(view.horizontal_offset),
                rows,
                columns,
            );
        }
        *self = reopened;
        Ok(())
    }

    /// 返回当前快照的逻辑字节区间。只读文件在取数期间变更时返回错误。
    pub fn read_bytes(&self, range: Range<u64>) -> io::Result<Vec<u8>> {
        let document = self.current_document().ok_or_else(Self::not_ready)?;
        validate_range(&range, document.len())?;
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

    /// 首次编辑前优先取已验证的内存快照，避免使用已被外部修改的磁盘字节。
    pub(crate) fn selection_document(&self) -> io::Result<Arc<Document>> {
        let document = self.current_document().ok_or_else(Self::not_ready)?;
        if matches!(document.as_ref(), Document::Source { .. }) && self.is_editable() {
            return Ok(Arc::new(Document::Edited(self.edit_snapshot()?)));
        }
        Ok(document.clone())
    }

    /// 按当前编码严格读取选区原文，残缺标量和无效编码返回错误。
    pub fn read_text(&self, range: Range<u64>) -> io::Result<String> {
        selected_text(self.selection_document()?.as_ref(), range, true, || true)
    }

    /// 同步读取显示文本。桌面端复制可能需要远端字符边界的只读文件时使用异步入口。
    pub fn read_display_text(&self, range: Range<u64>) -> io::Result<String> {
        selected_text(self.selection_document()?.as_ref(), range, false, || true)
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
    fn publish_edit(&mut self, mailbox: &mut Mailbox, edit_start: u64) {
        let document = Arc::new(Document::Edited(
            self.history
                .as_ref()
                .expect("已建立编辑历史")
                .current
                .clone(),
        ));
        self.shared.editing.store(true, Ordering::Release);
        self.search.cancel();
        self.serial += 1;
        if let Some(previous) = self.view.take() {
            self.edit_anchor = previous.anchor;
            self.edit_frame = Some(EditFrame {
                previous,
                colors: self.highlight_spans(),
                serial: self.serial,
                pending: None,
            });
        } else if let Some(frame) = &mut self.edit_frame {
            // 连续输入时保留实际显示过的正文，未完成配色的中间版本不参与下一帧。
            frame.serial = self.serial;
            frame.pending = None;
        }
        if let Some(highlight) = &mut self.highlight {
            let unchanged_lines_end = self
                .edit_frame
                .as_ref()
                .and_then(|frame| {
                    frame
                        .previous
                        .rows
                        .iter()
                        .find_map(|row| row.known_line_at(edit_start))
                })
                .map_or(0, |line| line.start);
            highlight.invalidate(edit_start, unchanged_lines_end);
        }
        self.drag_preview = None;
        self.vertical_scroll_target = None;
        self.edit_anchor = self.edit_anchor.min(document.len());
        self.edited_document = Some(document.clone());
        self.loading = true;
        self.error = None;
        let (rows, columns) = self.dimensions;
        let mut request = Request::new(self.serial, rows, columns, self.word_wrap);
        request.push(Navigation::ScrollToByte(self.edit_anchor));
        mailbox.reply = None;
        mailbox.resolved_line = None;
        mailbox.edited_document = Some(document);
        mailbox.request = Some(request);
        self.shared.changed.notify_one();
    }

    /// 将字节选区原子替换成 UTF-8 文本，返回插入后光标。失败时保留原文和历史。
    pub fn replace(&mut self, range: Range<u64>, text: &str) -> io::Result<u64> {
        let end = range.end;
        self.replace_ranges([Ok((range, text))], end, end)
            .map(|(_, head)| head)
    }

    /// 在当前版本一次提交按旧字节升序、不重叠的替换，返回保持方向的新选区端点。
    /// 非空选区起点贴在插入文字左侧，其他端点随正文右移；区间无效、编码失败或超限时保留原版本和历史。
    pub(crate) fn replace_ranges<'a>(
        &mut self,
        edits: impl IntoIterator<Item = io::Result<(Range<u64>, &'a str)>>,
        anchor: u64,
        head: u64,
    ) -> io::Result<(u64, u64)> {
        if let Some(message) = self.shared.failure.get() {
            return Err(message.as_io_error());
        }
        let edit = self.current_text()?.prepare_ranges(edits, anchor, head)?;
        let positions = edit.positions;
        // 多行扫描和构建新树根不占用邮箱，发布前再与磁盘读取线程串行确认首个可编辑版本。
        let shared = self.shared.clone();
        let mut mailbox = shared.mailbox.lock().expect("请求邮箱已损坏");
        if let Some(message) = self.shared.failure.get() {
            return Err(message.as_io_error());
        }
        if self.edited_document.is_none() {
            self.save_source()?.validate()?;
        }
        if self.history.is_none() {
            self.history = Some(EditHistory::new(self.edit_snapshot()?));
        }
        let history = self.history.as_mut().expect("已建立编辑历史");
        if let Some(edit_start) = edit.commit(history) {
            self.publish_edit(&mut mailbox, edit_start);
        }
        Ok(positions)
    }

    /// 恢复上一个版本和操作前位置；没有可撤销步骤时返回空值。
    pub fn undo(&mut self) -> io::Result<Option<u64>> {
        self.current_text()?;
        let Some(change) = self.history.as_mut().and_then(EditHistory::undo) else {
            return Ok(None);
        };
        let shared = self.shared.clone();
        self.publish_edit(
            &mut shared.mailbox.lock().expect("请求邮箱已损坏"),
            change.start,
        );
        Ok(Some(change.end))
    }

    /// 重做下一个版本和操作后位置；开始新分支后不能重放旧分支。
    pub fn redo(&mut self) -> io::Result<Option<u64>> {
        self.current_text()?;
        let Some(change) = self.history.as_mut().and_then(EditHistory::redo) else {
            return Ok(None);
        };
        let shared = self.shared.clone();
        self.publish_edit(
            &mut shared.mailbox.lock().expect("请求邮箱已损坏"),
            change.start,
        );
        Ok(Some(change.end))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TextEncoding;
    use std::io::{Seek, SeekFrom, Write};

    #[test]
    fn copying_checks_the_source_range_and_its_budget_before_allocating() {
        let end = u64::MAX;
        let start = end - COPY_LIMIT_BYTES;
        validate_range(&(start..end), end).unwrap();
        validate_range(&(end..end), end).unwrap();
        for (range, length) in [
            (start - 1..end, end),
            (start..end, end - 1),
            (end..start, end),
        ] {
            assert_eq!(
                validate_range(&range, length).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
    }

    #[test]
    fn copy_checks_exact_gb_edges_and_cancels_an_ambiguous_lookup_between_blocks() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        crate::test_support::mark_sparse(file.as_file());
        let far = 100_u64 << 30;
        file.write_all(b"\x81\x40\n").unwrap();
        file.seek(SeekFrom::Start(far - 2 * 1024 * 1024)).unwrap();
        file.write_all(&vec![0xc4; 2 * 1024 * 1024 + 128]).unwrap();
        let doc = Document::open_with_encoding(file.path(), Some(TextEncoding::Gb18030)).unwrap();
        let mut blocks = 0;
        let error = selected_text(&doc, far..far + 2, false, || {
            blocks += 1;
            blocks <= 2
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert_eq!(blocks, 3);
        assert_eq!(
            selected_text(&doc, 1..2, false, || true)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(selected_text(&doc, 0..2, false, || true).unwrap(), "丂");
    }

    #[test]
    fn copy_joins_a_four_byte_character_across_read_blocks_and_keeps_invalid_tail() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let mut body = vec![b'x'; COPY_BLOCK - 1];
        body.extend_from_slice(b"\x94\x39\xb0\x38\xa2\xe3\xff");
        std::fs::write(file.path(), &body).unwrap();
        let doc = Document::open_with_encoding(file.path(), Some(TextEncoding::Gb18030)).unwrap();
        let copied = selected_text(&doc, 0..doc.len(), false, || true).unwrap();
        assert_eq!(copied, format!("{}🌊€�", "x".repeat(COPY_BLOCK - 1)));
        assert!(selected_text(&doc, 0..doc.len(), true, || true).is_err());
    }
}
