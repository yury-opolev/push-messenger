//! A stand-in OpenID provider for tests. Its key set is served by Entra's stub, with the
//! same public test keys: nothing may ever trust them.

use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jsonwebtoken::Algorithm;
use serde_json::{Value, json};

use super::{OidcSettings, OidcSignIn};
use crate::entra::KeyTiming;
use crate::entra::testing::{KEY_A, StubOpenId, TENANT, sign, unix_now};

/// The issuer of the stub's tokens.
pub(crate) const ISSUER: &str = "https://accounts.example.com";
/// The client id the stub's tokens are for.
pub(crate) const CLIENT_ID: &str = "web-app.clients.example.com";
/// A second client id its settings accept.
pub(crate) const OTHER_CLIENT_ID: &str = "second-app.clients.example.com";

/// `claims` signed with [`KEY_A`] under exactly the JSON text `header`.
pub(crate) fn sign_with_header(header: &str, claims: &Value) -> String {
    let message = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(header),
        URL_SAFE_NO_PAD.encode(claims.to_string())
    );
    let signature =
        jsonwebtoken::crypto::sign(message.as_bytes(), &KEY_A.encoding(), Algorithm::RS256)
            .expect("signing with a test key");
    format!("{message}.{signature}")
}

pub(crate) struct StubProvider {
    /// Serves the keys: publish others, count fetches, let it fail.
    pub(crate) openid: StubOpenId,
}

impl StubProvider {
    pub(crate) async fn start() -> Self {
        Self {
            openid: StubOpenId::start().await,
        }
    }

    /// Settings of provider `google` that trust this stub, for sessions of a day.
    pub(crate) fn settings(&self) -> OidcSettings {
        OidcSettings {
            id: "google".to_owned(),
            issuer: ISSUER.to_owned(),
            jwks_url: format!("{}{TENANT}/discovery/v2.0/keys", self.openid.authority()),
            client_ids: vec![CLIENT_ID.to_owned(), OTHER_CLIENT_ID.to_owned()],
            max_session: Duration::from_secs(24 * 3600),
        }
    }

    /// A sign-in that trusts this stub and asks it again without waiting.
    pub(crate) fn sign_in(&self) -> OidcSignIn {
        let timing = KeyTiming {
            unknown_kid_cooldown: Duration::ZERO,
            retry_after_failure: Duration::ZERO,
            fetch_timeout: Duration::from_secs(2),
            ..KeyTiming::default()
        };
        OidcSignIn::with_timing(self.settings(), timing).expect("a sign-in for the stub")
    }

    /// The claims of a fresh ID token for the user `subject`.
    pub(crate) fn claims(&self, subject: &str) -> Value {
        let now = unix_now();
        json!({
            "iss": ISSUER,
            "aud": CLIENT_ID,
            "azp": CLIENT_ID,
            "sub": subject,
            "iat": now,
            "exp": now + 3600,
            "name": "Test Person",
            "email": "test.person@example.com",
            "email_verified": true,
        })
    }

    /// A good ID token of the user `subject`.
    pub(crate) fn token(&self, subject: &str) -> String {
        sign(KEY_A, &self.claims(subject))
    }
}
