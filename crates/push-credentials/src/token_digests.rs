//! Operator tokens kept as SHA-256 digests, so a presented token is compared in constant time
//! and the tokens themselves are never held.

use sha2::{Digest, Sha256};

/// The digests of the operator tokens a call may present: the primary and, while a rollover
/// overlaps, the secondary.
#[derive(Clone, PartialEq, Eq)]
pub struct TokenDigests {
    primary: [u8; 32],
    secondary: Option<[u8; 32]>,
}

impl std::fmt::Debug for TokenDigests {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("TokenDigests(<redacted>)")
    }
}

impl TokenDigests {
    pub fn new(primary: &str, secondary: Option<&str>) -> Self {
        Self {
            primary: digest(primary),
            secondary: secondary.map(digest),
        }
    }

    /// Whether `presented` is one of the tokens, compared in constant time.
    pub fn admits(&self, presented: &str) -> bool {
        let presented = digest(presented);
        let secondary = self
            .secondary
            .as_ref()
            .is_some_and(|expected| same(&presented, expected));
        same(&presented, &self.primary) | secondary
    }
}

fn digest(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

fn same(left: &[u8; 32], right: &[u8; 32]) -> bool {
    left.iter()
        .zip(right)
        .fold(0u8, |difference, (a, b)| difference | (a ^ b))
        == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_primary_and_the_secondary_are_admitted() {
        let digests = TokenDigests::new("primary-token", Some("secondary-token"));

        assert!(digests.admits("primary-token"));
        assert!(digests.admits("secondary-token"));
    }

    #[test]
    fn other_tokens_of_any_length_are_refused() {
        let digests = TokenDigests::new("primary-token", None);

        for other in ["", "primary-toke", "primary-token ", "secondary-token"] {
            assert!(!digests.admits(other), "{other:?}");
        }
    }

    #[test]
    fn debug_never_shows_a_token_or_digest() {
        let digests = TokenDigests::new("primary-token", Some("secondary-token"));

        assert_eq!(format!("{digests:?}"), "TokenDigests(<redacted>)");
    }
}
