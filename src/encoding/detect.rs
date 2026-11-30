//! 无 BOM 的编码识别只检验原字节。多个编码都能解释文本时使用固定优先级，允许手动重开。
use super::TextEncoding;
use std::io;

const WINDOW_BYTES: usize = 16 * 1024;
const SAMPLE_BYTES: usize = 3 * WINDOW_BYTES;
const CANDIDATES: [TextEncoding; 3] =
    [TextEncoding::Utf8, TextEncoding::Gbk, TextEncoding::Gb18030];

/// 在已有完整文件字节时严格验证；无法判定时沿用 UTF-8 的非法字节显示及只读保护。
pub(crate) fn from_bytes(bytes: &[u8]) -> TextEncoding {
    CANDIDATES
        .into_iter()
        .find(|encoding| encoding.is_valid(bytes))
        .unwrap_or(TextEncoding::Utf8)
}

/// 为磁盘视口识别编码。逐段定位读取的总量最多 48 KiB，短读和 I/O 错误交还打开流程。
pub(crate) fn from_samples(
    length: u64,
    mut read: impl FnMut(u64, &mut [u8]) -> io::Result<()>,
) -> io::Result<TextEncoding> {
    let mut bytes = vec![0; length.min(SAMPLE_BYTES as u64) as usize];
    if length <= SAMPLE_BYTES as u64 {
        read(0, &mut bytes)?;
        return Ok(from_bytes(&bytes));
    }

    let tail = length - WINDOW_BYTES as u64;
    let (windows, _) = bytes.as_chunks_mut::<WINDOW_BYTES>();
    for (start, sample) in [0, tail / 2, tail].into_iter().zip(windows.iter_mut()) {
        read(start, sample)?;
    }
    let encoding = CANDIDATES.into_iter().find(|&encoding| {
        windows
            .iter()
            .enumerate()
            .all(|(i, sample)| accepts_window(encoding, sample, i == 0, i + 1 == windows.len()))
    });
    Ok(encoding.unwrap_or(TextEncoding::Utf8))
}

/// 文件边界必须严格有效。中途采样时只允许窗口边缘留下合法字符的片段。
fn accepts_window(encoding: TextEncoding, bytes: &[u8], at_start: bool, at_end: bool) -> bool {
    if bytes.is_ascii() {
        return true;
    }
    if encoding == TextEncoding::Utf8 {
        let skip = if at_start {
            0
        } else {
            bytes
                .iter()
                .take(3)
                .take_while(|&&byte| byte & 0xc0 == 0x80)
                .count()
        };
        return match std::str::from_utf8(&bytes[skip..]) {
            Ok(_) => true,
            Err(error) => !at_end && error.error_len().is_none(),
        };
    }

    // GB 尾字节也可能是合法首字节。逐一验证能接续窗口左边某个字符的相位。
    let max_skip = if at_start {
        0
    } else if encoding == TextEncoding::Gbk {
        1
    } else {
        3
    };
    (0..=max_skip.min(bytes.len())).any(|skip| {
        if !is_gb_suffix(encoding, &bytes[..skip]) {
            return false;
        }
        let mut at = skip;
        while at < bytes.len() {
            let remaining = &bytes[at..];
            let unit = encoding.first_unit(remaining);
            if unit.invalid {
                return !at_end && can_complete_gb(encoding, remaining);
            }
            at += unit.bytes;
        }
        true
    })
}

/// 判断右端残片是否能延伸为有效字符。四字节的固定前两位覆盖至多 1260 个连续指针，
/// 小于任一有效映射区间，因此检验最小、最大补全即可排除完全落入保留区的前缀。
fn can_complete_gb(encoding: TextEncoding, prefix: &[u8]) -> bool {
    if matches!(prefix, [0x81..=0xfe]) {
        return true;
    }
    if encoding != TextEncoding::Gb18030 || !(2..=3).contains(&prefix.len()) {
        return false;
    }
    [[0x81, b'0', 0x81, b'0'], [0xfe, b'9', 0xfe, b'9']]
        .into_iter()
        .any(|mut character| {
            character[..prefix.len()].copy_from_slice(prefix);
            let unit = encoding.first_unit(&character);
            unit.bytes == 4 && !unit.invalid
        })
}

/// 窗口开头跳过的字节必须能构成单个字符的结尾，防止跳过真正的非法输入。
fn is_gb_suffix(encoding: TextEncoding, prefix: &[u8]) -> bool {
    match prefix {
        [] => true,
        [0x40..=0x7e | 0x80..=0xfe] => true,
        [b'0'..=b'9'] | [0x81..=0xfe, b'0'..=b'9'] | [b'0'..=b'9', 0x81..=0xfe, b'0'..=b'9'] => {
            encoding == TextEncoding::Gb18030
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests;
