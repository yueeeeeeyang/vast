//! 从 ConPTY 的输出中识别 OSC 9;9 工作目录。一次读取可能止于路径甚至转义序列中间。

const HEADER: &[u8] = b"\x1b]9;9;";
// 一个 Windows 长路径最多有 32767 个 UTF-16 码元，加上引号后仍在此 UTF-8 上限以内。
const MAX_REPORT_BYTES: usize = 3 * 32767 + 2;

#[derive(Clone, Copy, Default)]
enum State {
    #[default]
    Text,
    Header(usize),
    Path,
    Terminator,
}

#[derive(Default)]
pub(super) struct DirectoryReport {
    state: State,
    path: Vec<u8>,
}

impl DirectoryReport {
    /// 完整收到 BEL 或 ST 后才报告路径，普通输出和损坏的报告仍原样交给终端。
    pub(super) fn read(&mut self, mut bytes: &[u8], mut report: impl FnMut(&str)) {
        while !bytes.is_empty() {
            if matches!(self.state, State::Text) {
                let Some(escape) = bytes.iter().position(|&byte| byte == 0x1b) else {
                    return;
                };
                bytes = &bytes[escape..];
            }
            let byte = bytes[0];
            bytes = &bytes[1..];
            self.state = match (self.state, byte) {
                (State::Path, 0x07) | (State::Terminator, b'\\') => {
                    if let Ok(raw) = std::str::from_utf8(&self.path) {
                        let path = raw
                            .strip_prefix('"')
                            .and_then(|s| s.strip_suffix('"'))
                            .unwrap_or(raw);
                        if !path.is_empty() && !path.contains('"') {
                            report(path);
                        }
                    }
                    State::Text
                }
                (State::Path, 0x1b) => State::Terminator,
                (_, 0x1b) => State::Header(1),
                // 未闭合的报告后可能紧接下一条 OSC。
                (State::Terminator, b']') => State::Header(2),
                (State::Header(index), byte) if byte == HEADER[index] => {
                    if index + 1 == HEADER.len() {
                        self.path.clear();
                        State::Path
                    } else {
                        State::Header(index + 1)
                    }
                }
                (State::Path, 0x20..=0x7e | 0x80..=0xff) if self.path.len() < MAX_REPORT_BYTES => {
                    self.path.push(byte);
                    State::Path
                }
                _ => State::Text,
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_fragmented_utf8_paths_both_terminators_and_semicolons() {
        let bytes =
            "输出\x1b[31m\x1b]9;9;\"C:\\工作 目录;a#b\"\x07\x1b]9;9;D:\\下级\x1b\\正文".as_bytes();
        for chunk_size in 1..=bytes.len() {
            let mut parser = DirectoryReport::default();
            let mut paths = Vec::new();
            for chunk in bytes.chunks(chunk_size) {
                parser.read(chunk, |path| paths.push(path.to_owned()));
            }
            assert_eq!(paths, [r"C:\工作 目录;a#b", r"D:\下级"]);
        }
    }

    #[test]
    fn discards_invalid_and_oversized_reports_and_recovers_at_the_next_escape() {
        let mut parser = DirectoryReport::default();
        let mut paths = Vec::new();
        for chunk in [
            &b"\x1b]2;title\x07\x1b]9;9;\xff\x07\x1b]9;9;\"broken\x07\x1b]9;9;"[..],
            &vec![b'A'; MAX_REPORT_BYTES + 1],
            b"\x07\x1b]9;9;abc\x18def\x07\x1b]9;9;incomplete\x1b]9;9;C:\\ok\x07",
        ] {
            parser.read(chunk, |path| paths.push(path.to_owned()));
        }
        assert_eq!(paths, [r"C:\ok"]);
    }
}
