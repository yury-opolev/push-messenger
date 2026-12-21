//! The variables that Coda never inherits.

use crate::enroll_code::ENROLL_CODE_ENV;

/// Environment variables never passed to Coda: in Coda's Rust engine
/// `CODA_SERVE_API_KEY` is an LLM credential, not the bridge's to set, and the owner's
/// one-time code is not Coda's to read.
pub const REMOVED_ENV: [&str; 3] = [
    "CODA_SERVE_API_KEY",
    push_mcp_connections::LINK_ENV,
    ENROLL_CODE_ENV,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coda_does_not_inherit_the_enrolment_code() {
        assert!(REMOVED_ENV.contains(&"PUSH_AGENT_ENROLL_CODE"));
        assert!(REMOVED_ENV.contains(&push_mcp_connections::LINK_ENV));
    }
}
