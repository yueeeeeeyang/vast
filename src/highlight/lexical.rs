//! 跨分块保存常见词元的最小状态，检查点不持有输入文本。
use memchr::memmem;

/// 输入从块注释的起始标记之后开始；保留块尾星号以识别横跨两块的结束标记。
pub(super) fn block_comment(bytes: &[u8], star: &mut bool) -> (usize, bool) {
    if *star && bytes.first() == Some(&b'/') {
        return (1, true);
    }
    if let Some(end) = memmem::find(bytes, b"*/") {
        (end + 2, true)
    } else {
        *star = bytes.last() == Some(&b'*');
        (bytes.len(), false)
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Quoted {
    quote: u8,
    escaped: bool,
    after_cr: bool,
}

impl Quoted {
    pub(super) fn new(quote: u8) -> Self {
        Self {
            quote,
            escaped: false,
            after_cr: false,
        }
    }

    /// 返回字符串正文消费的长度和结束标志。CSS 允许转义换行，Go 普通字面量在换行处恢复。
    pub(super) fn consume(&mut self, bytes: &[u8], allow_line_continuation: bool) -> (usize, bool) {
        for (index, &byte) in bytes.iter().enumerate() {
            if self.after_cr {
                self.after_cr = false;
                if byte == b'\n' {
                    continue;
                }
            }
            if matches!(byte, b'\r' | b'\n') || (allow_line_continuation && byte == 0x0c) {
                if !allow_line_continuation || !self.escaped {
                    return (index, true);
                }
                self.after_cr = byte == b'\r';
            } else if !self.escaped && byte == self.quote {
                return (index + 1, true);
            }
            self.escaped = !self.escaped && byte == b'\\';
        }
        (bytes.len(), false)
    }
}

/// 每层只保存两种容器类型；超过跟踪深度时保留计数，离开深层后仍可恢复外层状态。
#[derive(Clone, Copy, Default, Debug)]
pub(super) struct ContainerKinds {
    bits: u64,
    depth: u64,
}

impl ContainerKinds {
    pub(super) fn push(&mut self, flag: bool) {
        if self.depth < u64::from(u64::BITS) {
            let bit = 1 << self.depth;
            if flag {
                self.bits |= bit;
            } else {
                self.bits &= !bit;
            }
        }
        self.depth += 1;
    }

    pub(super) fn pop(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    pub(super) fn is_empty(self) -> bool {
        self.depth == 0
    }

    pub(super) fn flag(self) -> bool {
        (1..=u64::from(u64::BITS)).contains(&self.depth) && self.bits & (1 << (self.depth - 1)) != 0
    }
}
