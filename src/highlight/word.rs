//! 关键字长度有限，检查点只需记住能命中规则的前缀。

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WordPrefix<const LIMIT: usize> {
    prefix: [u8; LIMIT],
    len: usize,
}

impl<const LIMIT: usize> Default for WordPrefix<LIMIT> {
    fn default() -> Self {
        Self {
            prefix: [0; LIMIT],
            len: 0,
        }
    }
}

impl<const LIMIT: usize> WordPrefix<LIMIT> {
    /// 追加同一标识符的片段；超过上限后无需保存任何后续字节。
    pub(super) fn extend(&mut self, bytes: &[u8]) {
        if self.len <= LIMIT {
            let count = bytes.len().min(LIMIT - self.len);
            self.prefix[self.len..self.len + count].copy_from_slice(&bytes[..count]);
            self.len = (self.len + bytes.len()).min(LIMIT + 1);
        }
    }

    /// 返回完整拼写，过长的普通标识符返回空选项。
    pub(super) fn as_bytes(&self) -> Option<&[u8]> {
        self.prefix.get(..self.len)
    }
}
