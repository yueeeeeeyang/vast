//! JSON 预览保留字符串、数字和键的原始写法，只改变结构符号之间的空白。

use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};

// 缩进最多显示 32 层，避免深层数组的预览体积随深度平方增长。
const INDENT: &[u8; 64] = &[b' '; 64];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Container {
    Object,
    Array,
}

impl Container {
    fn closing_byte(self) -> u8 {
        match self {
            Self::Object => b'}',
            Self::Array => b']',
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Expect {
    Value,
    FirstItem,
    NextItem,
    Colon,
    AfterValue,
}

/// 从去除 BOM 的 UTF-8 输入流生成双空格缩进的显示文本。语法错误返回 InvalidData，
/// 读写错误原样传递；调用方仅在成功后发布输出，避免显示未通过校验的部分结果。
pub(crate) fn format_json(input: impl Read, output: impl Write) -> io::Result<()> {
    Formatter {
        input: BufReader::new(input),
        output: BufWriter::new(output),
        offset: 0,
    }
    .document()
}

struct Formatter<R, W: Write> {
    input: BufReader<R>,
    output: BufWriter<W>,
    offset: u64,
}

impl<R: Read, W: Write> Formatter<R, W> {
    /// 只保留尚未闭合的容器，不递归调用解析器；空容器保留在同一行。
    fn document(&mut self) -> io::Result<()> {
        let mut containers: Vec<Container> = Vec::new();
        let mut expect = Expect::Value;
        loop {
            self.run(|b| matches!(b, b' ' | b'\r' | b'\n' | b'\t'), false)?;
            let Some(byte) = self.next()? else {
                if containers.is_empty() && expect == Expect::AfterValue {
                    return self.output.flush();
                }
                return Err(self.invalid("文档不完整"));
            };
            expect = match expect {
                Expect::Value => self.value(byte, &mut containers)?,
                Expect::FirstItem | Expect::NextItem => {
                    let container = *containers.last().expect("等待元素时容器栈非空");
                    if expect == Expect::FirstItem && byte == container.closing_byte() {
                        self.output.write_all(&[byte])?;
                        containers.pop();
                        Expect::AfterValue
                    } else {
                        self.newline(containers.len())?;
                        match container {
                            Container::Object if byte == b'"' => {
                                self.string()?;
                                Expect::Colon
                            }
                            Container::Object => return Err(self.invalid("对象键需要双引号")),
                            Container::Array => self.value(byte, &mut containers)?,
                        }
                    }
                }
                Expect::Colon if byte == b':' => {
                    self.output.write_all(b": ")?;
                    Expect::Value
                }
                Expect::Colon => return Err(self.invalid("对象键后缺少冒号")),
                Expect::AfterValue => {
                    let Some(container) = containers.last() else {
                        return Err(self.invalid("根值后有多余内容"));
                    };
                    if byte == b',' {
                        self.output.write_all(b",")?;
                        Expect::NextItem
                    } else if byte == container.closing_byte() {
                        containers.pop();
                        self.newline(containers.len())?;
                        self.output.write_all(&[byte])?;
                        Expect::AfterValue
                    } else {
                        return Err(self.invalid("需要逗号或匹配的结束括号"));
                    }
                }
            };
        }
    }

    fn newline(&mut self, depth: usize) -> io::Result<()> {
        self.output.write_all(b"\n")?;
        self.output
            .write_all(&INDENT[..depth.min(INDENT.len() / 2) * 2])
    }

    fn invalid(&self, reason: &str) -> io::Error {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "JSON 解析错误（已读取 {} 个 UTF-8 字节）：{reason}",
                self.offset
            ),
        )
    }

    fn peek(&mut self) -> io::Result<Option<u8>> {
        Ok(self.input.fill_buf()?.first().copied())
    }

    fn next(&mut self) -> io::Result<Option<u8>> {
        let byte = self.peek()?;
        if byte.is_some() {
            self.input.consume(1);
            self.offset += 1;
        }
        Ok(byte)
    }

    fn required(&mut self) -> io::Result<u8> {
        self.next()?.ok_or_else(|| self.invalid("值被截断"))
    }

    /// 跨输入缓冲区跳过空白或原样复制连续词元，超长数字不经过机器数值类型。
    fn run(&mut self, accepts: impl Fn(u8) -> bool, copy: bool) -> io::Result<()> {
        loop {
            let bytes = self.input.fill_buf()?;
            let end = bytes
                .iter()
                .position(|&b| !accepts(b))
                .unwrap_or(bytes.len());
            if end == 0 {
                return Ok(());
            }
            if copy {
                self.output.write_all(&bytes[..end])?;
            }
            self.input.consume(end);
            self.offset += end as u64;
        }
    }

    fn value(&mut self, first: u8, containers: &mut Vec<Container>) -> io::Result<Expect> {
        match first {
            b'{' | b'[' => {
                self.output.write_all(&[first])?;
                containers.try_reserve(1)?;
                containers.push(if first == b'{' {
                    Container::Object
                } else {
                    Container::Array
                });
                return Ok(Expect::FirstItem);
            }
            b'"' => self.string()?,
            b'-' | b'0'..=b'9' => self.number(first)?,
            _ => self.literal(first)?,
        }
        Ok(Expect::AfterValue)
    }

    fn literal(&mut self, first: u8) -> io::Result<()> {
        let literal: &[u8] = match first {
            b't' => b"true",
            b'f' => b"false",
            b'n' => b"null",
            _ => return Err(self.invalid("需要 JSON 值")),
        };
        for &expected in &literal[1..] {
            if self.required()? != expected {
                return Err(self.invalid("无效的字面量"));
            }
        }
        self.output.write_all(literal)
    }

    fn number(&mut self, first: u8) -> io::Result<()> {
        let integer = if first == b'-' {
            self.output.write_all(b"-")?;
            self.required()?
        } else {
            first
        };
        if !integer.is_ascii_digit() {
            return Err(self.invalid("数字缺少整数部分"));
        }
        self.output.write_all(&[integer])?;
        if integer != b'0' {
            self.run(|b| b.is_ascii_digit(), true)?;
        }
        if self.peek()? == Some(b'.') {
            self.required()?;
            self.output.write_all(b".")?;
            self.digits()?;
        }
        if matches!(self.peek()?, Some(b'e' | b'E')) {
            let exponent = self.required()?;
            self.output.write_all(&[exponent])?;
            if matches!(self.peek()?, Some(b'+' | b'-')) {
                let sign = self.required()?;
                self.output.write_all(&[sign])?;
            }
            self.digits()?;
        }
        Ok(())
    }

    fn digits(&mut self) -> io::Result<()> {
        if !self.peek()?.is_some_and(|b| b.is_ascii_digit()) {
            return Err(self.invalid("数字需要后续数位"));
        }
        self.run(|b| b.is_ascii_digit(), true)
    }

    /// UTF-8 正文按缓冲区校验并传递；跨块标量最多暂存四字节，转义的原始拼写也保留下来。
    fn string(&mut self) -> io::Result<()> {
        self.output.write_all(b"\"")?;
        loop {
            let bytes = self.input.fill_buf()?;
            let end = bytes
                .iter()
                .position(|&b| b < 0x20 || matches!(b, b'"' | b'\\'))
                .unwrap_or(bytes.len());
            if end > 0 {
                let (valid, split) = match std::str::from_utf8(&bytes[..end]) {
                    Ok(_) => (end, false),
                    Err(error) if error.error_len().is_none() => (error.valid_up_to(), true),
                    Err(_) => return Err(self.invalid("字符串含有无效 UTF-8")),
                };
                self.output.write_all(&bytes[..valid])?;
                self.input.consume(valid);
                self.offset += valid as u64;
                if split {
                    let first = self.required()?;
                    let width = first.leading_ones() as usize;
                    let mut scalar = [first; 4];
                    for byte in &mut scalar[1..width] {
                        *byte = self.required()?;
                    }
                    let scalar = &scalar[..width];
                    std::str::from_utf8(scalar)
                        .map_err(|_| self.invalid("字符串含有无效 UTF-8"))?;
                    self.output.write_all(scalar)?;
                }
                continue;
            }
            match self.required()? {
                b'"' => return self.output.write_all(b"\""),
                b'\\' => self.escape()?,
                _ => return Err(self.invalid("字符串含有未转义的控制字符")),
            }
        }
    }

    fn escape(&mut self) -> io::Result<()> {
        let byte = self.required()?;
        match byte {
            b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => {
                self.output.write_all(&[b'\\', byte])
            }
            b'u' => {
                let mut spelling = *b"\\u0000";
                for digit in &mut spelling[2..] {
                    *digit = self.required()?;
                    if !digit.is_ascii_hexdigit() {
                        return Err(self.invalid("Unicode 转义需要四位十六进制数"));
                    }
                }
                self.output.write_all(&spelling)
            }
            _ => Err(self.invalid("无效的字符串转义")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct SmallReads<'a>(&'a [u8], usize);

    impl Read for SmallReads<'_> {
        fn read(&mut self, target: &mut [u8]) -> io::Result<usize> {
            let count = target.len().min(self.1);
            self.0.read(&mut target[..count])
        }
    }

    #[test]
    fn formatting_changes_only_whitespace_outside_tokens() {
        let input = r#" { "b" : [  { }, [  ], false, null, true ] ,
            "b":"换🌊\uABCd\\\/\" []{}:,", "0": -0.00000E+0909, "\u0041" : 123456789012345678901234567890 } "#;
        let expected = r#"{
  "b": [
    {},
    [],
    false,
    null,
    true
  ],
  "b": "换🌊\uABCd\\\/\" []{}:,",
  "0": -0.00000E+0909,
  "\u0041": 123456789012345678901234567890
}"#;
        for size in [1, 2, 3, 7, 64, 1024] {
            let mut written = Vec::new();
            format_json(SmallReads(input.as_bytes(), size), &mut written).unwrap();
            assert_eq!(written, expected.as_bytes());
        }
    }

    #[test]
    fn rejects_incomplete_values_invalid_structure_and_malformed_utf8() {
        for invalid in [
            "",
            "   ",
            "[",
            "[1",
            "[1,]",
            "[,0]",
            "[1 2]",
            "1,2",
            "[{]",
            "{]",
            "{null:2}",
            "{\"k\"}",
            "{\"k\":}",
            "{\"k\":1,}",
            "+1",
            "01",
            "-01",
            "-",
            "-.1",
            "1.",
            "1e-",
            "1E .3",
            "tRue",
            "truefalse",
            "tru",
            "NULL",
            r#""\q""#,
            r#""\u0xy0""#,
            r#""\u00"#,
            "\"line\nbreak\"",
            "[] x",
            "{}{}",
            "[/*x*/1]",
            "1\u{a0}",
        ] {
            let error = format_json(SmallReads(invalid.as_bytes(), 1), io::sink()).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{invalid}");
        }
        for invalid in [
            b"\"\xFF\"".as_slice(),
            b"\"\xC0\xAF\"",
            b"\"\xED\xA0\x80\"",
            b"\"\xF0\x9F",
            b"\"\xC2\"",
            b"\"\xC2\\n\"",
            b"\"\x00\"",
        ] {
            for size in [1, 64] {
                assert_eq!(
                    format_json(SmallReads(invalid, size), io::sink())
                        .unwrap_err()
                        .kind(),
                    io::ErrorKind::InvalidData
                );
            }
        }
    }

    #[test]
    fn long_scalars_preserve_digits_escapes_and_utf8_across_buffers() {
        for input in [
            format!("1{}e+123", "9".repeat(100_000)),
            format!("\"{}\"", "中文🌊\\\"".repeat(20_000)),
            "true".into(),
            "null".into(),
            "false".into(),
            r#""\uD800""#.into(),
            "[]".into(),
            "{}".into(),
        ] {
            let mut output = Vec::new();
            format_json(input.as_bytes(), &mut output).unwrap();
            assert_eq!(output, input.as_bytes());
        }
    }

    #[test]
    fn deep_nesting_stays_linear_and_all_closing_brackets_are_validated() {
        let depth = 2_000;
        let input = format!("{}0{}", "[".repeat(depth), "]".repeat(depth));
        let mut output = Vec::new();
        format_json(input.as_bytes(), &mut output).unwrap();
        let text = String::from_utf8(output).unwrap();
        assert_eq!(
            text.lines()
                .map(|line| line.len() - line.trim_start().len())
                .max(),
            Some(64)
        );
        assert!(text.len() < input.len() * 67);
        assert_eq!(
            text.bytes()
                .filter(|b| !b.is_ascii_whitespace())
                .collect::<Vec<_>>(),
            input.as_bytes()
        );
        let invalid = format!("{}}}", &input[..input.len() - 1]);
        assert!(format_json(invalid.as_bytes(), io::sink()).is_err());
    }

    #[test]
    fn input_cancellation_and_failed_output_flush_are_reported() {
        struct Cancelled;
        impl Read for Cancelled {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::new(io::ErrorKind::Interrupted, "测试取消读取"))
            }
        }
        let cancelled = format_json(b"[true,".as_slice().chain(Cancelled), io::sink()).unwrap_err();
        assert_eq!(cancelled.kind(), io::ErrorKind::Interrupted);

        struct FailedFlush;
        impl Write for FailedFlush {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Err(io::Error::other("测试刷新失败"))
            }
        }
        assert_eq!(
            format_json(b"null".as_slice(), FailedFlush)
                .unwrap_err()
                .kind(),
            io::ErrorKind::Other
        );
    }
}
