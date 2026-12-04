use super::SyntaxKind;

/// 只有 TS/TSX 将类型关键字和类型运算符作为保留拼写；JS 中的同名标识符仍可调用。
pub(super) fn word_kind(word: &[u8], typed: bool) -> Option<SyntaxKind> {
    use SyntaxKind::{Keyword, Literal, Type};
    Some(match word {
        b"true" | b"false" | b"null" | b"undefined" | b"NaN" | b"Infinity" => Literal,
        b"async" | b"await" | b"break" | b"case" | b"catch" | b"class" | b"const" | b"continue"
        | b"debugger" | b"default" | b"delete" | b"do" | b"else" | b"export" | b"extends"
        | b"finally" | b"for" | b"from" | b"function" | b"get" | b"if" | b"import" | b"in"
        | b"instanceof" | b"let" | b"new" | b"of" | b"return" | b"set" | b"static" | b"super"
        | b"switch" | b"this" | b"throw" | b"try" | b"typeof" | b"var" | b"void" | b"while"
        | b"with" | b"yield" | b"as" => Keyword,
        b"Array" | b"Boolean" | b"Date" | b"Error" | b"Map" | b"Number" | b"Object"
        | b"Promise" | b"RegExp" | b"Set" | b"String" | b"Symbol" => Type,
        b"any" | b"bigint" | b"boolean" | b"never" | b"number" | b"object" | b"string"
        | b"symbol" | b"unknown"
            if typed =>
        {
            Type
        }
        b"abstract" | b"asserts" | b"declare" | b"enum" | b"implements" | b"infer"
        | b"interface" | b"is" | b"keyof" | b"module" | b"namespace" | b"override" | b"private"
        | b"protected" | b"public" | b"readonly" | b"satisfies" | b"type" | b"unique"
            if typed =>
        {
            Keyword
        }
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Number {
    Zero,
    Decimal,
    Fraction,
    ExponentStart,
    Exponent,
    Binary,
    Octal,
    Hex,
    BigInt,
}

impl Number {
    /// 进制、指数、分隔符和 BigInt 后缀各自只延续当前字面量。
    pub(super) fn next(self, byte: u8) -> Option<Self> {
        use Number::*;
        Some(match (self, byte) {
            (Zero, b'X' | b'x') => Hex,
            (Zero, b'O' | b'o') => Octal,
            (Zero, b'B' | b'b') => Binary,
            (Zero | Decimal, b'0'..=b'9' | b'_') => Decimal,
            (Zero | Decimal, b'.') => Fraction,
            (Fraction, b'0'..=b'9' | b'_') => Fraction,
            (Zero | Decimal | Fraction, b'E' | b'e') => ExponentStart,
            (ExponentStart, b'+' | b'-') | (ExponentStart | Exponent, b'0'..=b'9' | b'_') => {
                Exponent
            }
            (Hex, _) if byte.is_ascii_hexdigit() || byte == b'_' => Hex,
            (Binary, b'0' | b'1' | b'_') => Binary,
            (Octal, b'0'..=b'7' | b'_') => Octal,
            (Zero | Decimal | Hex | Octal | Binary, b'n') => BigInt,
            _ => return None,
        })
    }
}
