use super::super::{SyntaxKind::*, SyntaxLanguage, tests::assert_chunk_colors};

#[test]
fn preprocessor_comments_and_literals_keep_their_roles_across_blocks() {
    assert_chunk_colors(
        SyntaxLanguage::C,
        &[
            ("  ", None),
            ("/* */", Some(Comment)),
            (" ", None),
            ("#", Some(Keyword)),
            ("  ", None),
            ("include", Some(Keyword)),
            (" ", None),
            ("<stdio.h>", Some(String)),
            ("\n", None),
            ("#define", Some(Keyword)),
            (" MASK ", None),
            ("0xffffULL", Some(Number)),
            (" + \\\r\n ", None),
            ("0x1.aP-2f", Some(Number)),
            ("\n", None),
            ("char", Some(Type)),
            (" c = ", None),
            (r"'\''", Some(String)),
            ("; ", None),
            ("// 续行\\\r\n注释", Some(Comment)),
            ("\n", None),
            ("return", Some(Keyword)),
            (" ", None),
            ("运行", Some(Function)),
            ("  (", None),
            (".5e+2", Some(Number)),
            (" + ", None),
            ("0b1010'1010", Some(Number)),
            ("); ", None),
            ("/* 跨\n行 */", Some(Comment)),
            (" ", None),
            ("int", Some(Type)),
            (" ", None),
            ("after", Some(Function)),
            ("();", None),
        ],
    );
}

#[test]
fn cpp_raw_strings_match_the_exact_delimiter_and_malformed_quotes_recover() {
    assert_chunk_colors(
        SyntaxLanguage::Cpp,
        &[
            ("const", Some(Keyword)),
            (" ", None),
            ("char", Some(Type)),
            (" *s = ", None),
            ("u8R\"tag(a)wrong\"\n// )ta)tag\"", Some(String)),
            ("; ", None),
            ("class", Some(Keyword)),
            (" ", None),
            ("Example", Some(Type)),
            ("; ", None),
            ("R\"(empty)\"", Some(String)),
            ("; ", None),
            ("R\"bad delimiter", Some(String)),
            ("\n", None),
            ("return", Some(Keyword)),
            (" ", None),
            ("nullptr", Some(Literal)),
            ("; ", None),
            ("u8\"text\\\ncontinued\"", Some(String)),
        ],
    );
}

#[test]
fn objc_directives_boxed_literals_and_shared_headers_cross_chunk_boundaries() {
    for language in [SyntaxLanguage::ObjectiveC, SyntaxLanguage::CHeader] {
        assert_chunk_colors(
            language,
            &[
                ("#import", Some(Keyword)),
                (" ", None),
                ("<AppKit/AppKit.h>", Some(String)),
                ("\n", None),
                ("@interface", Some(Keyword)),
                (" ", None),
                ("示例", Some(Type)),
                ("\n", None),
                ("@property", Some(Keyword)),
                (" ", None),
                ("NSString", Some(Type)),
                (" *name;\n", None),
                ("@end", Some(Keyword)),
                ("\n", None),
                ("@\"a\\\"b\"", Some(String)),
                ("; ", None),
                ("@42", Some(Number)),
                ("; ", None),
                ("@YES", Some(Literal)),
            ],
        );
    }
}

#[test]
fn quoted_literals_splice_physical_lines_before_interpreting_backslashes() {
    assert_chunk_colors(
        SyntaxLanguage::C,
        &[
            ("\"two\\\\\r\n\"still inside\"", Some(String)),
            ("; ", None),
            ("\"form\x0cfeed\"", Some(String)),
            ("; ", None),
            ("\"unterminated", Some(String)),
            ("\n", None),
            ("return", Some(Keyword)),
        ],
    );
}

#[test]
fn objc_method_signatures_and_messages_distinguish_arguments_from_selectors() {
    assert_chunk_colors(
        SyntaxLanguage::ObjectiveC,
        &[
            ("- (", None),
            ("void", Some(Type)),
            (")", None),
            ("setValue", Some(Function)),
            (":(", None),
            ("int", Some(Type)),
            (")value ", None),
            ("forKey", Some(Function)),
            (":(", None),
            ("id", Some(Type)),
            (")key {\n [", None),
            ("self", Some(Keyword)),
            (" ", None),
            ("setValue", Some(Function)),
            (":value ", None),
            ("forKey", Some(Function)),
            (" : key]; [obj ", None),
            ("reset", Some(Function)),
            ("];\n", None),
            (
                "dispatch: a = cond ? item : other; a = array[index];\n}\n+ (",
                None,
            ),
            ("void", Some(Type)),
            (")", None),
            ("reset", Some(Function)),
            (";\n", None),
        ],
    );
}

#[test]
fn spliced_directive_names_keep_their_keyword_and_header_roles() {
    assert_chunk_colors(
        SyntaxLanguage::C,
        &[
            ("#de", Some(Keyword)),
            ("\\\n", None),
            ("fine", Some(Keyword)),
            (" VALUE ", None),
            ("1", Some(Number)),
            ("\n", None),
            ("#", Some(Keyword)),
            (" ", None),
            ("in", Some(Keyword)),
            ("\\\r\n", None),
            ("cl", Some(Keyword)),
            ("\\\n", None),
            ("ude", Some(Keyword)),
            (" ", None),
            ("<project.h>", Some(String)),
            ("\n", None),
            ("#include", Some(Keyword)),
            ("\\\n", None),
            ("_next", Some(Keyword)),
            ("<detail.h>", Some(String)),
            ("\n", None),
            ("#in", Some(Keyword)),
            ("\\x <plain.h>\n", None),
            ("int", Some(Type)),
        ],
    );
}
