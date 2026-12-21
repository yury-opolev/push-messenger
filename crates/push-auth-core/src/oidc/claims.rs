//! The claims of an ID token whose signature holds: who made it, for which app, when and
//! for whom. All claim checks are here, and none is left to the JWT library, which passes
//! over a claim of an unexpected type.

use serde::Deserialize;
use serde_json::{Map, Number, Value};

use super::OidcSettings;
use crate::entra::LEEWAY_SECONDS;
use crate::identity::{MAX_SUBJECT_CHARS, Principal, informational};

/// Clock error allowed on each time.
const CLOCK_SKEW_SECONDS: i64 = LEEWAY_SECONDS as i64;
/// The oldest token accepted. The server cannot check the `nonce`, which the browser made,
/// so a stolen token must stop working soon.
const MAX_AGE_SECONDS: i64 = 600;

/// The claims read from an ID token. A claim of the wrong JSON type, or one given twice,
/// makes the whole token malformed. No `Debug`: it holds the person.
#[derive(Deserialize)]
pub(super) struct IdTokenClaims {
    iss: Option<String>,
    aud: Option<Audience>,
    azp: Option<String>,
    sub: Option<String>,
    exp: Option<NumericDate>,
    iat: Option<NumericDate>,
    nbf: Option<NumericDate>,
    name: Option<String>,
    email: Option<String>,
    /// A boolean, or the text "true" from Apple.
    email_verified: Option<Value>,
}

/// Whole seconds since 1970. A fraction is rounded down.
#[derive(Clone, Copy, PartialEq, PartialOrd, Deserialize)]
#[serde(from = "Number")]
struct NumericDate(i64);

impl From<Number> for NumericDate {
    fn from(number: Number) -> Self {
        // The conversion of a float stops at the smallest and the largest whole number.
        let rounded = || number.as_f64().unwrap_or_default().floor() as i64;
        Self(number.as_i64().unwrap_or_else(rounded))
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Audience {
    One(String),
    List(Vec<String>),
}

impl Audience {
    /// The audience, if it is exactly one.
    fn single(&self) -> Option<&str> {
        match self {
            Self::One(audience) => Some(audience),
            Self::List(audiences) => match audiences.as_slice() {
                [audience] => Some(audience),
                _ => None,
            },
        }
    }
}

impl IdTokenClaims {
    /// The person the claims name, if they are acceptable at `now`; else the reason for the
    /// security log. `every_claim` is the whole payload, for an admission rule. An address
    /// that the provider did not verify is left out of both.
    pub(super) fn principal(
        self,
        settings: &OidcSettings,
        now: i64,
        mut every_claim: Map<String, Value>,
    ) -> Result<Principal, &'static str> {
        self.check_source(settings)?;
        self.check_times(now)?;
        let name = informational(self.name.as_deref());
        let email = if self.is_email_verified() {
            informational(self.email.as_deref())
        } else {
            every_claim.remove("email");
            None
        };
        let subject = self.sub.filter(|subject| is_subject(subject));
        Ok(Principal {
            provider: settings.id.clone(),
            issuer: settings.issuer.clone(),
            subject: subject.ok_or("subject")?,
            name,
            email,
            claims: every_claim,
        })
    }

    /// Who made the token, and for which app.
    fn check_source(&self, settings: &OidcSettings) -> Result<(), &'static str> {
        if self.iss.as_deref() != Some(settings.issuer.as_str()) {
            return Err("issuer");
        }
        let audience = self.aud.as_ref().and_then(Audience::single);
        if !audience.is_some_and(|audience| settings.accepts(audience)) {
            return Err("audience");
        }
        if self.azp.as_ref().is_some_and(|app| !settings.accepts(app)) {
            return Err("client_app");
        }
        Ok(())
    }

    fn check_times(&self, now: i64) -> Result<(), &'static str> {
        let (Some(NumericDate(expires)), Some(NumericDate(issued))) = (self.exp, self.iat) else {
            return Err("malformed");
        };
        let latest_start = now.saturating_add(CLOCK_SKEW_SECONDS);
        if expires <= now.saturating_sub(CLOCK_SKEW_SECONDS) {
            return Err("expired");
        }
        if issued < now.saturating_sub(MAX_AGE_SECONDS + CLOCK_SKEW_SECONDS) {
            return Err("too_old");
        }
        if issued > latest_start {
            return Err("issued_in_future");
        }
        if self
            .nbf
            .is_some_and(|NumericDate(start)| start > latest_start)
        {
            return Err("not_yet_valid");
        }
        Ok(())
    }

    fn is_email_verified(&self) -> bool {
        match &self.email_verified {
            Some(Value::Bool(verified)) => *verified,
            Some(Value::String(verified)) => verified == "true",
            _ => false,
        }
    }
}

/// Whether the account store can keep `subject`.
fn is_subject(subject: &str) -> bool {
    (1..=MAX_SUBJECT_CHARS).contains(&subject.chars().count())
        && !subject.chars().any(char::is_control)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::json;

    use super::*;

    const NOW: i64 = 1_800_000_000;

    fn settings() -> OidcSettings {
        OidcSettings {
            id: "google".to_owned(),
            issuer: "https://accounts.example.com".to_owned(),
            jwks_url: "https://keys.example.com/certs".to_owned(),
            client_ids: vec!["web-app".to_owned()],
            max_session: Duration::from_secs(3600),
        }
    }

    /// The verdict at [`NOW`] on good claims with `name` changed to `value`.
    fn verdict(name: &str, value: Value) -> Result<(), &'static str> {
        let mut claims = json!({
            "iss": "https://accounts.example.com", "aud": "web-app", "sub": "s",
            "iat": NOW, "exp": NOW + 3600,
        });
        claims[name] = value;
        let claims: IdTokenClaims = serde_json::from_value(claims).map_err(|_| "malformed")?;
        claims.principal(&settings(), NOW, Map::new()).map(|_| ())
    }

    #[test]
    fn the_end_may_be_less_than_60_seconds_ago() {
        assert_eq!(verdict("exp", json!(NOW - 59)), Ok(()));
        assert_eq!(verdict("exp", json!(NOW - 60)), Err("expired"));
        assert_eq!(verdict("exp", json!(i64::MIN)), Err("expired"));
    }

    #[test]
    fn a_token_may_be_660_seconds_old() {
        assert_eq!(verdict("iat", json!(NOW - 660)), Ok(()));
        assert_eq!(verdict("iat", json!(NOW - 661)), Err("too_old"));
        assert_eq!(verdict("iat", json!(i64::MIN)), Err("too_old"));
    }

    #[test]
    fn a_token_may_be_issued_60_seconds_ahead() {
        assert_eq!(verdict("iat", json!(NOW + 60)), Ok(()));
        assert_eq!(verdict("iat", json!(NOW + 61)), Err("issued_in_future"));
        assert_eq!(verdict("iat", json!(i64::MAX)), Err("issued_in_future"));
    }

    #[test]
    fn a_token_may_start_60_seconds_ahead() {
        assert_eq!(verdict("nbf", json!(NOW + 60)), Ok(()));
        assert_eq!(verdict("nbf", json!(NOW + 61)), Err("not_yet_valid"));
    }

    #[test]
    fn a_claim_of_another_type_is_malformed() {
        for (name, value) in [
            ("iss", json!(["https://accounts.example.com"])),
            ("aud", json!(7)),
            ("azp", json!(["web-app"])),
            ("sub", json!(7)),
            ("exp", json!("1900000000")),
            ("nbf", json!("1700000000")),
        ] {
            assert_eq!(verdict(name, value), Err("malformed"), "{name}");
        }
    }

    /// RFC 7519 allows a fraction of a second. It is rounded down.
    #[test]
    fn a_time_may_have_a_fraction() {
        let now = NOW as f64;
        for (name, seconds, expected) in [
            ("exp", now - 59.5, Err("expired")),
            ("exp", now - 58.5, Ok(())),
            ("iat", now - 660.5, Err("too_old")),
            ("iat", now + 60.5, Ok(())),
            ("iat", now + 61.5, Err("issued_in_future")),
            ("nbf", now + 60.5, Ok(())),
            ("nbf", now + 61.5, Err("not_yet_valid")),
            ("exp", -1e300, Err("expired")),
            ("iat", 1e300, Err("issued_in_future")),
        ] {
            assert_eq!(verdict(name, json!(seconds)), expected, "{name}");
        }
        assert_eq!(verdict("iat", json!(u64::MAX)), Err("issued_in_future"));
    }

    #[test]
    fn no_audience_at_all_is_refused() {
        assert_eq!(verdict("aud", json!([])), Err("audience"));
        assert_eq!(verdict("aud", Value::Null), Err("audience"));
    }

    #[test]
    fn an_empty_subject_or_one_with_control_characters_is_refused() {
        assert_eq!(verdict("sub", json!("")), Err("subject"));
        assert_eq!(verdict("sub", json!("a\u{0}b")), Err("subject"));
    }
}
