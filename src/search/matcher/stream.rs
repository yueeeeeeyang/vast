//! 跨任意块的 Thompson 状态机。优先级沿用编译器给出的分支顺序，只保留每个状态的首个起点。

use std::{io, ops::Range};

use regex_automata::{
    nfa::thompson::{NFA, State},
    util::primitives::StateID,
};

use super::Window;

pub(super) enum Step {
    Found(Range<u64>),
    NextLine(u64),
    Done,
}

#[derive(Clone, Copy)]
struct Thread {
    id: StateID,
    start: u64,
}

pub(super) struct Machine<'a> {
    nfa: &'a NFA,
    seeds: Vec<Thread>,
    stack: Vec<Thread>,
    visited: Vec<bool>,
    touched: Vec<usize>,
}

impl<'a> Machine<'a> {
    pub(super) fn new(nfa: &'a NFA) -> Self {
        Self {
            nfa,
            seeds: Vec::new(),
            stack: Vec::new(),
            visited: vec![false; nfa.states().len()],
            touched: Vec::new(),
        }
    }

    /// 查找首个左优先匹配。在高优先级的较长候选耗尽前，较短匹配留作退路。
    pub(super) fn next(
        &mut self,
        window: &mut Window<'_>,
        mut at: u64,
        progress: &mut impl FnMut(u64) -> bool,
    ) -> io::Result<Step> {
        self.seeds.clear();
        let mut best = None;
        let mut transitions = 0u32;
        if !window.ensure(at, progress)? {
            return Ok(Step::Done);
        }
        let mut local = window.local_offset(at);
        let mut limit = window.local_offset(window.core_end);
        loop {
            if local == limit && window.core_end < window.document_len() {
                let next = window.core_end;
                if !window.ensure(next, progress)? {
                    return Ok(Step::Done);
                }
                local = window.local_offset(next);
                limit = window.local_offset(window.core_end);
            }
            // 只有标量边界能产生新的候选和完整命中。续字节共享该标量的文档起点。
            at = window.source_offset(local);
            let byte = window.bytes.get(local).copied();
            // 新起点排在已有候选之后，UTF-8 续字节处不允许发布空匹配。
            if best.is_none() && !matches!(byte, Some(0x80..=0xbf)) {
                self.seeds.push(Thread {
                    id: self.nfa.start_anchored(),
                    start: at,
                });
            }
            self.stack.extend(self.seeds.drain(..).rev());
            while let Some(thread) = self.stack.pop() {
                transitions = transitions.wrapping_add(1);
                if transitions.is_multiple_of(64 * 1024) && !window.report(at, progress)? {
                    return Ok(Step::Done);
                }
                let index = thread.id.as_usize();
                if self.visited[index] {
                    continue;
                }
                self.visited[index] = true;
                self.touched.push(index);
                let with_id = |id| Thread { id, ..thread };
                let next = match self.nfa.state(thread.id) {
                    State::Match { .. } => {
                        best = Some(thread.start..at);
                        self.stack.clear();
                        break;
                    }
                    State::Fail => None,
                    State::Look { look, next } => {
                        if self.nfa.look_matcher().matches(*look, &window.bytes, local) {
                            self.stack.push(with_id(*next));
                        }
                        None
                    }
                    State::Capture { next, .. } => {
                        self.stack.push(with_id(*next));
                        None
                    }
                    State::Union { alternates } => {
                        self.stack
                            .extend(alternates.iter().rev().copied().map(with_id));
                        None
                    }
                    State::BinaryUnion { alt1, alt2 } => {
                        self.stack.push(with_id(*alt2));
                        self.stack.push(with_id(*alt1));
                        None
                    }
                    State::ByteRange { trans } => {
                        byte.filter(|&b| trans.matches_byte(b)).map(|_| trans.next)
                    }
                    State::Sparse(trans) => byte.and_then(|b| trans.matches_byte(b)),
                    State::Dense(trans) => byte.and_then(|b| trans.matches_byte(b)),
                };
                if let Some(id) = next {
                    self.seeds.push(with_id(id));
                }
            }
            for id in self.touched.drain(..) {
                self.visited[id] = false;
            }
            if byte.is_none() || best.is_some() && self.seeds.is_empty() {
                return Ok(best.map_or(Step::Done, Step::Found));
            }
            if window.line_batches && byte == Some(b'\n') {
                // 本模式绝不消费 LF，长行结束时可以恢复整块快扫。
                return Ok(Step::NextLine(window.source_offset(local + 1)));
            }
            local += 1;
        }
    }
}
