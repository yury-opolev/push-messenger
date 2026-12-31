//! The assertion of a computer: as an agent's, with a type of its own, the purpose (`act`) and
//! for a session its reference (`sid`). So a note for one purpose or session is worth nothing
//! for another.

use serde::Deserialize;

use super::jws::{self, CommonClaims};

/// The required `typ` header.
pub(crate) const COMPUTER_TOKEN_TYPE: &str = "push-computer+jwt";

/// What a computer asks for with an assertion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Purpose {
    Connect,
    /// Sign in the agent of the session with this reference.
    Session(String),
    Disconnect,
    /// Learn whether its owner has approved it.
    Status,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Claims {
    aud: String,
    iat: i64,
    exp: i64,
    jti: String,
    act: String,
    sid: Option<String>,
}

/// A checked assertion of a computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ComputerAssertion {
    /// The thumbprint of the computer's key.
    pub thumbprint: String,
    pub jti: String,
    pub exp: i64,
    pub purpose: Purpose,
}

/// Checks `token` at `now` for `audience`. The reason of a refusal is a short constant for the
/// security log.
pub(crate) fn verify(
    token: &str,
    audience: &str,
    now: i64,
) -> Result<ComputerAssertion, &'static str> {
    let opened = jws::open(token, COMPUTER_TOKEN_TYPE)?;
    let claims: Claims = jws::parse_object(&opened.payload, None).ok_or("claims")?;
    let common = CommonClaims {
        aud: &claims.aud,
        iat: claims.iat,
        exp: claims.exp,
        jti: &claims.jti,
    };
    common.check(audience, now)?;
    Ok(ComputerAssertion {
        thumbprint: opened.thumbprint,
        jti: claims.jti,
        exp: claims.exp,
        purpose: purpose(&claims.act, claims.sid).ok_or("purpose")?,
    })
}

/// Only a session has a reference, and it must have one.
fn purpose(act: &str, sid: Option<String>) -> Option<Purpose> {
    match (act, sid) {
        ("connect", None) => Some(Purpose::Connect),
        ("disconnect", None) => Some(Purpose::Disconnect),
        ("status", None) => Some(Purpose::Status),
        ("session", Some(sid)) if is_session_reference(&sid) => Some(Purpose::Session(sid)),
        _ => None,
    }
}

/// 16 to 128 characters of `A-Z a-z 0-9 - _`.
fn is_session_reference(sid: &str) -> bool {
    (16..=128).contains(&sid.len())
        && sid
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::agent_key::testing::TestKey;

    const AUDIENCE: &str = "https://api.example.com";
    const NOW: i64 = 1_800_000_000;
    const SID: &str = "0123456789abcdef";

    fn claims(changes: Value) -> Value {
        let mut claims = json!({"aud": AUDIENCE, "iat": NOW, "exp": NOW + 120,
            "jti": "abcdefghijklmnop0123", "act": "connect"});
        for (name, value) in changes.as_object().unwrap() {
            claims[name] = value.clone();
        }
        claims
    }

    fn check(key: &TestKey, changes: Value) -> Result<Purpose, &'static str> {
        let token = key.sign(&key.computer_header(), &claims(changes));
        verify(&token, AUDIENCE, NOW).map(|assertion| {
            assert_eq!(assertion.thumbprint, key.thumbprint());
            assert_eq!(assertion.jti, "abcdefghijklmnop0123");
            assert_eq!(assertion.exp, NOW + 120);
            assertion.purpose
        })
    }

    #[test]
    fn each_purpose_is_read() {
        let key = TestKey::generate();
        assert_eq!(check(&key, json!({})), Ok(Purpose::Connect));
        assert_eq!(
            check(&key, json!({"act": "disconnect"})),
            Ok(Purpose::Disconnect)
        );
        assert_eq!(check(&key, json!({"act": "status"})), Ok(Purpose::Status));
        for sid in [SID.to_owned(), "a-_9".repeat(32)] {
            assert_eq!(
                check(&key, json!({"act": "session", "sid": sid})),
                Ok(Purpose::Session(sid))
            );
        }
    }

    #[test]
    fn a_purpose_without_its_own_claims_is_refused() {
        let key = TestKey::generate();
        for (changes, reason) in [
            (json!({"act": "session"}), "purpose"),
            (json!({"act": "connect", "sid": SID}), "purpose"),
            (json!({"act": "disconnect", "sid": SID}), "purpose"),
            (json!({"act": "status", "sid": SID}), "purpose"),
            (json!({"act": "refresh"}), "purpose"),
            (json!({"act": "session", "sid": &SID[1..]}), "purpose"),
            (json!({"act": "session", "sid": "a".repeat(129)}), "purpose"),
            (
                json!({"act": "session", "sid": "0123456789abcde."}),
                "purpose",
            ),
            (json!({"act": null}), "claims"),
            (json!({"sub": "x"}), "claims"),
            (json!({"aud": "https://other.example"}), "audience"),
            (json!({"exp": NOW + 301}), "lifetime"),
            (json!({"iat": NOW - 200, "exp": NOW - 60}), "expired"),
        ] {
            assert_eq!(check(&key, changes.clone()), Err(reason), "{changes}");
        }
    }

    #[test]
    fn the_types_are_not_accepted_in_place_of_each_other() {
        let key = TestKey::generate();
        let agent = json!({"aud": AUDIENCE, "iat": NOW, "exp": NOW + 120,
            "jti": "abcdefghijklmnop0123"});
        let as_agent = key.sign(&key.header(), &agent);
        assert!(jws::verify(&as_agent, AUDIENCE, NOW).is_ok());
        assert_eq!(verify(&as_agent, AUDIENCE, NOW), Err("type"));
        let as_computer = key.sign(&key.computer_header(), &claims(json!({})));
        assert_eq!(jws::verify(&as_computer, AUDIENCE, NOW), Err("type"));
    }
}
