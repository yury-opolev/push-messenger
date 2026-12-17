//! The tokens of product code, in the shape the search for copies needs.

use std::collections::BTreeSet;
use std::iter::Peekable;

use anyhow::{Result, anyhow};
use proc_macro2::{Span, TokenStream, TokenTree, token_stream};

use crate::code_lines::{read_code_lines, skip_doc_comment, starts_doc_comment};
use crate::sources::RustFile;

/// One token and the lines it covers (1-based).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceToken {
    pub text: String,
    pub first_line: usize,
    pub last_line: usize,
}

/// The tokens and the lines of the product code of a file.
#[derive(Debug, Default)]
pub struct ProductTokens {
    /// The tokens, without comments, in runs. A run ends where test code begins, so tokens on
    /// both sides of a test module never look like neighbours. A token is a word, a number, a
    /// string or a sign. Brackets are not tokens: they are layout, and counting them would make
    /// every run of closing brackets look like a copy.
    pub segments: Vec<Vec<SourceToken>>,
    /// The lines that hold product code, brackets included.
    pub lines: BTreeSet<usize>,
}

pub fn read_product_tokens(file: &RustFile) -> Result<ProductTokens> {
    let lines = read_code_lines(file)?.product;
    let stream: TokenStream = file
        .text
        .parse()
        .map_err(|error| anyhow!("{}: cannot read tokens: {error}", file.path))?;
    let mut tokens = Vec::new();
    flatten(stream, &file.text, &mut tokens);
    let mut segments: Vec<Vec<SourceToken>> = Vec::new();
    let mut is_inside_run = false;
    for token in tokens {
        if !lines.contains(&token.first_line) {
            is_inside_run = false;
        } else if is_inside_run && let Some(run) = segments.last_mut() {
            run.push(token);
        } else {
            segments.push(vec![token]);
            is_inside_run = true;
        }
    }
    Ok(ProductTokens { segments, lines })
}

fn flatten(stream: TokenStream, text: &str, tokens: &mut Vec<SourceToken>) {
    let mut remaining: Peekable<token_stream::IntoIter> = stream.into_iter().peekable();
    while let Some(token) = remaining.next() {
        if starts_doc_comment(&token, text) {
            skip_doc_comment(&mut remaining);
            continue;
        }
        match token {
            TokenTree::Group(group) => flatten(group.stream(), text, tokens),
            other => push_token(tokens, &other.to_string(), other.span()),
        }
    }
}

fn push_token(tokens: &mut Vec<SourceToken>, text: &str, span: Span) {
    tokens.push(SourceToken {
        text: text.replace("\r\n", "\n"),
        first_line: span.start().line,
        last_line: span.end().line,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(source: &str) -> ProductTokens {
        let file = RustFile::parse("crates/a/src/lib.rs", source).unwrap();
        read_product_tokens(&file).unwrap()
    }

    fn segments(source: &str) -> Vec<Vec<(String, usize, usize)>> {
        read(source)
            .segments
            .into_iter()
            .map(|segment| {
                segment
                    .into_iter()
                    .map(|token| (token.text, token.first_line, token.last_line))
                    .collect()
            })
            .collect()
    }

    fn texts(source: &str) -> Vec<String> {
        segments(source)
            .into_iter()
            .flatten()
            .map(|(text, _, _)| text)
            .collect()
    }

    #[test]
    fn gives_every_token_but_not_the_brackets_around_them() {
        assert_eq!(
            texts("fn a() { b(1); [c]; }"),
            ["fn", "a", "b", "1", ";", "c", ";"]
        );
    }

    #[test]
    fn leaves_out_comments_of_every_kind() {
        let source = "//! inner\n/// outer\nfn a() {\n    // line\n    /* block */ b(); /** doc */ let c = 1;\n}\n";
        assert_eq!(
            texts(source),
            ["fn", "a", "b", ";", "let", "c", "=", "1", ";"]
        );
    }

    #[test]
    fn keeps_a_doc_attribute_written_out() {
        assert_eq!(texts("#[doc = \"x\"] fn a() {}")[0], "#");
    }

    #[test]
    fn gives_the_lines_of_each_token() {
        let found = segments("fn a() {\n    let s = \"one\ntwo\";\n}\n");
        let literal = found[0]
            .iter()
            .find(|token| token.0 == "\"one\ntwo\"")
            .unwrap();
        assert_eq!((literal.1, literal.2), (2, 3));
        assert_eq!((found[0][0].1, found[0][0].2), (1, 1));
        let last = found[0].last().unwrap();
        assert_eq!((last.0.as_str(), last.1, last.2), (";", 3, 3));
    }

    #[test]
    fn splits_the_tokens_where_a_test_module_stands() {
        let source = "fn a() {}\n#[cfg(test)]\nmod tests {\n    fn t() {}\n}\nfn b() {}\n";
        let found = segments(source);
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(found[0].last().unwrap().0, "a");
        assert_eq!(found[1][1].0, "b");
        assert!(!texts(source).contains(&"t".to_string()));
    }

    #[test]
    fn gives_the_product_lines_with_the_lines_of_brackets() {
        let source =
            "fn a() {\n    // note\n    b();\n}\n#[cfg(test)]\nmod tests {\n    fn t() {}\n}\n";
        let lines: Vec<usize> = read(source).lines.into_iter().collect();
        assert_eq!(lines, [1, 3, 4]);
    }

    #[test]
    fn gives_nothing_for_a_test_file() {
        let mut file = RustFile::parse("crates/a/tests/it.rs", "fn a() {}").unwrap();
        file.is_test = true;
        let found = read_product_tokens(&file).unwrap();
        assert!(found.segments.is_empty());
        assert!(found.lines.is_empty());
    }

    #[test]
    fn gives_the_same_tokens_for_windows_line_endings() {
        let unix = "fn a() {\n    b();\n}\n";
        let windows = unix.replace('\n', "\r\n");
        assert_eq!(segments(unix), segments(&windows));
    }
}
