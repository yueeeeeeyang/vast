//! 正则与字素分段共享有限的转码窗口。每个 UTF-8 字节只记录相对源位置，远跳无需累计前缀长度。
use super::TextEncoding;

#[derive(Default)]
pub(crate) struct ChunkMap(Vec<u32>);

impl ChunkMap {
    /// 从已知原文边界转换至 UTF-8。非法序列由调用方按匹配或分段语义选定一个标记。
    pub(crate) fn decode(
        &mut self,
        encoding: TextEncoding,
        source: &[u8],
        utf8: &mut Vec<u8>,
        invalid_marker: u8,
    ) {
        utf8.clear();
        self.0.clear();
        let mut i = 0;
        let mut scalar = [0; 4];
        while i < source.len() {
            if encoding.is_gb() && source[i].is_ascii() {
                let tail = &source[i..];
                let prefix = tail
                    .as_chunks::<32>()
                    .0
                    .iter()
                    .take_while(|group| group.is_ascii())
                    .count()
                    * 32;
                let rest = &tail[prefix..];
                let run = prefix
                    + rest
                        .iter()
                        .position(|b| !b.is_ascii())
                        .unwrap_or(rest.len());
                let end = i + run;
                utf8.extend_from_slice(&source[i..end]);
                self.0.extend(i as u32..end as u32);
                i = end;
                continue;
            }
            let unit = encoding.first_unit(&source[i..]);
            if unit.invalid {
                utf8.push(invalid_marker);
            } else {
                utf8.extend_from_slice(unit.glyph.encode_utf8(&mut scalar).as_bytes());
            }
            self.0.resize(utf8.len(), i as u32);
            i += unit.bytes;
        }
        self.0.push(i as u32);
    }

    /// 源字节位于标量内部时，取该标量后的 UTF-8 边界；末尾哨兵对应文档块末尾。
    pub(crate) fn ceil(&self, source: usize) -> usize {
        self.0.partition_point(|&at| (at as usize) < source)
    }

    /// 返回包含源字节的标量起点，供有重叠的相邻窗口复用。
    pub(crate) fn floor_source(&self, at: usize) -> usize {
        let end = self.0.partition_point(|&offset| (offset as usize) <= at);
        self.0[end - 1] as usize
    }

    /// 将 UTF-8 字节映回所在标量的原始字节起点。
    #[inline]
    pub(crate) fn source(&self, local: usize) -> usize {
        self.0[local] as usize
    }
}
