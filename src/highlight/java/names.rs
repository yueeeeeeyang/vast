//! 以声明关键字、成员访问和调用标点区分 Java 名称，同一规则也适用于尚未保存的编辑快照。

use super::{SyntaxKind, identifier_start};
use crate::highlight::word::WordPrefix;
use std::ops::Range;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum NameContext {
    #[default]
    Ordinary,
    Member,
    DeclaredType,
    TypePath,
    Namespace,
}

impl NameContext {
    /// new、注解和包导入允许用点限定类型；其他点后的名字通常是成员。
    pub(super) fn after_dot(self) -> Self {
        match self {
            Self::TypePath | Self::Namespace => self,
            _ => Self::Member,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Word {
    // 延迟确认方法所需的只有位置和名称特征，原文只保留到最长关键字。
    prefix: WordPrefix<{ b"synchronized".len() }>,
    pub(super) len: u64,
    starts_upper: bool,
    has_lower: bool,
    pub(super) after_non_hyphen: bool,
}

impl Word {
    pub(super) fn after_non() -> Self {
        Self {
            after_non_hyphen: true,
            ..Self::default()
        }
    }

    pub(super) fn spelling(&self) -> Option<&[u8]> {
        self.prefix.as_bytes()
    }

    pub(super) fn extend(&mut self, block: &[u8]) {
        if self.len == 0
            && let Some(first) = block.first()
        {
            self.starts_upper = first.is_ascii_uppercase();
        }
        if self.starts_upper && !self.has_lower {
            self.has_lower = block.iter().any(u8::is_ascii_lowercase);
        }
        self.prefix.extend(block);
        self.len += block.len() as u64;
    }

    /// 依据后继标点确定这个名字的类别，并保存下一个词所需的声明语境。
    /// next 为空表示到达文件末尾或用尽前看预算，返回值用于接续超长名字。
    pub(super) fn finish(
        &self,
        end: u64,
        next: Option<u8>,
        context: &mut NameContext,
        emit: &mut impl FnMut(Range<u64>, SyntaxKind),
    ) -> Option<SyntaxKind> {
        use NameContext::*;
        use SyntaxKind::{Function, Keyword, Property, Type};
        let spelling = self.spelling();
        let (kind, following) = match spelling.and_then(reserved_word) {
            Some(kind) => {
                let following = match spelling {
                    Some(b"class" | b"interface" | b"enum") if *context != Member => DeclaredType,
                    Some(b"new" | b"extends" | b"implements" | b"instanceof" | b"throws") => {
                        TypePath
                    }
                    Some(b"import" | b"package") => Namespace,
                    Some(b"static") if *context == Namespace => Namespace,
                    _ => Ordinary,
                };
                (Some(kind), following)
            }
            _ if spelling.is_some_and(contextual_keyword)
                && *context != Member
                && next != Some(b'(') =>
            {
                let following = match spelling {
                    Some(b"record") => DeclaredType,
                    Some(b"permits") => TypePath,
                    _ => Ordinary,
                };
                (Some(Keyword), following)
            }
            _ => {
                let qualified = next == Some(b'.');
                let conventional_type = self.starts_upper && (self.has_lower || self.len == 1);
                let kind = match *context {
                    DeclaredType => Some(Type),
                    TypePath if !qualified || self.starts_upper => Some(Type),
                    TypePath => None,
                    _ if next == Some(b'(') => Some(Function),
                    _ if conventional_type => Some(Type),
                    Member => Some(Property),
                    _ if self.starts_upper
                        && (qualified
                            || next.is_some_and(identifier_start)
                            || matches!(next, Some(b'<' | b'['))) =>
                    {
                        Some(Type)
                    }
                    _ => None,
                };
                let following = if qualified && *context == TypePath {
                    TypePath
                } else if qualified
                    && !self.starts_upper
                    && (*context == Namespace
                        || matches!(
                            spelling,
                            Some(b"java" | b"javax" | b"org" | b"com" | b"net")
                        ))
                {
                    Namespace
                } else {
                    Ordinary
                };
                (kind, following)
            }
        };
        *context = following;
        if let Some(kind) = kind {
            let len = if self.after_non_hyphen && spelling == Some(b"sealed") {
                b"non-sealed".len() as u64
            } else {
                self.len
            };
            emit(end - len..end, kind);
        }
        kind
    }
}

fn reserved_word(word: &[u8]) -> Option<SyntaxKind> {
    Some(match word {
        b"false" | b"true" | b"null" => SyntaxKind::Literal,
        b"boolean" | b"byte" | b"char" | b"double" | b"float" | b"int" | b"long" | b"short"
        | b"void" => SyntaxKind::Type,
        b"abstract" | b"assert" | b"break" | b"case" | b"catch" | b"class" | b"const"
        | b"continue" | b"default" | b"do" | b"else" | b"enum" | b"extends" | b"final"
        | b"finally" | b"for" | b"goto" | b"if" | b"implements" | b"import" | b"instanceof"
        | b"interface" | b"native" | b"new" | b"package" | b"private" | b"protected"
        | b"public" | b"return" | b"static" | b"strictfp" | b"super" | b"switch"
        | b"synchronized" | b"this" | b"throw" | b"throws" | b"transient" | b"try"
        | b"volatile" | b"while" | b"_" => SyntaxKind::Keyword,
        _ => return None,
    })
}

fn contextual_keyword(word: &[u8]) -> bool {
    matches!(
        word,
        b"exports"
            | b"module"
            | b"open"
            | b"opens"
            | b"permits"
            | b"provides"
            | b"record"
            | b"requires"
            | b"sealed"
            | b"to"
            | b"transitive"
            | b"uses"
            | b"var"
            | b"when"
            | b"with"
            | b"yield"
    )
}
