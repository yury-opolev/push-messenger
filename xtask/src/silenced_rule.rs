//! One place where a rule is switched off.

/// A rule that code or a settings file turns off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SilencedRule {
    /// What is switched off, such as `allow(dead_code)`. It is the end of the key in the list.
    pub rule: String,
    /// The line (1-based) of the first token.
    pub line: usize,
}
