//! UTF-8 断页和非法输入按原字节范围恢复边界。
use super::Unit;

/// 一个无效序列只占一个显示单元。调用方须读入最多三个后继字节以区分断页和非法输入。
pub(super) fn first_unit(bytes: &[u8]) -> Unit {
    let first = bytes[0];
    let expected = match first {
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => 1,
    };
    if first.is_ascii() {
        return Unit {
            glyph: char::from(first),
            bytes: 1,
            invalid: false,
        };
    }
    let prefix = &bytes[..expected.min(bytes.len())];
    match std::str::from_utf8(prefix) {
        Ok(scalar) => Unit {
            glyph: scalar.chars().next().expect("非空的单个字符"),
            bytes: expected,
            invalid: false,
        },
        Err(error) => Unit {
            glyph: '�',
            bytes: error.error_len().unwrap_or(prefix.len()),
            invalid: true,
        },
    }
}

/// 把可能位于多字节序列内部的位置退到其起点；独立非法字节仍可定位。
pub(super) fn unit_start(bytes: &[u8], at: usize) -> usize {
    if at >= bytes.len() || bytes[at] & 0xc0 != 0x80 {
        return at;
    }
    for begin in (at.saturating_sub(3)..at).rev() {
        if bytes[begin] & 0xc0 != 0x80 {
            return if begin + first_unit(&bytes[begin..]).bytes > at {
                begin
            } else {
                at
            };
        }
    }
    at
}
