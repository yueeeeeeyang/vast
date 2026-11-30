//! 编辑快照按打开时的端序读写。原编码字节长度与内存 UTF-8 长度可分别计算。
use super::TextEncoding;
use std::{borrow::Cow, io};

impl TextEncoding {
    /// 返回本编码的文件头，是否写入由快照的 BOM 策略决定。
    pub(crate) fn bom(self) -> &'static [u8] {
        match self {
            Self::Utf8 => b"\xef\xbb\xbf",
            Self::Utf16Le => b"\xff\xfe",
            Self::Utf16Be => b"\xfe\xff",
            Self::Gbk | Self::Gb18030 => &[],
        }
    }

    /// 计算按当前编码写入的正文字节数。无法无损表示时报告有问题的字符。
    pub fn try_encoded_len(self, text: &str) -> io::Result<u64> {
        Ok(match self {
            Self::Utf8 => text.len() as u64,
            Self::Utf16Le | Self::Utf16Be => text.encode_utf16().count() as u64 * 2,
            Self::Gbk | Self::Gb18030 if text.is_ascii() => text.len() as u64,
            Self::Gbk | Self::Gb18030 => {
                let mut scratch = [0; 4];
                let mut length = 0;
                for scalar in text.chars() {
                    length += self.gb_encode_scalar(scalar, &mut scratch)? as u64;
                }
                length
            }
        })
    }

    /// 将 UTF-8 文本严格编码到可复用缓冲。错误时清空缓冲，禁止发布部分编码的文本。
    pub(crate) fn try_encode_into(self, text: &str, bytes: &mut Vec<u8>) -> io::Result<()> {
        bytes.clear();
        match self {
            Self::Utf8 => bytes.extend_from_slice(text.as_bytes()),
            Self::Utf16Le => bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes)),
            Self::Utf16Be => bytes.extend(text.encode_utf16().flat_map(u16::to_be_bytes)),
            Self::Gbk | Self::Gb18030 if text.is_ascii() => {
                bytes.extend_from_slice(text.as_bytes())
            }
            Self::Gbk | Self::Gb18030 => {
                let mut scratch = [0; 4];
                for scalar in text.chars() {
                    match self.gb_encode_scalar(scalar, &mut scratch) {
                        Ok(length) => bytes.extend_from_slice(&scratch[..length]),
                        Err(error) => {
                            bytes.clear();
                            return Err(error);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// 严格解码完整的字符区间。残缺的码元和孤立代理项均返回原始字节位置。
    pub(crate) fn decode_strict(self, bytes: &[u8]) -> io::Result<Cow<'_, str>> {
        self.decode_strict_at(bytes, 0)
    }

    /// 分块转码失败时以整份文档的字节坐标报告首个错误。
    pub(crate) fn decode_strict_at(self, bytes: &[u8], start: u64) -> io::Result<Cow<'_, str>> {
        let invalid = |offset: usize| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "Invalid {} at document byte {}",
                    self.name(),
                    start + offset as u64
                ),
            )
        };
        if self == Self::Utf8 {
            return std::str::from_utf8(bytes)
                .map(Cow::Borrowed)
                .map_err(|error| invalid(error.valid_up_to()));
        }
        if self.is_gb() && bytes.is_ascii() {
            return Ok(Cow::Borrowed(
                std::str::from_utf8(bytes).expect("ASCII 为合法 UTF-8"),
            ));
        }
        let mut text = String::with_capacity(bytes.len() / self.unit_bytes());
        let mut offset = 0;
        for unit in self.units(bytes) {
            if unit.invalid {
                return Err(invalid(offset));
            }
            text.push(unit.glyph);
            offset += unit.bytes;
        }
        Ok(Cow::Owned(text))
    }

    /// 只读显示非法输入时保留替换字符；可编辑内容始终经过严格解码。
    pub(crate) fn decode_lossy(self, bytes: &[u8]) -> Cow<'_, str> {
        if self == Self::Utf8 || (self.is_gb() && bytes.is_ascii()) {
            return String::from_utf8_lossy(bytes);
        }
        let mut text = String::with_capacity(bytes.len() / self.unit_bytes());
        text.extend(self.units(bytes).map(|unit| unit.glyph));
        Cow::Owned(text)
    }
}
