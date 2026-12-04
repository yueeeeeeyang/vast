//! 将固定快照分块转成独立文件。只有全文严格解码、写入和同步成功后才创建目标名。
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant},
};

use crate::{
    Session, TextEncoding,
    document::{Document, SCALAR_LOOKAHEAD},
    task::WritePaths,
};

const CHUNK_BYTES: usize = 256 * 1024;
const VALIDATION_INTERVAL: Duration = Duration::from_millis(250);

/// 系统 I/O 也可能返回 Interrupted，只有转码检查到用户取消时附上此原因。
#[derive(Debug)]
struct TranscodeCancelled;

impl std::fmt::Display for TranscodeCancelled {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("已取消编码转换")
    }
}

impl std::error::Error for TranscodeCancelled {}

/// 后台另存为指定编码。任务持有固定版本，即使随后继续编辑，副本内容也可确定。
pub struct TranscodeTask {
    paths: WritePaths,
    cancelled: Arc<AtomicBool>,
    completed: Receiver<io::Result<()>>,
}

impl TranscodeTask {
    /// 对当前快照启动一次转码。目标必须为新路径，BOM 策略只作用于输出。
    pub fn start(
        session: &Session,
        path: PathBuf,
        encoding: TextEncoding,
        has_bom: bool,
        notify: impl FnOnce() + Send + 'static,
    ) -> io::Result<Self> {
        validate_bom(encoding, has_bom)?;
        let document = session.current_document().cloned().ok_or_else(|| {
            io::Error::new(io::ErrorKind::WouldBlock, "The document is not ready")
        })?;
        let path = std::path::absolute(path)?;
        if session.path() == Some(path.as_path()) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "Choose a new filename for the encoded copy",
            ));
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancellation = cancelled.clone();
        let paths = WritePaths::new(session.path(), &path);
        let (sender, completed) = mpsc::channel();
        thread::Builder::new()
            .name("vast-transcode".into())
            .spawn(move || {
                let result = write_copy(&document, &path, encoding, has_bom, &cancellation);
                if sender.send(result).is_ok() {
                    notify();
                }
            })?;
        Ok(Self {
            paths,
            cancelled,
            completed,
        })
    }

    /// 任务独立持有起始文档和输出的位置，切换窗格中的文件后仍可判断回收操作是否冲突。
    pub fn uses_path(&self, path: &Path) -> bool {
        self.paths.uses(path)
    }

    /// 仍在转码时返回空值；收到最终结果后即可释放任务或打开副本。
    pub fn poll(&self) -> Option<io::Result<()>> {
        crate::task::poll_result(
            &self.completed,
            "The encoding conversion ended without a result",
        )
    }

    /// 请求在下一个块边界或提交前取消；可继续 poll，等临时文件清理完成后关闭窗口。
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    /// 识别转码器实际响应的取消；并发发生的读写故障仍应报告给用户。
    pub fn is_cancellation(error: &io::Error) -> bool {
        error
            .get_ref()
            .is_some_and(|cause| cause.is::<TranscodeCancelled>())
    }
}

impl Drop for TranscodeTask {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn check_cancelled(cancelled: &AtomicBool) -> io::Result<()> {
    if cancelled.load(Ordering::Acquire) {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            TranscodeCancelled,
        ))
    } else {
        Ok(())
    }
}

fn validate_bom(encoding: TextEncoding, has_bom: bool) -> io::Result<()> {
    if has_bom && encoding.bom().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} has no byte order mark", encoding.name()),
        ));
    }
    Ok(())
}

/// 仅在整块编码失败时逐标量定位，使用源字节长度以保留非规范写法的边界。
fn encoding_error(
    source: TextEncoding,
    bytes: &[u8],
    mut position: u64,
    target: TextEncoding,
    error: io::Error,
) -> io::Error {
    let mut encoded = Vec::new();
    for unit in source.units(bytes) {
        let mut utf8 = [0; 4];
        if let Err(cause) = target.try_encode_into(unit.glyph.encode_utf8(&mut utf8), &mut encoded)
        {
            return io::Error::new(cause.kind(), format!("{cause} at document byte {position}"));
        }
        position += unit.bytes as u64;
    }
    error
}

fn write_copy(
    document: &Document,
    path: &Path,
    encoding: TextEncoding,
    has_bom: bool,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    check_cancelled(cancelled)?;
    validate_bom(encoding, has_bom)?;
    // 同源硬链接、符号链接及悬空链接也算已存在。提交操作再次原子检查，同时保护后来新建的文件。
    match fs::symlink_metadata(path) {
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "Choose a new filename for the encoded copy",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    document.validate()?;
    let ((), sync_result) = crate::storage::create_new_file(
        path,
        |file| write_encoded(document, file, encoding, has_bom, cancelled),
        |_| {
            document.validate()?;
            check_cancelled(cancelled)
        },
    )?;
    sync_result
}

/// 逐块校验并按目标编码写出快照，遇到取消或不可表示的字符时中止本次副本。
fn write_encoded(
    document: &Document,
    mut file: &fs::File,
    encoding: TextEncoding,
    has_bom: bool,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    if has_bom {
        file.write_all(encoding.bom())?;
    }
    let source_encoding = document.encoding();
    let swap_endian = matches!(
        (source_encoding, encoding),
        (TextEncoding::Utf16Le, TextEncoding::Utf16Be)
            | (TextEncoding::Utf16Be, TextEncoding::Utf16Le)
    );
    let mut position = 0;
    let mut source = vec![0; CHUNK_BYTES + SCALAR_LOOKAHEAD];
    let mut output = Vec::new();
    let mut validated = Instant::now();
    while position < document.len() {
        check_cancelled(cancelled)?;
        if validated.elapsed() >= VALIDATION_INTERVAL {
            document.validate()?;
            validated = Instant::now();
        }
        let end = document.read_scalar_block(position..document.len(), CHUNK_BYTES, &mut source)?;
        let bytes = &mut source[..end];
        // 原编码复制及两种 UTF-16 端序互转均可直接操作码元，避免在大文件中反复构造中间字符串。
        if source_encoding == encoding || swap_endian {
            if !source_encoding.is_valid(bytes) {
                source_encoding.decode_strict_at(bytes, position)?;
            }
            if swap_endian {
                for pair in bytes.as_chunks_mut::<2>().0 {
                    pair.swap(0, 1);
                }
            }
            file.write_all(bytes)?;
        } else {
            let decoded = source_encoding.decode_strict_at(bytes, position)?;
            if encoding == TextEncoding::Utf8 {
                file.write_all(decoded.as_bytes())?;
            } else {
                encoding
                    .try_encode_into(&decoded, &mut output)
                    .map_err(|error| {
                        encoding_error(source_encoding, bytes, position, encoding, error)
                    })?;
                file.write_all(&output)?;
            }
        }
        position += end as u64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EditSnapshot;

    #[test]
    fn transcoding_preserves_scalar_boundaries_and_uses_only_the_requested_bom() {
        let directory = tempfile::tempdir().unwrap();
        for source in [
            TextEncoding::Utf8,
            TextEncoding::Utf16Le,
            TextEncoding::Utf16Be,
        ] {
            // 补充字符的编码恰好跨过第一次分块边界。
            let mut text = "x".repeat(CHUNK_BYTES / source.unit_bytes() - 1);
            text.push_str("🌊中\r\n\r末行");
            let document = Document::Edited(EditSnapshot::new(&text, source, true));
            for target in [
                TextEncoding::Utf8,
                TextEncoding::Utf16Le,
                TextEncoding::Utf16Be,
            ] {
                for bom in [true, false] {
                    let path = directory
                        .path()
                        .join(format!("{source:?}-{target:?}-{bom}"));
                    write_copy(&document, &path, target, bom, &AtomicBool::new(false)).unwrap();
                    let bytes = fs::read(path).unwrap();
                    if bom {
                        assert!(bytes.starts_with(target.bom()));
                    }
                    let head = if bom { target.bom().len() } else { 0 };
                    assert_eq!(target.decode_strict(&bytes[head..]).unwrap(), text);
                }
            }
        }
    }

    #[test]
    fn conversion_errors_preserve_existing_files_and_discard_partial_output() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source");
        let target = directory.path().join("copy");
        let mut bytes = vec![0; CHUNK_BYTES + 2];
        bytes[..4].copy_from_slice(b"\xff\xfea\0");
        bytes.extend_from_slice(&[0x00, 0xdc]);
        fs::write(&source, &bytes).unwrap();
        let document = Document::open(&source).unwrap();
        let save = |cancelled| {
            write_copy(
                &document,
                &target,
                TextEncoding::Utf8,
                false,
                &AtomicBool::new(cancelled),
            )
        };
        let error = save(false).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(
            error
                .to_string()
                .ends_with(&format!("document byte {CHUNK_BYTES}"))
        );
        assert!(!target.exists());
        let cancelled = save(true).unwrap_err();
        assert_eq!(cancelled.kind(), io::ErrorKind::Interrupted);
        assert!(TranscodeTask::is_cancellation(&cancelled));
        let interrupted = io::Error::new(io::ErrorKind::Interrupted, cancelled.to_string());
        assert!(!TranscodeTask::is_cancellation(&interrupted));
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
        fs::write(&target, b"existing").unwrap();
        assert_eq!(
            save(false).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&target).unwrap(), b"existing");
        assert_eq!(fs::read(&source).unwrap(), bytes);
        let changed_destination = directory.path().join("another");
        fs::write(&source, b"external update").unwrap();
        let result = write_copy(
            &document,
            &changed_destination,
            TextEncoding::Utf16Be,
            true,
            &AtomicBool::new(false),
        );
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert!(!changed_destination.exists());
    }

    #[test]
    fn gb_transcode_keeps_alias_offsets_and_reports_the_unrepresentable_source_byte() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("encoded");
        let mut raw = vec![b'a'; CHUNK_BYTES - 1];
        // 第一块的最后一个字节属于四字节字符。后续两个欧元的宽度分别是一、二字节。
        raw.extend_from_slice(b"\x94\x39\xb0\x38\x80\xa2\xe3");
        let document =
            Document::Edited(EditSnapshot::from_bytes(&raw, TextEncoding::Gb18030, false).unwrap());
        let convert =
            |encoding, bom| write_copy(&document, &target, encoding, bom, &AtomicBool::new(false));
        assert_eq!(
            convert(TextEncoding::Gb18030, true).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        let error = convert(TextEncoding::Gbk, false).unwrap_err();
        assert!(
            error
                .to_string()
                .contains(&format!("document byte {}", CHUNK_BYTES - 1))
        );
        assert!(!target.exists());
        convert(TextEncoding::Gb18030, false).unwrap();
        assert_eq!(fs::read(target).unwrap(), raw);
        let path = dir.path().join("unicode");
        write_copy(
            &document,
            &path,
            TextEncoding::Utf8,
            true,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(fs::read_to_string(&path).unwrap().ends_with("🌊€€"));
        let unicode = Document::open(&path).unwrap();
        let other = dir.path().join("back-to-gb18030");
        write_copy(
            &unicode,
            &other,
            TextEncoding::Gb18030,
            false,
            &AtomicBool::new(false),
        )
        .unwrap();
        let encoded = fs::read(other).unwrap();
        assert_eq!(
            &encoded[CHUNK_BYTES - 1..CHUNK_BYTES + 3],
            b"\x94\x39\xb0\x38"
        );
        assert!(
            TextEncoding::Gb18030
                .decode_strict(&encoded)
                .unwrap()
                .ends_with("🌊€€")
        );
    }
}
