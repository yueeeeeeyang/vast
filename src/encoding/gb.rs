//! GBK 使用 Windows 常见的单、双字节形式，GB18030 另外识别四字节范围。
//! 字符映射取自 encoding_rs 的 WHATWG GB18030-2022 表，原字节宽度始终独立保留。
use super::{TextEncoding, Unit, display_columns_at};
use encoding_rs::{DecoderResult, EncoderResult, GB18030, GBK};
use memchr::memrchr3;
use std::{io, sync::LazyLock};

const TRAILS: usize = 190;

/// 双字节在检索和排版中使用同一只读表。借助依赖库一次解码完整索引，避免每个汉字创建解码器。
static DOUBLE_BYTES: LazyLock<Box<[u16]>> = LazyLock::new(|| {
    let mut input = Vec::with_capacity(126 * TRAILS * 2);
    for lead in 0x81..=0xfe {
        for trail in (0x40..=0x7e).chain(0x80..=0xfe) {
            input.extend([lead, trail]);
        }
    }
    decode_bmp_table(&input, 126 * TRAILS)
});

/// 此处遍历的双字节表及有效四字节 BMP 指针区间，每组都映射为一个 BMP 码位。
fn decode_bmp_table(input: &[u8], count: usize) -> Box<[u16]> {
    // 解码器为可能的代理对预留两格输出。
    let mut table = vec![0; count + 1];
    let (result, consumed, written) = GB18030
        .new_decoder_without_bom_handling()
        .decode_to_utf16_without_replacement(input, &mut table, true);
    assert_eq!(
        (result, consumed, written),
        (DecoderResult::InputEmpty, input.len(), count),
        "GB 映射表内的序列应完整解码到 BMP"
    );
    table.truncate(written);
    table.into_boxed_slice()
}

/// 搜索字面量可在原始字节中筛选唯一拼法。新旧映射重叠的字符须走解码匹配。
type BmpBits = [u64; 1024];
static ALIASES: LazyLock<(BmpBits, BmpBits)> = LazyLock::new(|| {
    fn record(seen: &mut BmpBits, aliases: &mut BmpBits, scalar: u16) {
        let slot = usize::from(scalar) / 64;
        let bit = 1u64 << (scalar % 64);
        aliases[slot] |= seen[slot] & bit;
        seen[slot] |= bit;
    }

    let mut seen = [0; 1024];
    let mut gbk = [0; 1024];
    record(&mut seen, &mut gbk, '€' as u16);
    for &scalar in DOUBLE_BYTES.iter() {
        record(&mut seen, &mut gbk, scalar)
    }
    // WHATWG 的四字节指针 0..=39419 映射至 BMP，189000 起一一对应补充平面。
    const BMP_POINTERS: usize = 39420;
    let mut input = Vec::with_capacity(BMP_POINTERS * 4);
    for pointer in 0..BMP_POINTERS {
        input.extend([
            (pointer / 12600) as u8 + 0x81,
            (pointer / 1260 % 10) as u8 + 0x30,
            (pointer / 10 % 126) as u8 + 0x81,
            (pointer % 10) as u8 + 0x30,
        ]);
    }
    let mut gb18030 = gbk;
    for &scalar in decode_bmp_table(&input, BMP_POINTERS).iter() {
        record(&mut seen, &mut gb18030, scalar)
    }
    (gbk, gb18030)
});

impl TextEncoding {
    /// 对可表示的字符检查是否只有一种有效字节拼法，供原字节查找确定必要条件。
    pub(crate) fn gb_unique_scalar(self, scalar: char) -> bool {
        let point = scalar as usize;
        if point <= 0x7f || point >= 0x10000 {
            return true;
        }
        let aliases = if self == Self::Gbk {
            &ALIASES.0
        } else {
            &ALIASES.1
        };
        aliases[point / 64] & (1 << (point % 64)) == 0
    }

    /// 在已确认边界识别一个非空单元的字节数。出错时保留随后应重新解释的 ASCII 字节。
    #[inline]
    pub(crate) fn gb_unit_len(self, bytes: &[u8]) -> usize {
        let lead = bytes[0];
        if !(0x81..=0xfe).contains(&lead) {
            return 1;
        }
        let Some(&trail) = bytes.get(1) else { return 1 };
        if (0x40..=0x7e).contains(&trail) || trail >= 0x80 {
            return 2;
        }
        if self == Self::Gb18030 && trail.is_ascii_digit() {
            let Some(&third) = bytes.get(2) else { return 2 };
            if (0x81..=0xfe).contains(&third) {
                return match bytes.get(3) {
                    None => 3,
                    Some(fourth) if fourth.is_ascii_digit() => 4,
                    _ => 1,
                };
            }
        }
        1
    }

    #[inline]
    pub(super) fn gb_unit(self, bytes: &[u8]) -> Unit {
        let lead = bytes[0];
        if lead.is_ascii() {
            return Unit {
                glyph: char::from(lead),
                bytes: 1,
                invalid: false,
            };
        }
        if lead == 0x80 {
            return Unit {
                glyph: '€',
                bytes: 1,
                invalid: false,
            };
        }
        let length = self.gb_unit_len(bytes);
        let glyph = match length {
            2 if (0x40..=0xfe).contains(&bytes[1]) && bytes[1] != 0x7f => {
                let trail = bytes[1];
                let slot = (lead - 0x81) as usize * TRAILS
                    + (trail - if trail < 0x7f { 0x40 } else { 0x41 }) as usize;
                char::from_u32(u32::from(DOUBLE_BYTES[slot]))
            }
            4 => {
                let mut utf8 = [0; 8];
                let (result, _, written) = GB18030
                    .new_decoder_without_bom_handling()
                    .decode_to_utf8_without_replacement(&bytes[..4], &mut utf8, true);
                (result == DecoderResult::InputEmpty)
                    .then(|| {
                        std::str::from_utf8(&utf8[..written])
                            .expect("解码器输出有效 UTF-8")
                            .chars()
                            .next()
                    })
                    .flatten()
            }
            _ => None,
        };
        Unit {
            glyph: glyph.unwrap_or(char::REPLACEMENT_CHARACTER),
            bytes: length,
            invalid: glyph.is_none(),
        }
    }

    /// bytes 的首位为已知字符边界。空格与换行可独立充当同步点；其他连续双字节必须沿原边界前进。
    pub(super) fn gb_start(self, bytes: &[u8], at: usize) -> usize {
        let at = at.min(bytes.len());
        if at == bytes.len() {
            return at;
        }
        let mut position = memrchr3(b' ', b'\r', b'\n', &bytes[..at]).map_or(0, |i| i + 1);
        while position < at {
            let end = position + self.gb_unit_len(&bytes[position..]);
            if end > at {
                break;
            }
            position = end;
        }
        position
    }

    /// 向左裁切时在有界范围内先向右确定字符边界，避免每取前一个汉字就重扫一遍长行。
    pub(super) fn gb_suffix_start(self, bytes: &[u8], end: usize, columns: usize) -> usize {
        let units = columns.saturating_mul(2).max(1);
        let mut at = self.gb_start(bytes, end.saturating_sub(units.saturating_mul(4)));
        let mut candidates = Vec::new();
        while at < end {
            let unit = self.gb_unit(&bytes[at..]);
            if matches!(unit.glyph, '\r' | '\n') {
                candidates.clear();
            } else {
                candidates.push((at, display_columns_at(unit.glyph, 0)));
            }
            at += unit.bytes;
        }
        let mut cells = 0;
        let mut start = end;
        for (at, width) in candidates.into_iter().rev().take(units) {
            if start < end && cells + width > columns {
                break;
            }
            cells += width;
            start = at;
        }
        start
    }

    /// 后台索引只验证结构和四字节码位。双字节映射表覆盖每一组合法的前导与尾字节。
    pub(super) fn valid_gb(self, bytes: &[u8]) -> bool {
        if bytes.is_ascii() {
            return true;
        }
        let mut remaining = bytes;
        while let Some(&lead) = remaining.first() {
            let length = if lead <= 0x80 {
                1
            } else if lead < 0xff
                && remaining
                    .get(1)
                    .is_some_and(|&trail| (0x40..=0xfe).contains(&trail) && trail != 0x7f)
            {
                2
            } else {
                let unit = self.gb_unit(remaining);
                if unit.invalid {
                    return false;
                }
                unit.bytes
            };
            remaining = &remaining[length..];
        }
        true
    }

    /// 从 Unicode 生成可无损往返的 GB 字节，拒绝 WHATWG 为旧私用区保留的单向映射。
    pub(super) fn gb_encode_scalar(self, scalar: char, output: &mut [u8; 4]) -> io::Result<usize> {
        if scalar.is_ascii() {
            output[0] = scalar as u8;
            return Ok(1);
        }
        let codec = if self == Self::Gbk { GBK } else { GB18030 };
        let mut buf = [0; 4];
        let (result, _, written) = codec.new_encoder().encode_from_utf8_without_replacement(
            scalar.encode_utf8(&mut buf),
            output,
            true,
        );
        if result == EncoderResult::InputEmpty
            && (!('\u{e000}'..='\u{f8ff}').contains(&scalar)
                || self.gb_unit(&output[..written]).glyph == scalar)
        {
            return Ok(written);
        }
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{} cannot represent '{}' (U+{:04X}) losslessly",
                self.name(),
                scalar.escape_default(),
                u32::from(scalar)
            ),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gb_spellings_use_current_mapping_and_require_lossless_edits() {
        for encoding in [TextEncoding::Gbk, TextEncoding::Gb18030] {
            for (raw, glyph) in [
                (b"\xd6\xd0".as_slice(), "中"),
                (b"\xce\xc4", "文"),
                (b"\x80", "€"),
                (b"\xa2\xe3", "€"),
                (b"\xa6\xd9", "︐"),
            ] {
                assert_eq!(encoding.decode_strict(raw).unwrap(), glyph);
            }
            let mut output = vec![0; 10];
            encoding.try_encode_into("€中︐", &mut output).unwrap();
            let euro: &[u8] = if encoding == TextEncoding::Gbk {
                b"\x80"
            } else {
                b"\xa2\xe3"
            };
            assert_eq!(output, [euro, b"\xd6\xd0\xa6\xd9"].concat());
            assert_eq!(
                encoding.try_encoded_len("€中︐").unwrap(),
                output.len() as u64
            );
            // 此旧私用区字符在浏览器编码器中会变成另一码位，严格编辑必须拒绝。
            assert!(encoding.try_encode_into("a\u{e78d}", &mut output).is_err());
            assert!(output.is_empty());
            assert!(encoding.try_encoded_len("\u{e5e5}").is_err());
        }
        let four = b"\x94\x39\xda\x33";
        assert_eq!(TextEncoding::Gb18030.decode_strict(four).unwrap(), "💩");
        assert!(TextEncoding::Gbk.decode_strict(four).is_err());
        assert!(TextEncoding::Gbk.try_encoded_len("💩").is_err());
        let mut output = Vec::new();
        TextEncoding::Gb18030
            .try_encode_into("💩", &mut output)
            .unwrap();
        assert_eq!(output, four);
    }

    #[test]
    fn unique_spellings_exclude_overlapping_mappings() {
        for encoding in [TextEncoding::Gbk, TextEncoding::Gb18030] {
            assert!(!encoding.gb_unique_scalar('€'));
            for scalar in ['a', '中', '文'] {
                assert!(encoding.gb_unique_scalar(scalar));
            }
        }
        assert!(TextEncoding::Gbk.gb_unique_scalar('︐'));
        assert!(!TextEncoding::Gb18030.gb_unique_scalar('︐'));
        assert!(TextEncoding::Gb18030.gb_unique_scalar('🌊'));
    }

    #[test]
    fn malformed_sequences_keep_ascii_and_report_source_intervals() {
        let encoding = TextEncoding::Gb18030;
        for (raw, widths) in [
            (b"\x817 ".as_slice(), vec![1, 1, 1]),
            (b"\x817\x820", vec![4]),
            (b"\x817\x82!", vec![1, 1, 1, 1]),
            (b"\x81\xffX", vec![2, 1]),
            (b"\x817\x82", vec![3]),
            (b"\x817", vec![2]),
            (b"\xff", vec![1]),
        ] {
            let units: Vec<_> = encoding.units(raw).collect();
            assert_eq!(units.iter().map(|u| u.bytes).collect::<Vec<_>>(), widths);
            let expected = encoding_rs::GB18030.decode_without_bom_handling(raw);
            assert_eq!(encoding.decode_lossy(raw), expected.0);
            assert_eq!(encoding.is_valid(raw), !expected.1);
        }
        let damaged = encoding.decode(b"A\x819!\n", 100, 0);
        assert_eq!(damaged.invalid.len(), 1);
        assert_eq!(damaged.invalid[0], 101..102);
        assert!(
            encoding
                .decode_strict_at(b"A\xfe9\xfe9", 42)
                .unwrap_err()
                .to_string()
                .contains("43")
        );
    }

    #[test]
    fn gb_positions_preserve_raw_widths_in_ambiguous_runs_and_tab_expansion() {
        let encoding = TextEncoding::Gb18030;
        let text = [
            b"A\t".as_slice(),
            b"\xd6\xd0",
            b"\x81\x5c",
            b"\x94\x39\xda\x33",
        ]
        .concat();
        let decoded = encoding.decode(&text, 70, 0);
        for (raw, utf8) in [(0, 0), (1, 1), (2, 4), (4, 7), (6, 10), (10, 14)] {
            assert_eq!(
                decoded
                    .map
                    .document_offset(70, &decoded.text, super::super::WindowOffset(utf8))
                    .unwrap()
                    .0,
                70 + raw
            );
            assert_eq!(
                decoded
                    .map
                    .window_offset(70, &decoded.text, super::super::DocumentOffset(70 + raw))
                    .unwrap()
                    .0,
                utf8
            );
        }
        for byte in 6..10 {
            assert_eq!(encoding.gb_start(&text, byte), 6);
        }
        let raw = [0xc4; 12001];
        for end in [11773, 11775, 11999] {
            assert_eq!(encoding.gb_start(&raw, end), end - 1);
        }
        assert_eq!(encoding.suffix_start(&raw, 12000, 20), 11980);
    }
}
