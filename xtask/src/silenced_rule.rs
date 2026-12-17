//! One place where a rule is switched off.

/// A rule that code or a settings file turns off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SilencedRule {
    /// What is switched off, such as `allow(dead_code)`. It is part of the key in the list.
    pub rule: String,
    /// The line (1-based) of the first token.
    pub line: usize,
    /// True for `#![...]` and for a settings file: the rule is off for a whole file or crate,
    /// not for one item.
    pub is_whole_file: bool,
}

impl SilencedRule {
    /// A rule that a settings file switches off, for the whole crate.
    pub fn in_settings(rule: &str, line: usize) -> SilencedRule {
        SilencedRule {
            rule: rule.to_string(),
            line,
            is_whole_file: true,
        }
    }
}
