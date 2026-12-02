//! 连续双字节中文可同时满足两种错开一字节的划分。只使用已证明的边界，远跳不猜奇偶。
use crate::{encoding::TextEncoding, position::NavigationIssue};
use std::{io, sync::Mutex};

pub(crate) const STRIDE: usize = 64 * 1024;
const LOCAL_PROBES: [usize; 2] = [192, 32 * 1024];
const LINE_LOOKBACK: usize = 1024 * 1024;
const LOOKAHEAD: usize = 4;

/// 每个已扫过的 64 KiB 仅保存块起点向前到字符起点的距离，首块隐含为零。
#[derive(Default)]
pub(crate) struct GbBoundaries(Mutex<Vec<u8>>);

impl GbBoundaries {
    fn table(&self) -> io::Result<std::sync::MutexGuard<'_, Vec<u8>>> {
        self.0
            .lock()
            .map_err(|_| io::Error::other("The character boundary index is unavailable"))
    }

    /// 返回不超过目标的最近检查点所属块及该块起点所在字符的实际起点。
    pub(crate) fn nearest(&self, at: u64) -> io::Result<(u64, u64)> {
        let table = self.table()?;
        let block = (at / STRIDE as u64).min(table.len() as u64);
        let base = block * STRIDE as u64;
        let distance = block.checked_sub(1).map_or(0, |i| table[i as usize]);
        Ok((base, base - u64::from(distance)))
    }

    /// 并行索引与搜索可重复确认同一块。只发布连续前缀，持锁期间没有读盘或解码。
    pub(crate) fn publish(&self, at: u64, floor: u64) -> io::Result<()> {
        if at > 0 && at.is_multiple_of(STRIDE as u64) {
            let mut table = self.table()?;
            if at / STRIDE as u64 == table.len() as u64 + 1 {
                debug_assert!(at - floor < LOOKAHEAD as u64);
                table.push((at - floor) as u8);
            }
        }
        Ok(())
    }

    /// 在行索引已读取的缓冲内补充字节边界，无额外磁盘读取。返回可以严格验证的完整前缀长度。
    pub(crate) fn index_chunk(
        &self,
        encoding: TextEncoding,
        bytes: &[u8],
        first: u64,
        end: u64,
    ) -> io::Result<usize> {
        let mut start = 0;
        let mut block = first - first % STRIDE as u64;
        loop {
            let next = block.saturating_add(STRIDE as u64).min(end);
            let at = (next - first) as usize;
            start += encoding.unit_start(&bytes[start..], at - start);
            self.publish(next, first + start as u64)?;
            if next == end {
                return Ok(start);
            }
            block = next;
        }
    }

    /// 先检查附近分隔符；若起点未知，至多四种可能的初始状态给出同一答案即可安全采用。
    /// 屏幕导航只允许读取目标附近或一个已索引块。后台调用可继续分块推进，块间响应取消。
    pub(super) fn resolve(
        &self,
        encoding: TextEncoding,
        at: u64,
        mut read: impl FnMut(u64, usize) -> io::Result<Vec<u8>>,
        background: bool,
        mut keep_going: impl FnMut() -> bool,
    ) -> io::Result<u64> {
        let mut check_cancelled = || {
            if keep_going() {
                Ok(())
            } else {
                Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "Character lookup cancelled",
                ))
            }
        };
        for size in LOCAL_PROBES {
            check_cancelled()?;
            let base = at.saturating_sub(size as u64);
            let index = (at - base) as usize;
            let bytes = read(base, index + LOOKAHEAD)?;
            if let Some(start) = local_floor(encoding, &bytes, index, base == 0) {
                return Ok(base + start as u64);
            }
        }
        let (mut block, mut start) = self.nearest(at)?;
        if at - block >= STRIDE as u64 {
            // 日志中的长字段可能包含几百 KiB 连续中文。再有界地寻找一次前一条记录，
            // 即使全局索引尚未到达该区域，也能从行首恢复；全文件为歧义字节时仍保持预算。
            check_cancelled()?;
            let base = at.saturating_sub(LINE_LOOKBACK as u64);
            let local = (at - base) as usize;
            let bytes = read(base, local + LOOKAHEAD)?;
            let prefix = &bytes[..local];
            let separator =
                memchr::memrchr3(b'\n', b'\r', b' ', prefix).or_else(|| memchr::memrchr(0, prefix));
            if let Some(first) = separator.map(|i| i + 1).or((base == 0).then_some(0)) {
                return Ok(
                    base + (first + encoding.unit_start(&bytes[first..], local - first)) as u64
                );
            }
            if !background {
                let checkpoint = at - at % STRIDE as u64;
                return Err(NavigationIssue::PendingGbBoundary(checkpoint).into());
            }
        }
        loop {
            check_cancelled()?;
            let next = block.saturating_add(STRIDE as u64).min(at);
            let index = (next - start) as usize;
            let bytes = read(start, index + LOOKAHEAD)?;
            let floor = start + encoding.unit_start(&bytes, index) as u64;
            self.publish(next, floor)?;
            if next == at {
                return Ok(floor);
            }
            block = next;
            start = floor;
        }
    }
}

fn local_floor(encoding: TextEncoding, bytes: &[u8], at: usize, from_start: bool) -> Option<usize> {
    // 这些 ASCII 字节绝不会是 GB 字符的后继字节。相邻的两个 ASCII 字节也不会同属一个字符。
    let sync = (0..=at).rev().find(|&i| {
        bytes.get(i).is_some_and(|&b| {
            matches!(b, 0..=0x2f | 0x3a..=0x3f | 0x7f)
                || (b.is_ascii() && i > 0 && bytes[i - 1].is_ascii())
        })
    });
    if let Some(start) = sync {
        return Some(start + encoding.unit_start(&bytes[start..], at - start));
    }
    let floor = encoding.unit_start(bytes, at);
    if from_start {
        return Some(floor);
    }
    (1..LOOKAHEAD)
        .all(|start| start + encoding.unit_start(&bytes[start..], at - start) == floor)
        .then_some(floor)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        document::{Document, PageCache},
        line_index::LineIndex,
    };
    use std::{io::Write, sync::Arc};

    #[cfg(unix)]
    #[test]
    fn nonblocking_io_in_a_boundary_probe_preserves_the_os_error() {
        use std::{io::Read, os::unix::net::UnixStream};

        let (mut reader, _writer) = UnixStream::pair().unwrap();
        reader.set_nonblocking(true).unwrap();
        let error = GbBoundaries::default()
            .resolve(
                TextEncoding::Gbk,
                STRIDE as u64,
                |_, size| {
                    let mut bytes = vec![0; size];
                    reader.read_exact(&mut bytes)?;
                    Ok(bytes)
                },
                false,
                || true,
            )
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert!(error.raw_os_error().is_some());
        assert_eq!(NavigationIssue::cause(&error), None);
    }

    #[test]
    fn ambiguous_runs_wait_for_real_checkpoints_and_support_cancellation() {
        for encoding in [TextEncoding::Gbk, TextEncoding::Gb18030] {
            let mut file = tempfile::NamedTempFile::new().unwrap();
            file.write_all(b"\n").unwrap();
            let body = [0xb0, 0xa1].repeat(1024 * 1024);
            file.write_all(&body).unwrap();
            file.write_all(b"\r\n").unwrap();
            let document =
                Arc::new(Document::open_with_encoding(file.path(), Some(encoding)).unwrap());
            let mut cache = PageCache::new(document.clone());
            let inside = STRIDE as u64 * 24 + 2;
            let pending = cache.gb_scalar_start(inside).unwrap_err();
            assert_eq!(pending.kind(), io::ErrorKind::WouldBlock);
            assert_eq!(
                NavigationIssue::cause(&pending),
                Some(NavigationIssue::PendingGbBoundary(STRIDE as u64 * 24))
            );
            assert_eq!(
                document
                    .scalar_start_cancellable(inside, || false)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::Interrupted
            );
            assert_eq!(cache.gb_scalar_start(1).unwrap(), 1);
            let index = LineIndex::default();
            while index.scanned() < inside {
                index.scan_next(&document).unwrap();
            }
            assert_eq!(cache.gb_scalar_start(inside).unwrap(), inside - 1);
            assert_eq!(cache.gb_scalar_start(inside + 1).unwrap(), inside + 1);
            while index.scanned() < document.len() {
                index.scan_next(&document).unwrap();
            }
            assert_eq!(index.line_count(), Some(3));
            assert!(!index.file_format(encoding, false).has_invalid_encoding);
        }
    }

    #[test]
    fn local_boundaries_agree_with_decoding_from_the_file_start() {
        for encoding in [TextEncoding::Gbk, TextEncoding::Gb18030] {
            // 混入非法序列、连续双字节、ASCII 尾字节和四字节的数字。随机窗口不可把残缺字符当作新行首。
            let alphabet = [
                0x81, 0xa0, 0xfe, 0x80, b'7', b'0', b'A', b'~', b' ', 0x7f, 0xff,
            ];
            let mut state = 12345u32;
            let bytes: Vec<_> = (0..4096)
                .map(|_| {
                    state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                    alphabet[(state >> 16) as usize % alphabet.len()]
                })
                .collect();
            let mut expected = vec![0; bytes.len()];
            let mut p = 0;
            while p < bytes.len() {
                let end = p + encoding.first_unit(&bytes[p..]).bytes;
                expected[p..end].fill(p);
                p = end;
            }
            for start in 0..bytes.len() - 20 {
                let at = start + 13;
                if let Some(floor) = local_floor(encoding, &bytes[start..at + 4], 13, start == 0) {
                    assert_eq!(start + floor, expected[at]);
                }
            }
        }
    }
}
