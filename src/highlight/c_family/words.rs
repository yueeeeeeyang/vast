use super::super::{SyntaxKind, SyntaxLanguage};

/// 标识符区分大小写；共享头文件同时接受 C++ 和 Objective-C 的声明形式。
pub(super) fn declares_type(word: &[u8], language: SyntaxLanguage) -> bool {
    match word {
        b"struct" | b"enum" | b"union" => true,
        b"class" | b"typename" | b"concept" => {
            matches!(language, SyntaxLanguage::Cpp | SyntaxLanguage::CHeader)
        }
        b"@class" | b"@interface" | b"@implementation" | b"@protocol" => {
            matches!(
                language,
                SyntaxLanguage::ObjectiveC | SyntaxLanguage::CHeader
            )
        }
        _ => false,
    }
}

/// 返回完整词的语言类别；普通名称留给扫描器按声明或调用上下文判定。
pub(super) fn classify(word: &[u8], language: SyntaxLanguage) -> Option<SyntaxKind> {
    use SyntaxKind::{Keyword, Literal, Type};
    let cpp = matches!(language, SyntaxLanguage::Cpp | SyntaxLanguage::CHeader);
    let objc = matches!(
        language,
        SyntaxLanguage::ObjectiveC | SyntaxLanguage::CHeader
    );
    Some(match word {
        b"auto" | b"break" | b"case" | b"const" | b"continue" | b"default" | b"do" | b"else"
        | b"extern" | b"for" | b"goto" | b"if" | b"inline" | b"register" | b"return"
        | b"sizeof" | b"static" | b"switch" | b"typedef" | b"volatile" | b"while" | b"alignas"
        | b"alignof" | b"constexpr" | b"static_assert" | b"thread_local" => Keyword,
        _ if declares_type(word, language) => Keyword,
        b"bool" | b"char" | b"double" | b"float" | b"int" | b"long" | b"short" | b"signed"
        | b"unsigned" | b"void" | b"wchar_t" | b"char8_t" | b"char16_t" | b"char32_t"
        | b"size_t" | b"ptrdiff_t" | b"intptr_t" | b"uintptr_t" | b"intmax_t" | b"uintmax_t"
        | b"int8_t" | b"int16_t" | b"int32_t" | b"int64_t" | b"uint8_t" | b"uint16_t"
        | b"uint32_t" | b"uint64_t" | b"va_list" | b"FILE" => Type,
        b"true" | b"false" | b"nullptr" | b"NULL" => Literal,
        b"restrict" | b"typeof" | b"typeof_unqual" | b"_Alignas" | b"_Alignof" | b"_Atomic"
        | b"_Generic" | b"_Noreturn" | b"_Static_assert" | b"_Thread_local"
            if language != SyntaxLanguage::Cpp =>
        {
            Keyword
        }
        b"_Bool" | b"_BitInt" | b"_Complex" | b"_Imaginary" | b"_Decimal32" | b"_Decimal64"
        | b"_Decimal128"
            if language != SyntaxLanguage::Cpp =>
        {
            Type
        }
        b"and" | b"and_eq" | b"asm" | b"bitand" | b"bitor" | b"catch" | b"co_await"
        | b"co_return" | b"co_yield" | b"compl" | b"const_cast" | b"consteval" | b"constinit"
        | b"decltype" | b"delete" | b"dynamic_cast" | b"explicit" | b"export" | b"final"
        | b"friend" | b"import" | b"module" | b"mutable" | b"namespace" | b"new" | b"noexcept"
        | b"not" | b"not_eq" | b"operator" | b"or" | b"or_eq" | b"override" | b"private"
        | b"protected" | b"public" | b"reinterpret_cast" | b"requires" | b"static_cast"
        | b"template" | b"this" | b"throw" | b"try" | b"typeid" | b"using" | b"virtual"
        | b"xor" | b"xor_eq"
            if cpp =>
        {
            Keyword
        }
        b"@autoreleasepool"
        | b"@available"
        | b"@catch"
        | b"@compatibility_alias"
        | b"@defs"
        | b"@dynamic"
        | b"@encode"
        | b"@end"
        | b"@finally"
        | b"@import"
        | b"@optional"
        | b"@package"
        | b"@private"
        | b"@property"
        | b"@protected"
        | b"@public"
        | b"@required"
        | b"@selector"
        | b"@synchronized"
        | b"@synthesize"
        | b"@throw"
        | b"@try"
        | b"self"
        | b"super"
        | b"__block"
        | b"__weak"
        | b"__strong"
        | b"__autoreleasing"
        | b"__unsafe_unretained"
        | b"__bridge"
        | b"__bridge_retained"
        | b"__bridge_transfer"
        | b"_Nonnull"
        | b"_Nullable"
        | b"_Null_unspecified"
            if objc =>
        {
            Keyword
        }
        b"id"
        | b"Class"
        | b"SEL"
        | b"IMP"
        | b"BOOL"
        | b"instancetype"
        | b"NSInteger"
        | b"NSUInteger"
        | b"CGFloat"
        | b"NSObject"
        | b"NSString"
        | b"NSMutableString"
        | b"NSArray"
        | b"NSMutableArray"
        | b"NSDictionary"
        | b"NSMutableDictionary"
        | b"NSSet"
        | b"NSMutableSet"
        | b"NSNumber"
        | b"NSData"
        | b"NSMutableData"
        | b"NSURL"
        | b"NSError"
        | b"NSRange"
            if objc =>
        {
            Type
        }
        b"nil" | b"Nil" | b"YES" | b"NO" | b"@YES" | b"@NO" | b"@true" | b"@false" if objc => {
            Literal
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use SyntaxKind::{Keyword, Literal, Type};
    use SyntaxLanguage::{C, CHeader, Cpp, ObjectiveC};

    #[test]
    fn only_headers_combine_both_extension_vocabularies() {
        for (word, c, cpp, objc) in [
            (&b"struct"[..], Some(Keyword), Some(Keyword), Some(Keyword)),
            (b"uint64_t", Some(Type), Some(Type), Some(Type)),
            (b"_Generic", Some(Keyword), None, Some(Keyword)),
            (b"namespace", None, Some(Keyword), None),
            (b"@implementation", None, None, Some(Keyword)),
            (b"@YES", None, None, Some(Literal)),
            (b"NSString", None, None, Some(Type)),
            (b"classification", None, None, None),
            (b"INT", None, None, None),
        ] {
            assert_eq!(classify(word, C), c);
            assert_eq!(classify(word, Cpp), cpp);
            assert_eq!(classify(word, ObjectiveC), objc);
            assert_eq!(classify(word, CHeader), cpp.or(objc).or(c));
        }
    }
}
