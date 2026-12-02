//! 关键字长度有限，检查点只需记住能命中规则的前缀。

/// Python 和 Rust 高亮按字节续扫，非 ASCII 字符的全部 UTF-8 字节都留在词元内。
pub(super) fn is_identifier_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || !byte.is_ascii()
}

/// 返回当前分块中属于标识符的连续前缀长度，续段允许以数字开始。
pub(super) fn word_len(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .take_while(|&&b| is_identifier_start(b) || b.is_ascii_digit())
        .count()
}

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

#[cfg(test)]
mod tests {
    use super::super::{SyntaxKind, SyntaxLanguage, tests::assert_chunk_colors};

    #[test]
    fn only_java_keeps_dollar_inside_an_identifier_across_chunks() {
        let keyword = Some(SyntaxKind::Keyword);
        for language in [SyntaxLanguage::Python, SyntaxLanguage::Rust] {
            assert_chunk_colors(
                language,
                &[
                    ("if9 _if if中 $", None),
                    ("if", keyword),
                    (" ", None),
                    ("if", keyword),
                ],
            );
        }
        assert_chunk_colors(
            SyntaxLanguage::Java,
            &[("if9 _if if中 $if ", None), ("if", keyword)],
        );
    }
}
