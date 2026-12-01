use super::{
    SyntaxLanguage,
    thread_dump::{is_vm_header, thread_name_end, thread_state},
};
use crate::{document::Document, position::DocumentOffset};
use std::{io, path::Path};

/// 即使在线程转储前有日期、进程号和空行，也只取文件开头这一小段。
const DUMP_SAMPLE_BYTES: usize = 4096;

impl SyntaxLanguage {
    /// 优先沿用文件名规则，再从普通文本或无扩展名文件的正文识别线程转储。
    /// cached_body 是已读且不含 BOM 的正文；缺省时按文档编码取样，读取失败返回原错误。
    pub(crate) fn detect(
        path: &Path,
        document: &Document,
        cached_body: Option<&[u8]>,
    ) -> io::Result<Option<Self>> {
        let named = Self::from_path(path);
        if named.is_some()
            || path.extension().is_some_and(|extension| {
                !extension.eq_ignore_ascii_case("txt") && !extension.eq_ignore_ascii_case("out")
            })
        {
            return Ok(named);
        }
        let mut buffer = [0; DUMP_SAMPLE_BYTES];
        let sample = if let Some(body) = cached_body {
            &body[..body.len().min(DUMP_SAMPLE_BYTES)]
        } else {
            let size = document.len().min(DUMP_SAMPLE_BYTES as u64) as usize;
            document.read_exact(DocumentOffset(0), &mut buffer[..size])?;
            &buffer[..size]
        };
        Ok(is_thread_dump(&document.encoding().decode_lossy(sample)).then_some(Self::ThreadDump))
    }
}

/// 完整的 JVM 标头可以单独识别；缺少标头的节选必须有相邻的线程身份和状态，避免误认说明文字。
fn is_thread_dump(sample: &str) -> bool {
    let mut thread_header = false;
    for line in sample
        .split(['\r', '\n'])
        .map(str::trim_ascii)
        .filter(|line| !line.is_empty())
    {
        let line = line.as_bytes();
        if is_vm_header(line) || (thread_header && thread_state(line).is_some()) {
            return true;
        }
        thread_header = thread_name_end(line).is_some();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EditSnapshot, TextEncoding};

    const HEADER: &str =
        "2026-03-14 12:34:56\r\nFull thread dump OpenJDK 64-Bit Server VM (mixed mode):\r\n";
    const THREAD: &str = "\"工作线程\" #17 prio=5 tid=0xabc nid=0x27 waiting\n";
    const STATE: &str = "   java.lang.Thread.State: WAITING (parking)\n";

    #[test]
    fn plain_text_dump_detection_respects_encoding_extension_and_sample_limit() {
        for encoding in [
            TextEncoding::Utf8,
            TextEncoding::Utf16Be,
            TextEncoding::Gb18030,
        ] {
            let source = format!("{THREAD}{STATE}");
            let document = Document::Edited(EditSnapshot::new(&source, encoding, true));
            for filename in ["capture", "capture.TXT", "capture.OUT"] {
                assert_eq!(
                    SyntaxLanguage::detect(Path::new(filename), &document, None).unwrap(),
                    Some(SyntaxLanguage::ThreadDump),
                );
            }
            assert_eq!(
                SyntaxLanguage::detect(Path::new("capture.py"), &document, None).unwrap(),
                Some(SyntaxLanguage::Python)
            );
            assert_eq!(
                SyntaxLanguage::detect(Path::new("capture.bin"), &document, None).unwrap(),
                None
            );
        }
        let prefix = format!("{}\n{HEADER}", "a".repeat(DUMP_SAMPLE_BYTES));
        let document = Document::Edited(EditSnapshot::new(&prefix, TextEncoding::Utf8, false));
        for cached in [None, Some(prefix.as_bytes())] {
            assert_eq!(
                SyntaxLanguage::detect(Path::new("notes.txt"), &document, cached).unwrap(),
                None
            );
        }
    }

    #[test]
    fn requires_a_vm_header_or_adjacent_thread_identity_and_state() {
        assert!(is_thread_dump(HEADER));
        assert!(is_thread_dump(&format!("{THREAD}{STATE}")));
        assert!(is_thread_dump(
            &format!("{THREAD}{STATE}").replace('\n', "\r")
        ));
        assert!(is_thread_dump(
            &format!("{THREAD}{STATE}").replace('\n', "\r\n")
        ));
        for note in [
            THREAD,
            STATE,
            "Article about Full thread dump OpenJDK Server VM",
            "Full thread dump tutorial",
            &format!("{THREAD}java.lang.Thread.State: example"),
            &format!("{THREAD}正文\n{STATE}"),
        ] {
            assert!(!is_thread_dump(note));
        }
    }

    #[test]
    fn disk_sample_reports_a_truncated_source() {
        let file = tempfile::Builder::new().suffix(".txt").tempfile().unwrap();
        std::fs::write(file.path(), HEADER).unwrap();
        let document = Document::open_with_encoding(file.path(), Some(TextEncoding::Utf8)).unwrap();
        file.as_file().set_len(0).unwrap();
        assert!(SyntaxLanguage::detect(file.path(), &document, None).is_err());
    }
}
