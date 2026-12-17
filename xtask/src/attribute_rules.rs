//! Attributes that switch a rule off, read from the tokens of a file. Tokens are used and not
//! the syntax tree, so attributes inside the body of a macro are found too, and words in
//! strings and comments are not.

use anyhow::{Result, anyhow};
use proc_macro2::{Delimiter, TokenStream, TokenTree};

use crate::silenced_rule::SilencedRule;
use crate::sources::RustFile;

/// Every attribute of `file` that switches a rule off, in the order of the file.
pub fn read_attribute_rules(file: &RustFile) -> Result<Vec<SilencedRule>> {
    let tokens: TokenStream = file
        .text
        .parse()
        .map_err(|error| anyhow!("{}: cannot read tokens: {error}", file.path))?;
    let mut rules = Vec::new();
    scan(tokens, &mut rules);
    Ok(rules)
}

fn scan(stream: TokenStream, rules: &mut Vec<SilencedRule>) {
    let tokens: Vec<TokenTree> = stream.into_iter().collect();
    for (index, token) in tokens.iter().enumerate() {
        if let TokenTree::Group(group) = token {
            scan(group.stream(), rules);
        }
        if is_punct(token, '#')
            && let Some((content, is_inner)) = attribute_content(&tokens[index + 1..])
        {
            let line = token.span().start().line;
            let content: Vec<TokenTree> = content.into_iter().collect();
            let first_new = rules.len();
            read_attribute(&content, line, rules);
            for rule in &mut rules[first_new..] {
                rule.is_whole_file = is_inner;
            }
        }
    }
}

fn is_punct(token: &TokenTree, wanted: char) -> bool {
    matches!(token, TokenTree::Punct(punct) if punct.as_char() == wanted)
}

/// What is inside the brackets that follow a `#`, with an optional `!` in between, and
/// whether the `!` was there: an inner attribute covers the whole file.
fn attribute_content(after_hash: &[TokenTree]) -> Option<(TokenStream, bool)> {
    let is_inner = after_hash.first().is_some_and(|token| is_punct(token, '!'));
    match after_hash.get(usize::from(is_inner)) {
        Some(TokenTree::Group(group)) if group.delimiter() == Delimiter::Bracket => {
            Some((group.stream(), is_inner))
        }
        _ => None,
    }
}

fn add(rules: &mut Vec<SilencedRule>, line: usize, rule: String) {
    rules.push(SilencedRule {
        rule,
        line,
        is_whole_file: false,
    });
}

fn read_attribute(tokens: &[TokenTree], line: usize, rules: &mut Vec<SilencedRule>) {
    let (path, argument) = split_attribute(tokens);
    match (path.as_str(), argument) {
        ("allow" | "expect", Some(lints)) => add_lints(rules, line, &path, lints),
        ("ignore", _) => add(rules, line, "ignore".to_string()),
        ("coverage", Some(argument)) if render(argument.clone()) == "off" => {
            add(rules, line, "coverage(off)".to_string());
        }
        ("cfg", Some(condition)) if mentions_switched_off_check(condition.clone()) => {
            add(rules, line, format!("cfg({})", render(condition)));
        }
        ("cfg_attr", Some(arguments)) => read_cfg_attr(arguments, line, rules),
        (path, _) if is_rustfmt_skip(path) => {
            add(rules, line, "rustfmt::skip".to_string());
        }
        _ => {}
    }
}

fn is_rustfmt_skip(path: &str) -> bool {
    path.starts_with("rustfmt::skip") || path == "rustfmt_skip"
}

fn add_lints(rules: &mut Vec<SilencedRule>, line: usize, attribute: &str, lints: TokenStream) {
    for lint in list_lints(lints) {
        add(rules, line, format!("{attribute}({lint})"));
    }
}

/// `cfg_attr(condition, attribute, attribute…)`: the condition and every attribute count.
fn read_cfg_attr(arguments: TokenStream, line: usize, rules: &mut Vec<SilencedRule>) {
    let mut parts = split_commas(arguments).into_iter();
    if let Some(condition) = parts.next() {
        let condition: TokenStream = condition.into_iter().collect();
        if mentions_switched_off_check(condition.clone()) {
            add(rules, line, format!("cfg({})", render(condition)));
        }
    }
    for attribute in parts {
        read_attribute(&attribute, line, rules);
    }
}

/// The path of an attribute (`allow`, `rustfmt::skip`) and the arguments in parentheses.
fn split_attribute(tokens: &[TokenTree]) -> (String, Option<TokenStream>) {
    let mut path = String::new();
    let mut used = 0;
    for token in tokens {
        match token {
            TokenTree::Ident(name) => path.push_str(&name.to_string()),
            TokenTree::Punct(punct) if punct.as_char() == ':' => path.push(':'),
            _ => break,
        }
        used += 1;
    }
    let argument = match tokens.get(used) {
        Some(TokenTree::Group(group)) if group.delimiter() == Delimiter::Parenthesis => {
            Some(group.stream())
        }
        _ => None,
    };
    (path, argument)
}

/// The lints named in `allow(…)`, without a `reason = "…"`.
fn list_lints(arguments: TokenStream) -> Vec<String> {
    split_commas(arguments)
        .into_iter()
        .filter(|part| !is_reason(part))
        .map(|part| render(part.into_iter().collect()))
        .collect()
}

fn is_reason(part: &[TokenTree]) -> bool {
    matches!(part.first(), Some(TokenTree::Ident(name)) if name == "reason")
}

fn split_commas(stream: TokenStream) -> Vec<Vec<TokenTree>> {
    let mut parts: Vec<Vec<TokenTree>> = vec![Vec::new()];
    for token in stream {
        if is_punct(&token, ',') {
            parts.push(Vec::new());
        } else if let Some(part) = parts.last_mut() {
            part.push(token);
        }
    }
    parts.retain(|part| !part.is_empty());
    parts
}

/// Whether a condition names `coverage` or `clippy`: code under `cfg(not(clippy))` is never
/// linted, code under `cfg(coverage)` is never measured.
fn mentions_switched_off_check(stream: TokenStream) -> bool {
    stream.into_iter().any(|token| match token {
        TokenTree::Ident(name) => name == "coverage" || name == "clippy",
        TokenTree::Group(group) => mentions_switched_off_check(group.stream()),
        _ => false,
    })
}

/// The tokens written without spaces: `not(coverage)`, `clippy::too_many_arguments`.
fn render(stream: TokenStream) -> String {
    let mut text = String::new();
    for token in stream {
        match token {
            TokenTree::Group(group) => {
                let (open, close) = delimiters(group.delimiter());
                text.push_str(open);
                text.push_str(&render(group.stream()));
                text.push_str(close);
            }
            other => text.push_str(&other.to_string()),
        }
    }
    text
}

fn delimiters(delimiter: Delimiter) -> (&'static str, &'static str) {
    match delimiter {
        Delimiter::Parenthesis => ("(", ")"),
        Delimiter::Brace => ("{", "}"),
        Delimiter::Bracket => ("[", "]"),
        Delimiter::None => ("", ""),
    }
}
