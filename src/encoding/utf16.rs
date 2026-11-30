//! UTF-16 在偶数字节处读取码元。非法代理和末尾单字节各占一个替换字形。
use super::{TextEncoding, Unit};

impl TextEncoding {
    fn code_unit(self, bytes: &[u8]) -> Option<u16> {
        let pair = bytes.first_chunk::<2>()?;
        Some(match self {
            Self::Utf16Le => u16::from_le_bytes(*pair),
            Self::Utf16Be => u16::from_be_bytes(*pair),
            _ => unreachable!("只有 UTF-16 使用双字节码元"),
        })
    }

    pub(super) fn utf16_unit(self, bytes: &[u8]) -> Unit {
        let invalid = |bytes| Unit {
            glyph: char::REPLACEMENT_CHARACTER,
            bytes,
            invalid: true,
        };
        let Some(first) = self.code_unit(bytes) else {
            return invalid(1);
        };
        if let Some(glyph) = char::from_u32(u32::from(first)) {
            return Unit {
                glyph,
                bytes: 2,
                invalid: false,
            };
        }
        if (0xd800..=0xdbff).contains(&first)
            && let Some(low @ 0xdc00..=0xdfff) = self.code_unit(&bytes[2..])
        {
            let scalar = 0x10000 + (u32::from(first - 0xd800) << 10) + u32::from(low - 0xdc00);
            return Unit {
                glyph: char::from_u32(scalar).expect("已验证代理对"),
                bytes: 4,
                invalid: false,
            };
        }
        invalid(2)
    }

    /// 在无代理的普通文本中只需检查高字节；遇到代理才解码相邻的一对。
    pub(super) fn valid_utf16(self, bytes: &[u8]) -> bool {
        if !bytes.len().is_multiple_of(2) {
            return false;
        }
        let high = usize::from(self == Self::Utf16Le);
        let mut pairs = bytes.as_chunks::<2>().0.iter();
        while let Some(pair) = pairs.find(|pair| pair[high] & 0xf8 == 0xd8) {
            if pair[high] >= 0xdc || !pairs.next().is_some_and(|low| low[high] & 0xfc == 0xdc) {
                return false;
            }
        }
        true
    }

    pub(super) fn utf16_start(self, bytes: &[u8], at: usize) -> usize {
        if at >= bytes.len() {
            return at;
        }
        let even = at / 2 * 2;
        if even >= 2
            && matches!(self.code_unit(&bytes[even..]), Some(0xdc00..=0xdfff))
            && matches!(self.code_unit(&bytes[even - 2..]), Some(0xd800..=0xdbff))
        {
            even - 2
        } else {
            even
        }
    }
}
