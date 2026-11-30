//! 只在正则引擎需要时解码当前窗口。迭代、回读与取消始终使用原文档的字节位置。
use std::{
    io,
    time::{Duration, Instant},
};

use crate::{document::Document, encoding::mapped::ChunkMap, position::DocumentOffset};

const CONTEXT: u64 = 4;

pub(super) struct Window<'a> {
    document: &'a Document,
    pub(super) bytes: Vec<u8>,
    pub(super) base: u64,
    pub(super) core_start: u64,
    pub(super) core_end: u64,
    pub(super) after_newline: Option<u64>,
    pub(super) line_batches: bool,
    pub(super) gb_filter: Option<&'a memchr::memmem::Finder<'static>>,
    pub(super) skipped: bool,
    decoded: Option<Decoded>,
    block: usize,
    ahead: usize,
    high_water: u64,
    last_check: Instant,
}

#[derive(Default)]
struct Decoded {
    raw: Vec<u8>,
    map: ChunkMap,
}

impl<'a> Window<'a> {
    pub(super) fn new(
        document: &'a Document,
        block: usize,
        ahead: usize,
        line_batches: bool,
        decode: bool,
    ) -> Self {
        Self {
            document,
            bytes: Vec::new(),
            base: 0,
            core_start: u64::MAX,
            core_end: 0,
            after_newline: None,
            decoded: decode.then(Decoded::default),
            block,
            ahead,
            line_batches,
            gb_filter: None,
            skipped: false,
            high_water: 0,
            last_check: Instant::now(),
        }
    }

    pub(super) fn document_len(&self) -> u64 {
        self.document.len()
    }

    /// 若起点落在标量内部，从下一个完整标量开始。UTF-8 和原字节字面量保持直接偏移。
    #[inline]
    pub(super) fn local_offset(&self, source: u64) -> usize {
        let delta = (source - self.base) as usize;
        self.decoded
            .as_ref()
            .map_or(delta, |decoded| decoded.map.ceil(delta))
    }

    #[inline]
    pub(super) fn source_offset(&self, local: usize) -> u64 {
        self.base
            + self
                .decoded
                .as_ref()
                .map_or(local as u64, |decoded| decoded.map.source(local) as u64)
    }

    /// 保留足够的前后文供正则判断单词边界、CRLF 与文档起止；块缝不充当 EOF。
    pub(super) fn ensure(
        &mut self,
        at: u64,
        progress: &mut impl FnMut(u64) -> bool,
    ) -> io::Result<bool> {
        if self.core_start <= at
            && (at < self.core_end || self.core_end == self.document.len() && at == self.core_end)
        {
            return Ok(true);
        }
        if !self.report(at, progress)? {
            return Ok(false);
        }
        self.core_start = at;
        self.core_end = self
            .document
            .len()
            .min(at.saturating_add(self.block as u64));
        if let Some(decoded) = &mut self.decoded {
            let encoding = self.document.encoding();
            // GB 的两字节首尾可能均为高位字节，不能仅看相邻几个字节来推断相位。
            // 顺序扫描复用上个窗口的字符边界，远端起始位置才需要查询文档检查点。
            let ratio = if encoding.is_gb() { 4 } else { 2 };
            let prior = at.saturating_sub(CONTEXT * ratio);
            let next_base = if !encoding.is_gb() {
                prior & !1
            } else if (self.base..self.base + decoded.raw.len().saturating_sub(3) as u64)
                .contains(&prior)
            {
                let delta = (prior - self.base) as usize;
                let aligned = if self.skipped {
                    encoding.unit_start(&decoded.raw, delta)
                } else {
                    decoded.map.floor_source(delta)
                };
                self.base + aligned as u64
            } else {
                let high_water = self.high_water;
                match self
                    .document
                    .scalar_start_cancellable(prior, || progress(high_water))
                {
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => return Ok(false),
                    result => result?,
                }
            };
            let end = self
                .core_end
                .saturating_add(ratio * (self.ahead as u64 + CONTEXT) + 4)
                .saturating_add(1)
                & !1;
            let end = end.min(self.document.len());
            read_overlap(self.document, self.base, next_base, end, &mut decoded.raw)?;
            self.base = next_base;
            // 查询的每个标量都有唯一原字节写法时，缺少字节候选的整块无需解码；
            // 找到候选的块仍在完整 UTF-8 窗口中验证，尾字节不会产生误命中。
            self.skipped = self
                .gb_filter
                .is_some_and(|finder| finder.find(&decoded.raw).is_none());
            if self.skipped {
                return Ok(true);
            }
            // 非法源序列与文件中原本就写入的 U+FFFD 保持可区分。
            decoded.map.decode(
                self.document.encoding(),
                &decoded.raw,
                &mut self.bytes,
                0xff,
            );
            self.core_end = self.source_offset(self.local_offset(self.core_end));
        } else {
            let next_base = at.saturating_sub(CONTEXT);
            let end = self
                .document
                .len()
                .min(self.core_end.saturating_add(self.ahead as u64 + CONTEXT));
            read_overlap(self.document, self.base, next_base, end, &mut self.bytes)?;
            self.base = next_base;
        }
        if self.line_batches {
            let left = self.local_offset(at);
            let right = self.local_offset(self.core_end);
            self.after_newline = memchr::memrchr(b'\n', &self.bytes[left..right])
                .map(|pos| self.source_offset(left + pos + 1));
        }
        Ok(true)
    }

    /// 回读消除贪婪歧义时进度仍单调，文件身份核对频率独立于命中密度。
    pub(super) fn report(
        &mut self,
        at: u64,
        progress: &mut impl FnMut(u64) -> bool,
    ) -> io::Result<bool> {
        self.high_water = self.high_water.max(at);
        if !progress(self.high_water) {
            return Ok(false);
        }
        if self.last_check.elapsed() >= Duration::from_millis(100) {
            self.document.validate()?;
            self.last_check = Instant::now();
        }
        Ok(true)
    }
}

/// 复用原始窗口重叠部分；顺序全扫时磁盘读请求首尾相接。
fn read_overlap(
    document: &Document,
    old_base: u64,
    base: u64,
    end: u64,
    buffer: &mut Vec<u8>,
) -> io::Result<()> {
    let previous_end = old_base + buffer.len() as u64;
    let retained = if (old_base..previous_end).contains(&base) {
        let from = (base - old_base) as usize;
        let count = (previous_end.min(end) - base) as usize;
        buffer.copy_within(from..from + count, 0);
        count
    } else {
        0
    };
    buffer.resize((end - base) as usize, 0);
    document.read_exact(
        DocumentOffset(base + retained as u64),
        &mut buffer[retained..],
    )
}
