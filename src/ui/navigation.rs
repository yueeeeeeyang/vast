use eframe::egui::{self, Key, Modifiers};
use vast::Navigation;

#[derive(Default)]
pub(super) struct JumpState {
    pub(super) input: String,
    pub(super) is_open: bool,
    pub(super) error: Option<&'static str>,
    pub(super) mark: Option<JumpMark>,
    pub(super) caret_pending: bool,
}

/// 行号跳转只在精确行号就绪后显示标记，避免把估算行号作为查找起点。
#[derive(Clone, Copy)]
pub(super) enum JumpMark {
    Byte(u64),
    Line(u64),
}

/// 解析零基字节、十六进制字节、以冒号开头的一基行号或百分比，拒绝越界和歧义输入。
pub(super) fn parse_jump(input: &str, length: u64) -> Result<Navigation, &'static str> {
    let input = input.trim();
    if let Some(line) = input.strip_prefix(':') {
        return decimal(line)
            .filter(|&line| line > 0)
            .map(Navigation::CenterLine)
            .ok_or("Enter a whole line number starting at 1.");
    }
    if let Some(percent) = input.strip_suffix('%') {
        let (whole, fraction) = percent.split_once('.').unwrap_or((percent, ""));
        let whole = decimal(whole).ok_or("Enter a percentage from 0% to 100%.")?;
        if whole > 100
            || fraction.len() > 9
            || !fraction.bytes().all(|byte| byte.is_ascii_digit())
            || percent.ends_with('.')
        {
            return Err("Enter 0% to 100% with up to nine decimal places.");
        }
        let scale = 10_u128.pow(fraction.len() as u32);
        let fraction = if fraction.is_empty() {
            0
        } else {
            decimal(fraction).ok_or("Invalid decimal part of the percentage.")?
        };
        let numerator = u128::from(whole) * scale + u128::from(fraction);
        let denominator = 100 * scale;
        if numerator > denominator {
            return Err("The percentage exceeds 100%.");
        }
        // 字节位置可能超过浮点数的精确整数范围，百分比按有理数直接换算。
        return Ok(Navigation::CenterByte(
            (u128::from(length) * numerator / denominator) as u64,
        ));
    }
    let offset = if let Some(hex) = input
        .strip_prefix("0x")
        .or_else(|| input.strip_prefix("0X"))
    {
        if !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("Invalid hexadecimal byte offset.");
        }
        u64::from_str_radix(hex, 16).ok()
    } else {
        decimal(input)
    }
    .ok_or("Enter a byte offset, percentage, or line number prefixed with a colon.")?;
    if offset > length {
        return Err("The byte offset is beyond the end of the file.");
    }
    Ok(Navigation::CenterByte(offset))
}

fn decimal(input: &str) -> Option<u64> {
    input
        .bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| input.parse().ok())
        .flatten()
}

/// 累计触控板的小幅滚动。未超过一个步长的余量保留到下一帧。
pub(super) fn scroll_steps(remainder: &mut f32, delta: f32, step_size: f32) -> i32 {
    *remainder -= delta;
    let steps = (*remainder / step_size).trunc() as i32;
    *remainder -= steps as f32 * step_size;
    steps
}

/// 快捷键均产生文档导航命令，翻页量随窗口可见行数变化。
pub(super) fn keyboard_navigation(
    ctx: &egui::Context,
    rows: usize,
    length: Option<u64>,
) -> Option<Navigation> {
    let page = rows.clamp(1, i32::MAX as usize) as i32;
    ctx.input_mut(|i| {
        for (key, target) in [
            (Key::ArrowUp, Navigation::Rows(-1)),
            (Key::ArrowDown, Navigation::Rows(1)),
            (Key::PageUp, Navigation::Rows(-page)),
            (Key::PageDown, Navigation::Rows(page)),
            (Key::ArrowLeft, Navigation::Horizontal(-1)),
            (Key::ArrowRight, Navigation::Horizontal(1)),
            (Key::Home, Navigation::Byte(0)),
            (Key::End, Navigation::Byte(length?)),
        ] {
            if i.consume_key(Modifiers::NONE, key) {
                return Some(target);
            }
        }
        None
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jump_preserves_large_integers_and_accepts_endpoints() {
        let length = u64::MAX;
        assert!(matches!(
            parse_jump("0xFFFFFFFFFFFFFFFF", length),
            Ok(Navigation::CenterByte(u64::MAX))
        ));
        assert!(matches!(
            parse_jump("100%", length),
            Ok(Navigation::CenterByte(u64::MAX))
        ));
        assert!(
            matches!(parse_jump(" 12.5% ", length), Ok(Navigation::CenterByte(n)) if n == length / 8)
        );
        assert!(matches!(
            parse_jump("4294967297", length),
            Ok(Navigation::CenterByte(4_294_967_297))
        ));
        assert!(matches!(parse_jump(":1", 0), Ok(Navigation::CenterLine(1))));
        assert!(matches!(parse_jump("0%", 0), Ok(Navigation::CenterByte(0))));
    }

    #[test]
    fn jump_rejects_out_of_range_and_malformed_input() {
        for input in [
            "",
            "1",
            "-1",
            "+0",
            "0x",
            "0x+0",
            ":0",
            ":%",
            "100.01%",
            "NaN%",
            "80.%",
            "1.0123456789%",
            "92233720368547758090",
        ] {
            assert!(parse_jump(input, 0).is_err(), "{input}");
        }
    }

    #[test]
    fn wheel_retains_partial_lines_and_handles_reversals() {
        let mut remainder = 0.0;
        for _ in 0..4 {
            assert_eq!(scroll_steps(&mut remainder, -4.0, 20.0), 0);
        }
        assert_eq!(scroll_steps(&mut remainder, -8.0, 20.0), 1);
        assert_eq!(scroll_steps(&mut remainder, 23.0, 20.0), 0);
        assert_eq!(scroll_steps(&mut remainder, 1.0, 20.0), -1);
        assert_eq!(remainder, 0.0);
    }
}
