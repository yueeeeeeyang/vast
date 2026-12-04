//! 仅在方法签名或消息方括号中识别 Objective-C 选择子，不把普通标签和三元表达式当成方法。
#[derive(Clone, Default)]
pub(super) struct ObjcNames {
    signature: Signature,
    brackets: u64,
    preceding_receiver: bool,
}

#[derive(Clone, Copy, Default)]
enum Signature {
    #[default]
    None,
    Sign,
    ReturnType(u64),
    FirstSelector,
    Parameters,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Selector {
    pub(super) declared: bool,
    before_colon: bool,
    before_closing_bracket: bool,
}

impl Selector {
    pub(super) fn ends_at(self, next: Option<u8>) -> bool {
        self.declared
            || (self.before_colon && next == Some(b':'))
            || (self.before_closing_bracket && next == Some(b']'))
    }
}

impl ObjcNames {
    /// 方法以行首的 +/- 和括号内返回类型开始，声明分号或实现体左花括号结束参数段。
    pub(super) fn punctuation(&mut self, byte: u8, line_start: bool) {
        use Signature::*;
        self.signature = match (self.signature, byte) {
            (_, b'+' | b'-') if line_start => Sign,
            (Sign, b'(') => ReturnType(1),
            (ReturnType(n), b'(') => ReturnType(n + 1),
            (ReturnType(1), b')') => FirstSelector,
            (ReturnType(n), b')') => ReturnType(n - 1),
            (Sign | FirstSelector, _) | (_, b';' | b'{' | b'}') => None,
            (state, _) => state,
        };
        match byte {
            b'[' => self.brackets += 1,
            b']' => self.brackets = self.brackets.saturating_sub(1),
            _ => {}
        }
        self.preceding_receiver = matches!(byte, b']' | b')' | b'"' | b'\'' | b'0'..=b'9');
    }

    /// 记录名称前是否已有接收者，以区分 [obj name] 和 array[name]。
    pub(super) fn word(&mut self) -> Selector {
        let declared = matches!(self.signature, Signature::FirstSelector);
        if declared {
            self.signature = Signature::Parameters;
        } else if matches!(self.signature, Signature::Sign) {
            self.signature = Signature::None;
        }
        let message = self.brackets != 0 && self.preceding_receiver;
        self.preceding_receiver = true;
        Selector {
            declared,
            before_colon: message || matches!(self.signature, Signature::Parameters),
            before_closing_bracket: message,
        }
    }
}
