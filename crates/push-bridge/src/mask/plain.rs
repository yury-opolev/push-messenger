//! What looks like a secret to a pattern and is none. Each one is shown in full, so it must be certain.

use std::sync::LazyLock;

use regex::Regex;

use super::{Found, MASK, regex};

/// A variable by its name. A password of capitals after a `$` is not likely.
static VARIABLE: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^\$(?:env:)?(?:[A-Z_][A-Z0-9_]*|\{[A-Z_][A-Z0-9_]*\})$"));

/// Bytes that are looked at around a place, so that many places in a long text take no long time. What
/// is not clear within them counts as a secret.
const NEAR: usize = 4_096;
/// Bytes of a variable, its quotes and what ends it.
const WORD: usize = 256;

/// What stands before a header of `curl`.
static HEADER: LazyLock<Regex> = LazyLock::new(|| regex(r"\s(?:-H|--header)[ =]?$"));

/// A git command that takes commits, up to a commit. No other word of it can have a token behind it.
static GIT: LazyLock<Regex> = LazyLock::new(|| {
    regex(concat!(
        r#"(?:^|[;&|(`"]|\\n)\s*git(?:\s+-C\s+[^\s"';&|]+)?\s+"#,
        r"(?:checkout|show|switch|revert|cherry-pick|reset|log|diff|merge|rebase|branch|tag|blame",
        r"|cat-file|merge-base|rev-parse|rev-list|describe|ls-tree|archive|worktree|bisect)",
        r"(?:\s+[A-Za-z0-9_./^~-]+)*\s+(?:[0-9a-f]{40}\.{2,3})?$",
    ))
});

/// Whether `value` is the name of a variable and nothing else.
pub(super) fn is_variable(value: &str) -> bool {
    VARIABLE.is_match(value)
}

impl Found<'_> {
    /// The value of a pair or of a flag that is shown.
    pub(super) fn is_no_secret(&self) -> bool {
        self.takes_no_value() || self.is_judged() || self.is_closing_quote() || self.is_named()
    }

    fn name(&self) -> &str {
        &self.caps["name"]
    }

    fn before(&self) -> &str {
        &self.text[..self.caps.get_match().start()]
    }

    /// The line before it; `None` when that is too long.
    fn line_before(&self) -> Option<&str> {
        let before = self.before();
        let near = last(before, NEAR);
        match near.rsplit_once('\n') {
            Some((_, line)) => Some(line),
            None => (near.len() == before.len()).then_some(near),
        }
    }

    /// The value and a little of what follows.
    fn value_and_rest(&self) -> &str {
        let start = self.caps.name("value").map_or(0, |value| value.start());
        first(&self.text[start..], WORD)
    }

    /// `--password-stdin` is a flag without a value.
    fn takes_no_value(&self) -> bool {
        self.name().starts_with("--") && self.name().ends_with("-stdin")
    }

    /// The password of an address, which [`super::ADDRESS`] found before.
    fn is_judged(&self) -> bool {
        let (password, _) = self.value_and_rest().split_once('@').unwrap_or_default();
        let is_password = password == MASK || is_variable(password);
        is_password && self.before().ends_with("://")
    }

    /// The quote that began before the name ends here, and nothing stands behind it:
    /// `grep "password:" src/`.
    fn is_closing_quote(&self) -> bool {
        let quotes = ["\\\"", "\"", "'"];
        let quote = quotes.iter().find(|quote| self.name().starts_with(**quote));
        let Some(quote) = quote.filter(|quote| !self.name()[quote.len()..].contains(**quote))
        else {
            return false;
        };
        let behind = self.value_and_rest().strip_prefix(quote);
        !self.caps["delimiter"].ends_with([' ', '\t'])
            && behind.is_some_and(|behind| behind.is_empty() || behind.starts_with([' ', '\n']))
    }

    /// A variable in a command, bare or in double quotes. In single quotes, in JSON and in YAML it is
    /// the text itself.
    fn is_named(&self) -> bool {
        let value = self.value_and_rest();
        let is_header =
            self.name().starts_with(['"', '\\']) && HEADER.is_match(last(self.before(), WORD));
        let is_of_command = !self.caps["delimiter"].contains(':') || is_header;
        let is_outside_of_single_quotes = |line: &str| line.matches('\'').count().is_multiple_of(2);
        is_of_command
            && !self.name().ends_with(['"', '\''])
            && is_variable_before_an_end(value)
            && self.line_before().is_some_and(is_outside_of_single_quotes)
    }

    /// A full commit in a git command.
    pub(super) fn is_git_hash(&self) -> bool {
        let hash = self.caps.get_match();
        let is_hash = hash.len() == 40
            && hash
                .as_str()
                .chars()
                .all(|c| matches!(c, '0'..='9' | 'a'..='f'));
        let behind = self.text[hash.end()..].chars().next();
        let is_ended = behind.is_none_or(|c| c.is_whitespace() || "\"\\;&|):.^~".contains(c));
        is_hash && is_ended && self.line_before().is_some_and(|line| GIT.is_match(line))
    }
}

/// Whether `value` begins with a variable, bare or whole in double quotes, and the word ends there.
fn is_variable_before_an_end(value: &str) -> bool {
    let is_end = |rest: &str| {
        rest.is_empty() || rest.starts_with(|c: char| c.is_whitespace() || ";&|)".contains(c))
    };
    for quote in ["\\\"", "\""] {
        if let Some((inner, rest)) = value
            .strip_prefix(quote)
            .and_then(|value| value.split_once(quote))
        {
            // In JSON, the quote of the text can stand behind it.
            return is_variable(inner) && (is_end(rest) || rest.starts_with(['"', '\\']));
        }
    }
    let end = value.find(|c: char| c.is_whitespace() || ";&|)\"\\".contains(c));
    let (word, rest) = value.split_at(end.unwrap_or(value.len()));
    is_variable(word) && (is_end(rest) || rest.starts_with(['"', '\\']))
}

/// The end of `text`, of at most `size` bytes.
fn last(text: &str, size: usize) -> &str {
    let from = (text.len().saturating_sub(size)..).find(|at| text.is_char_boundary(*at));
    &text[from.unwrap_or(0)..]
}

/// The beginning of `text`, of at most `size` bytes.
fn first(text: &str, size: usize) -> &str {
    let to = (0..=text.len().min(size)).rfind(|at| text.is_char_boundary(*at));
    &text[..to.unwrap_or(0)]
}
