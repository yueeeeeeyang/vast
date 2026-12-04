use super::super::tests::assert_chunk_colors;
use super::*;
use SyntaxKind::{Comment, Function, Keyword, Literal, Number, Property, String as Str, Type};

#[test]
fn scripts_resume_strings_comments_regex_numbers_and_calls_at_every_boundary() {
    for language in [
        SyntaxLanguage::JavaScript,
        SyntaxLanguage::TypeScript,
        SyntaxLanguage::Tsx,
    ] {
        assert_chunk_colors(
            language,
            &[
                ("export", Some(Keyword)),
                (" ", None),
                ("async", Some(Keyword)),
                (" ", None),
                ("function", Some(Keyword)),
                (" ", None),
                ("/* 声明 */", Some(Comment)),
                (" ", None),
                ("$计算", Some(Function)),
                ("(x) { ", None),
                ("const", Some(Keyword)),
                (" n = ", None),
                ("0xCA_FEn", Some(Number)),
                (" + ", None),
                (".5e-3", Some(Number)),
                ("; x = ", None),
                ("'line\\\r\ntext'", Some(Str)),
                ("; ", None),
                ("return", Some(Keyword)),
                (" ", None),
                (r"/[a/]+\/b/giu", Some(Str)),
                (".", None),
                ("test", Some(Function)),
                ("(x) && ", None),
                ("true", Some(Literal)),
                ("; } ", None),
                ("// until CR", Some(Comment)),
                ("\r\nv++ / ", None),
                ("2", Some(Number)),
                ("; obj.", None),
                ("class", Some(Property)),
                ("; ", None),
                ("false", Some(Literal)),
            ],
        );
    }
}

#[test]
fn typescript_types_and_declarations_do_not_color_javascript_variables() {
    for language in [SyntaxLanguage::TypeScript, SyntaxLanguage::Tsx] {
        assert_chunk_colors(
            language,
            &[
                ("interface", Some(Keyword)),
                (" ", None),
                ("Config", Some(Type)),
                (" { ", None),
                ("readonly", Some(Keyword)),
                (" name: ", None),
                ("string", Some(Type)),
                (" } ", None),
                ("type", Some(Keyword)),
                (" ", None),
                ("Enabled", Some(Type)),
                (" = ", None),
                ("boolean", Some(Type)),
                (" | ", None),
                ("null", Some(Literal)),
            ],
        );
    }
    assert_chunk_colors(
        SyntaxLanguage::JavaScript,
        &[
            ("const", Some(Keyword)),
            (" string = { type, readonly }; ", None),
            ("string", Some(Function)),
            ("(", None),
            ("null", Some(Literal)),
            (")", None),
        ],
    );
}

#[test]
fn jsx_children_attributes_and_templates_restore_the_surrounding_language() {
    assert_chunk_colors(
        SyntaxLanguage::Tsx,
        &[
            ("return", Some(Keyword)),
            (" <><", None),
            ("Ui.Panel", Some(Type)),
            (" ", None),
            ("data-id", Some(Property)),
            ("=", None),
            ("\"标识\"", Some(Str)),
            (" ", None),
            ("enabled", Some(Property)),
            (" {...props} ", None),
            ("extra", Some(Property)),
            ("={", None),
            ("null", Some(Literal)),
            ("} ", None),
            ("title", Some(Property)),
            ("={", None),
            ("`深度 ${", Some(Str)),
            ("{ a: ", None),
            ("true", Some(Literal)),
            ("}.", None),
            ("a", Some(Property)),
            ("} 完`", Some(Str)),
            ("}>literal const ", None),
            ("{ok ? <", None),
            ("b", Some(Type)),
            (" /> : ", None),
            ("null", Some(Literal)),
            ("}{", None),
            ("/* 行内 */", Some(Comment)),
            ("}</", None),
            ("Ui.Panel", Some(Type)),
            ("></>; ", None),
            ("let", Some(Keyword)),
            (" v = x < y ? ", None),
            ("1", Some(Number)),
            (" : ", None),
            ("2", Some(Number)),
        ],
    );
}

#[test]
fn generic_arrows_templates_and_unterminated_literals_recover() {
    assert_chunk_colors(
        SyntaxLanguage::Tsx,
        &[
            ("const", Some(Keyword)),
            (" f = <", None),
            ("T", Some(Type)),
            (",>(x: T) => x; <", None),
            ("T", Some(Type)),
            (" ", None),
            ("extends", Some(Keyword)),
            (" ", None),
            ("unknown", Some(Type)),
            (">(x: T) => x; ", None),
            ("`one ${", Some(Str)),
            ("`two ${", Some(Str)),
            ("42", Some(Number)),
            ("}`", Some(Str)),
            ("}`", Some(Str)),
            ("; ", None),
            ("'incomplete", Some(Str)),
            ("\r\n", None),
            ("return", Some(Keyword)),
            (" ", None),
            ("/unfinished", Some(Str)),
            ("\n", None),
            ("/* never closed **", Some(Comment)),
        ],
    );
}

#[test]
fn jsx_type_arguments_and_spaced_attributes_return_to_the_tag_and_script() {
    assert_chunk_colors(
        SyntaxLanguage::Tsx,
        &[
            ("const", Some(Keyword)),
            (" element = <", None),
            ("Box", Some(Type)),
            ("<", None),
            ("Array", Some(Type)),
            ("<", None),
            ("string", Some(Type)),
            (">> ", None),
            ("extends", Some(Property)),
            (" = ", None),
            ("\"theme\"", Some(Str)),
            (" ", None),
            ("value", Some(Property)),
            ("={", None),
            ("42", Some(Number)),
            ("} />; ", None),
            ("return", Some(Keyword)),
            (" obj.\n", None),
            ("default", Some(Property)),
        ],
    );
}

#[test]
fn nested_elements_only_store_a_depth_and_long_names_stream_across_chunks() {
    let mut lexer = EcmaLexer::new(SyntaxLanguage::Tsx);
    let opening = "<节点>".repeat(4096);
    lexer.scan(opening.as_bytes(), 0, false, |_, _| {});
    assert_eq!(lexer.parents.len(), 1);
    assert_eq!(lexer.depth, 4096);
    let closing = "</节点>".repeat(4096);
    let start = opening.len() as u64;
    lexer.scan(closing.as_bytes(), start, false, |_, _| {});
    assert!(lexer.parents.is_empty());
    let start = start + closing.len() as u64;
    lexer.scan(b"; function ", start, false, |_, _| {});
    let mut end = start + b"; function ".len() as u64;
    let block = [b'x'; 4096];
    for _ in 0..4 {
        let start = end;
        lexer.scan(&block, start, false, |range, kind| {
            assert_eq!(kind, Function);
            assert_eq!(range.start, end);
            end = range.end;
        });
        assert_eq!(end, start + block.len() as u64);
    }
}
