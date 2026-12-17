//! Which lines of a file hold code.

use std::collections::BTreeSet;
use std::iter::Peekable;

use anyhow::{Result, anyhow};
use proc_macro2::{Span, TokenStream, TokenTree, token_stream};

use crate::sources::RustFile;
use crate::test_regions::find_test_regions;

/// The lines (1-based) that hold at least one token that is not a comment, split by
/// whether they are product code or test code.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CodeLines {
    pub product: BTreeSet<usize>,
    pub test: BTreeSet<usize>,
}

pub fn read_code_lines(file: &RustFile) -> Result<CodeLines> {
    let tokens: TokenStream = file
        .text
        .parse()
        .map_err(|error| anyhow!("{}: cannot read tokens: {error}", file.path))?;
    let mut lines = BTreeSet::new();
    collect_lines(tokens, &file.text, &mut lines);
    if file.is_test {
        return Ok(CodeLines {
            product: BTreeSet::new(),
            test: lines,
        });
    }
    let regions = find_test_regions(&file.syntax);
    let (test, product) = lines
        .into_iter()
        .partition(|line| regions.iter().any(|region| region.contains(line)));
    Ok(CodeLines { product, test })
}

fn collect_lines(stream: TokenStream, text: &str, lines: &mut BTreeSet<usize>) {
    let mut tokens = stream.into_iter().peekable();
    while let Some(token) = tokens.next() {
        if starts_doc_comment(&token, text) {
            skip_doc_comment(&mut tokens);
            continue;
        }
        match token {
            TokenTree::Group(group) => {
                add_lines(group.span_open(), lines);
                collect_lines(group.stream(), text, lines);
                add_lines(group.span_close(), lines);
            }
            other => add_lines(other.span(), lines),
        }
    }
}

fn add_lines(span: Span, lines: &mut BTreeSet<usize>) {
    lines.extend(span.start().line..=span.end().line);
}

/// A doc comment becomes `#` and `[doc = "..."]` with the span of the comment, so the `#`
/// is a doc comment when the source at its start is a `/` and not a `#`.
pub fn starts_doc_comment(token: &TokenTree, text: &str) -> bool {
    let TokenTree::Punct(punct) = token else {
        return false;
    };
    punct.as_char() == '#' && text.as_bytes().get(punct.span().byte_range().start) == Some(&b'/')
}

/// Skips what follows the `#` of a doc comment: an optional `!` and the bracket group.
pub fn skip_doc_comment(tokens: &mut Peekable<token_stream::IntoIter>) {
    tokens.next_if(|token| matches!(token, TokenTree::Punct(punct) if punct.as_char() == '!'));
    tokens.next();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines_of(file: &RustFile) -> (Vec<usize>, Vec<usize>) {
        let lines = read_code_lines(file).unwrap();
        (
            lines.product.into_iter().collect(),
            lines.test.into_iter().collect(),
        )
    }

    fn product_lines(source: &str) -> Vec<usize> {
        let file = RustFile::parse("crates/a/src/lib.rs", source).unwrap();
        let (product, test) = lines_of(&file);
        assert!(test.is_empty(), "unexpected test lines {test:?}");
        product
    }

    #[test]
    fn does_not_count_blank_lines_or_comments() {
        let source = "fn main() {\n    // comment\n    let x = 1;\n\n    /* block\n       comment */\n    let y = 2; /* trailing */\n}\n";
        assert_eq!(product_lines(source), [1, 3, 7, 8]);
    }

    #[test]
    fn does_not_count_doc_comments_of_either_kind() {
        let source =
            "//! Module docs.\n\n/// Item docs.\n/** Block docs. */\n/// More.\nfn a() {}\n";
        assert_eq!(product_lines(source), [6]);
    }

    #[test]
    fn does_not_count_doc_comments_inside_items() {
        let source = "struct S {\n    /// The field.\n    field: u32,\n    // plain\n}\n";
        assert_eq!(product_lines(source), [1, 3, 5]);
    }

    #[test]
    fn counts_a_doc_attribute_written_out_as_code() {
        assert_eq!(product_lines("#[doc = \"text\"]\nfn a() {}\n"), [1, 2]);
    }

    #[test]
    fn counts_every_line_of_a_string_over_several_lines() {
        let source = "fn a() -> &'static str {\n    \"one\n    two\n    three\"\n}\n";
        assert_eq!(product_lines(source), [1, 2, 3, 4, 5]);
    }

    #[test]
    fn counts_every_line_of_a_raw_string_over_several_lines() {
        let source = "const A: &str = r#\"\nfirst\n\nthird\n\"#;\n";
        assert_eq!(product_lines(source), [1, 2, 3, 4, 5]);
    }

    #[test]
    fn counts_the_lines_of_a_macro_body() {
        let source = "macro_rules! m {\n    () => {\n        // note\n        1\n    };\n}\n";
        assert_eq!(product_lines(source), [1, 2, 4, 5, 6]);
    }

    #[test]
    fn gives_the_same_result_for_windows_line_endings() {
        let source = "//! Docs.\r\n\r\n/// Item.\r\nfn a() {\r\n    // note\r\n    let s = \"x\r\n y\";\r\n}\r\n";
        let unix = source.replace("\r\n", "\n");
        assert_eq!(product_lines(source), product_lines(&unix));
        assert_eq!(product_lines(source), [4, 6, 7, 8]);
    }

    #[test]
    fn puts_an_inline_test_module_in_the_test_lines_only() {
        let source = "fn product() {}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn it() {\n        assert!(true);\n    }\n}\n\nfn more() {}\n";
        let file = RustFile::parse("crates/a/src/lib.rs", source).unwrap();
        let (product, test) = lines_of(&file);
        assert_eq!(product, [1, 11]);
        assert_eq!(test, [3, 4, 5, 6, 7, 8, 9]);
    }

    #[test]
    fn keeps_code_that_may_exist_outside_tests_as_product_code() {
        let source =
            "#[cfg(any(test, feature = \"testing\"))]\nmod helper {\n    pub fn a() {}\n}\n";
        assert_eq!(product_lines(source), [1, 2, 3, 4]);
    }

    #[test]
    fn counts_every_line_of_a_test_file_as_test_code() {
        let mut file =
            RustFile::parse("crates/a/tests/it.rs", "// c\nfn a() {\n}\n\nfn b() {}\n").unwrap();
        file.is_test = true;
        let (product, test) = lines_of(&file);
        assert!(product.is_empty());
        assert_eq!(test, [2, 3, 5]);
    }

    #[test]
    fn reads_several_files_one_after_the_other() {
        let first = RustFile::parse("crates/a/src/a.rs", "/// Docs.\nfn a() {}\n").unwrap();
        let second = RustFile::parse("crates/a/src/b.rs", "\n\n/// Docs.\nfn b() {}\n").unwrap();
        assert_eq!(lines_of(&first).0, [2]);
        assert_eq!(lines_of(&second).0, [4]);
    }

    #[test]
    fn gives_no_lines_for_an_empty_file() {
        assert!(product_lines("").is_empty());
        assert!(product_lines("// only a comment\n").is_empty());
    }
}
