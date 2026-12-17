//! Branches inside a macro whose content is not a list of expressions.
//!
//! `tokio::select!` and `matches!` hold code the parser cannot read, so the tokens are
//! scanned for the words and operators that branch.

use proc_macro2::{Delimiter, Spacing, TokenStream, TokenTree};

const BRANCH_WORDS: [&str; 5] = ["if", "match", "while", "for", "loop"];

/// Words after which `||` opens a closure and `&&` is two references, not a logical operator.
const WORDS_BEFORE_AN_OPERAND: [&str; 12] = [
    "move", "return", "in", "if", "while", "match", "let", "break", "else", "async", "mut", "ref",
];

/// Counts the branches. With `count_arrows`, each `=>` outside any brackets counts too.
pub fn count_branches(tokens: TokenStream, count_arrows: bool) -> u32 {
    let tokens: Vec<TokenTree> = tokens.into_iter().collect();
    let mut branches = 0;
    let mut index = 0;
    while index < tokens.len() {
        let width = match &tokens[index] {
            TokenTree::Ident(word) => {
                branches += u32::from(BRANCH_WORDS.iter().any(|branch| word == branch));
                1
            }
            TokenTree::Group(group) => {
                branches += count_branches(group.stream(), false);
                1
            }
            TokenTree::Punct(_) => {
                let (counts, width) = read_operator(&tokens, index, count_arrows);
                branches += u32::from(counts);
                width
            }
            TokenTree::Literal(_) => 1,
        };
        index += width;
    }
    branches
}

/// Reads the operator at `index`: whether it adds a branch, and how many tokens it spans.
fn read_operator(tokens: &[TokenTree], index: usize, count_arrows: bool) -> (bool, usize) {
    let (TokenTree::Punct(first), Some(TokenTree::Punct(second))) =
        (&tokens[index], tokens.get(index + 1))
    else {
        return (false, 1);
    };
    if first.spacing() != Spacing::Joint {
        return (false, 1);
    }
    let pair = (first.as_char(), second.as_char());
    match pair {
        ('=', '>') => (count_arrows, 2),
        ('&', '&') | ('|', '|') => (index > 0 && is_operand(tokens, index - 1), 2),
        _ => (false, 1),
    }
}

fn is_operand(tokens: &[TokenTree], index: usize) -> bool {
    match &tokens[index] {
        TokenTree::Ident(word) => !WORDS_BEFORE_AN_OPERAND
            .iter()
            .any(|keyword| word == keyword),
        TokenTree::Literal(_) => true,
        TokenTree::Group(group) => matches!(
            group.delimiter(),
            Delimiter::Parenthesis | Delimiter::Bracket | Delimiter::Brace
        ),
        TokenTree::Punct(punct) => punct.as_char() == '?' || is_closing_angle(tokens, index),
    }
}

/// A `>` that closes generic arguments, and is not the end of `=>` or `->`.
fn is_closing_angle(tokens: &[TokenTree], index: usize) -> bool {
    let is_angle = matches!(&tokens[index], TokenTree::Punct(punct) if punct.as_char() == '>');
    let ends_an_arrow = index > 0
        && matches!(
            &tokens[index - 1],
            TokenTree::Punct(first)
                if first.spacing() == Spacing::Joint && matches!(first.as_char(), '=' | '-')
        );
    is_angle && !ends_an_arrow
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count(source: &str, count_arrows: bool) -> u32 {
        count_branches(source.parse().unwrap(), count_arrows)
    }

    #[test]
    fn counts_each_branch_word() {
        assert_eq!(count("if a { b } else if c { d }", false), 2);
        assert_eq!(count("match x { _ => 1 }", false), 1);
        assert_eq!(count("while a { for b in c { loop {} } }", false), 3);
        assert_eq!(count("a + b", false), 0);
    }

    #[test]
    fn counts_arrows_outside_brackets_only_when_asked() {
        assert_eq!(count("x = a => { b } y = c => d", true), 2);
        assert_eq!(count("x = a => { b } y = c => d", false), 0);
        assert_eq!(count("x = a => { match z { 1 => 2 } }", true), 1 + 1);
    }

    #[test]
    fn counts_a_logical_operator_after_an_operand_only() {
        assert_eq!(count("a && b", false), 1);
        assert_eq!(count("a || b", false), 1);
        assert_eq!(count("f(x) || g(y)", false), 1);
        assert_eq!(count("v[0] && w", false), 1);
        assert_eq!(count("1 || 2", false), 1);
        assert_eq!(count("x, || run()", false), 0);
        assert_eq!(count("move || run()", false), 0);
        assert_eq!(count("(&&y)", false), 0);
        assert_eq!(count("a | b & c", false), 0);
    }

    #[test]
    fn counts_a_logical_operator_after_a_question_mark_a_closing_angle_and_a_block() {
        assert_eq!(count("a? && b", false), 1);
        assert_eq!(count("a()? || b", false), 1);
        assert_eq!(count("x as Vec<u8> && y", false), 1);
        assert_eq!(count("f::<u8> || y", false), 1);
        assert_eq!(count("{ a } && b", false), 1);
        assert_eq!(count("a? && b? || c", false), 2);
    }

    #[test]
    fn does_not_count_a_closure_or_a_reference_after_an_arrow() {
        assert_eq!(count("x => || run()", false), 0);
        assert_eq!(count("x => &&y", false), 0);
        assert_eq!(count("fn f() -> || x", false), 0);
    }

    #[test]
    fn looks_inside_brackets() {
        assert_eq!(count("f(if a { 1 } else { 2 })", false), 1);
        assert_eq!(count("[a && b]", false), 1);
    }
}
