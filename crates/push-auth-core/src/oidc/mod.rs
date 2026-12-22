//! Sign-in with the ID token of any OpenID provider, such as Google or Apple: auth-svc
//! checks the token against the provider's published keys and finds the user by its
//! issuer and subject. It holds no client secret. Tokens, subjects, names and email
//! addresses are never logged.

mod claims;
mod settings;
#[cfg(test)]
pub(crate) mod testing;

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jsonwebtoken::errors::ErrorKind;
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use serde::de::{DeserializeOwned, IgnoredAny};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};

use crate::identity::{AuthenticationError, Authenticator, Principal};
use crate::service::{Auth, unix_now};
use crate::signing_keys::{KeyCache, KeyTiming, http_client, json_document, rsa_keys};
use claims::IdTokenClaims;
pub use settings::OidcSettings;

/// The longest token accepted, in bytes.
const MAX_TOKEN_BYTES: usize = 8 * 1024;
/// The longest key id accepted, in bytes.
const MAX_KEY_ID_BYTES: usize = 128;

/// Checks the ID tokens of one provider: RS256 with a key the provider publishes, then its
/// issuer, audience, times and subject. A refusal is logged by the identity middleware.
pub struct OidcSignIn {
    settings: OidcSettings,
    http: reqwest::Client,
    timing: KeyTiming,
    keys: KeyCache,
}

impl fmt::Debug for OidcSignIn {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OidcSignIn")
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

impl OidcSignIn {
    /// A sign-in for `settings`, whose keys are kept as Entra ID's are. Both addresses must
    /// be `https`: whoever can change the keys on their way can make tokens.
    pub fn new(settings: OidcSettings) -> Result<Self, String> {
        settings
            .check_addresses()
            .map_err(|problem| format!("provider {}: {problem}", settings.id))?;
        Self::build(settings, KeyTiming::default())
    }

    /// For a stub without `https`, with key timings of the test's own.
    #[cfg(test)]
    pub(crate) fn with_timing(settings: OidcSettings, timing: KeyTiming) -> Result<Self, String> {
        Self::build(settings, timing)
    }

    fn build(settings: OidcSettings, timing: KeyTiming) -> Result<Self, String> {
        let http = http_client(timing)
            .map_err(|_| "cannot build the HTTP client for an OpenID provider".to_owned())?;
        Ok(Self {
            settings,
            http,
            timing,
            keys: KeyCache::default(),
        })
    }

    /// The published key `kid`, if there is one. A failed fetch is logged.
    async fn key(&self, kid: &str) -> Result<Option<DecodingKey>, AuthenticationError> {
        let fetch = || async {
            self.fetch_keys().await.inspect_err(|error| {
                tracing::warn!(
                    provider = %self.settings.id,
                    %error,
                    "cannot fetch the signing keys of an OpenID provider"
                );
            })
        };
        self.keys
            .key(kid, self.timing, fetch)
            .await
            .map_err(AuthenticationError::Unavailable)
    }

    async fn fetch_keys(&self) -> Result<HashMap<String, DecodingKey>, String> {
        rsa_keys(json_document(&self.http, &self.settings.jwks_url).await?)
    }
}

impl Auth {
    /// The service also offering each of `providers` at `/v1/auth/{its id}`. No id may be
    /// that of another sign-in: two equal routes make the router panic. The ids of one list
    /// of [`OidcSettings::parse_list`] differ from each other and from the built-in ones.
    pub fn with_oidc(mut self, providers: Vec<OidcSignIn>) -> Self {
        self.oidc = providers.into_iter().map(Arc::new).collect();
        self
    }
}

#[async_trait]
impl Authenticator for OidcSignIn {
    fn provider(&self) -> &str {
        &self.settings.id
    }

    fn max_session(&self) -> Duration {
        self.settings.max_session
    }

    async fn authenticate(&self, token: &str) -> Result<Principal, AuthenticationError> {
        let kid = key_id(token).map_err(AuthenticationError::Rejected)?;
        let key = self
            .key(&kid)
            .await?
            .ok_or(AuthenticationError::Rejected("unknown_key"))?;
        let every_claim = signed_claims(token, &key).map_err(AuthenticationError::Rejected)?;
        let claims: IdTokenClaims = decode_part(token, 1).map_err(AuthenticationError::Rejected)?;
        claims
            .principal(&self.settings, unix_now(), every_claim)
            .map_err(AuthenticationError::Rejected)
    }

    async fn warm(&self) {
        let provider = &self.settings.id;
        match self.keys.warm(|| self.fetch_keys()).await {
            Some(Ok(())) => {
                tracing::info!(%provider, "fetched the signing keys of an OpenID provider");
            }
            Some(Err(error)) => tracing::warn!(
                %provider,
                %error,
                "cannot fetch the signing keys of an OpenID provider yet; sign-ins try again"
            ),
            None => {}
        }
    }
}

#[derive(Deserialize)]
struct TokenHeader {
    #[serde(default)]
    alg: String,
    #[serde(default)]
    kid: String,
    /// Whether the header has the member `crit`, whatever its value.
    #[serde(default, rename = "crit", deserialize_with = "is_there")]
    has_critical_members: bool,
}

fn is_there<'de, D: Deserializer<'de>>(member: D) -> Result<bool, D::Error> {
    IgnoredAny::deserialize(member).map(|_| true)
}

/// The id of the key that `token` says it is signed with. Refuses what cannot be a good
/// token before any key is fetched.
fn key_id(token: &str) -> Result<String, &'static str> {
    if token.len() > MAX_TOKEN_BYTES || token.split('.').count() != 3 {
        return Err("malformed");
    }
    let header: TokenHeader = decode_part(token, 0)?;
    if header.alg != "RS256" {
        return Err("algorithm");
    }
    // RFC 7515, 4.1.11: refuse members that must be understood; none is understood here.
    if header.has_critical_members {
        return Err("critical_header");
    }
    if !(1..=MAX_KEY_ID_BYTES).contains(&header.kid.len()) {
        return Err("malformed");
    }
    Ok(header.kid)
}

/// The whole payload of `token`, if `key` signed it. The library checks the signature
/// only; the claims are checked by [`IdTokenClaims::principal`].
fn signed_claims(token: &str, key: &DecodingKey) -> Result<Map<String, Value>, &'static str> {
    let mut validation = Validation::new(Algorithm::RS256);
    validation.required_spec_claims.clear();
    validation.validate_exp = false;
    validation.validate_aud = false;
    match jsonwebtoken::decode(token, key, &validation) {
        Ok(verified) => Ok(verified.claims),
        Err(error) if *error.kind() == ErrorKind::InvalidSignature => Err("signature"),
        Err(_) => Err("malformed"),
    }
}

/// Part `index` of `token` as JSON. Unlike a map, a struct refuses a member given twice.
fn decode_part<T: DeserializeOwned>(token: &str, index: usize) -> Result<T, &'static str> {
    token
        .split('.')
        .nth(index)
        .and_then(|part| URL_SAFE_NO_PAD.decode(part).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or("malformed")
}

#[cfg(test)]
mod tests {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use jsonwebtoken::{EncodingKey, Header};
    use serde_json::json;

    use super::testing::{CLIENT_ID, ISSUER, OTHER_CLIENT_ID, StubProvider, sign_with_header};
    use super::*;
    use crate::entra::testing::{KEY_A, KEY_B, sign, sign_as, sign_raw, unix_now, with_algorithm};
    use crate::error::AuthError;

    const SUBJECT: &str = "subject-0001";

    /// The good claims with one claim changed.
    fn with(provider: &StubProvider, name: &str, value: Value) -> Value {
        let mut claims = provider.claims(SUBJECT);
        claims[name] = value;
        claims
    }

    /// The good claims without one claim.
    fn without(provider: &StubProvider, name: &str) -> Value {
        let mut claims = provider.claims(SUBJECT);
        claims.as_object_mut().unwrap().remove(name);
        claims
    }

    async fn principal(claims: &Value) -> Principal {
        let provider = StubProvider::start().await;
        provider
            .sign_in()
            .authenticate(&sign(KEY_A, claims))
            .await
            .unwrap()
    }

    /// Asserts that `token` is refused for `reason`, and that the good token is accepted
    /// by the same sign-in, so that nothing else is wrong.
    async fn assert_refused(provider: &StubProvider, token: &str, reason: &'static str) {
        let sign_in = provider.sign_in();
        assert!(sign_in.authenticate(&provider.token(SUBJECT)).await.is_ok());
        assert_eq!(
            sign_in.authenticate(token).await.map(|_| "accepted"),
            Err(AuthenticationError::Rejected(reason))
        );
    }

    async fn assert_claim_refused(name: &str, value: Value, reason: &'static str) {
        let provider = StubProvider::start().await;
        let token = sign(KEY_A, &with(&provider, name, value));
        assert_refused(&provider, &token, reason).await;
    }

    #[test]
    fn a_sign_in_takes_https_addresses_only() {
        let good = OidcSettings {
            id: "google".to_owned(),
            issuer: ISSUER.to_owned(),
            jwks_url: "https://keys.example.com/certs".to_owned(),
            client_ids: vec![CLIENT_ID.to_owned()],
            max_session: Duration::from_secs(3600),
        };
        assert!(OidcSignIn::new(good.clone()).is_ok());
        let keys = OidcSettings {
            jwks_url: "http://keys.example.com/certs".to_owned(),
            ..good.clone()
        };
        let error = OidcSignIn::new(keys).unwrap_err();
        assert!(error.contains("jwks_url must be"), "{error}");
        let issuer = OidcSettings {
            issuer: "http://accounts.example.com".to_owned(),
            ..good
        };
        let error = OidcSignIn::new(issuer).unwrap_err();
        assert!(error.contains("issuer must be"), "{error}");
    }

    #[tokio::test]
    async fn a_good_token_names_its_person() {
        let provider = StubProvider::start().await;
        let sign_in = provider.sign_in();
        let checker: &dyn Authenticator = &sign_in;
        assert_eq!(checker.provider(), "google");
        assert_eq!(checker.max_session(), Duration::from_secs(24 * 3600));
        let principal = checker
            .authenticate(&provider.token(SUBJECT))
            .await
            .unwrap();
        assert_eq!(principal.provider, "google");
        assert_eq!(principal.issuer, ISSUER);
        assert_eq!(principal.subject, SUBJECT);
        assert_eq!(principal.name.as_deref(), Some("Test Person"));
        assert_eq!(principal.email.as_deref(), Some("test.person@example.com"));
        assert_eq!(principal.claims["aud"], CLIENT_ID);
    }

    #[tokio::test]
    async fn a_token_without_the_optional_claims_is_accepted() {
        let now = unix_now();
        let claims = json!({
            "iss": ISSUER, "aud": [OTHER_CLIENT_ID], "sub": SUBJECT, "iat": now, "exp": now + 60,
        });
        let principal = principal(&claims).await;
        assert_eq!(principal.subject, SUBJECT);
        assert_eq!((principal.name, principal.email), (None, None));
    }

    #[tokio::test]
    async fn another_issuer_is_refused() {
        assert_claim_refused("iss", json!("https://accounts.example.com/"), "issuer").await;
    }

    #[tokio::test]
    async fn another_audience_is_refused() {
        assert_claim_refused("aud", json!("other.clients.example.com"), "audience").await;
    }

    #[tokio::test]
    async fn two_audiences_are_refused_even_when_both_are_known() {
        assert_claim_refused("aud", json!([CLIENT_ID, OTHER_CLIENT_ID]), "audience").await;
    }

    #[tokio::test]
    async fn an_expired_token_is_refused() {
        assert_claim_refused("exp", json!(unix_now() - 65), "expired").await;
    }

    #[tokio::test]
    async fn a_token_issued_too_long_ago_is_refused() {
        assert_claim_refused("iat", json!(unix_now() - 665), "too_old").await;
    }

    #[tokio::test]
    async fn a_token_issued_in_the_future_is_refused() {
        assert_claim_refused("iat", json!(unix_now() + 90), "issued_in_future").await;
    }

    #[tokio::test]
    async fn a_token_that_is_not_valid_yet_is_refused() {
        assert_claim_refused("nbf", json!(unix_now() + 90), "not_yet_valid").await;
    }

    #[tokio::test]
    async fn a_token_made_for_another_app_is_refused() {
        assert_claim_refused("azp", json!("other.clients.example.com"), "client_app").await;
    }

    #[tokio::test]
    async fn a_token_without_a_subject_is_refused() {
        let provider = StubProvider::start().await;
        let token = sign(KEY_A, &without(&provider, "sub"));
        assert_refused(&provider, &token, "subject").await;
    }

    #[tokio::test]
    async fn a_token_without_its_times_is_refused() {
        let provider = StubProvider::start().await;
        for name in ["exp", "iat"] {
            let token = sign(KEY_A, &without(&provider, name));
            assert_refused(&provider, &token, "malformed").await;
        }
    }

    #[tokio::test]
    async fn a_subject_of_129_characters_is_refused_and_of_128_is_not() {
        let longest = "é".repeat(128);
        assert_claim_refused("sub", json!(format!("{longest}é")), "subject").await;
        let provider = StubProvider::start().await;
        let token = provider.token(&longest);
        let principal = provider.sign_in().authenticate(&token).await.unwrap();
        assert_eq!(principal.subject, longest);
    }

    #[tokio::test]
    async fn the_algorithm_none_is_refused() {
        let provider = StubProvider::start().await;
        let token = with_algorithm("none", KEY_A.kid, &provider.claims(SUBJECT), "");
        assert_refused(&provider, &token, "algorithm").await;
    }

    /// The well-known trick: the public key used as the secret of HS256.
    #[tokio::test]
    async fn the_algorithm_hs256_is_refused() {
        let provider = StubProvider::start().await;
        let modulus = KEY_A.jwk()["n"].as_str().unwrap().to_owned();
        let header = Header {
            kid: Some(KEY_A.kid.to_owned()),
            ..Header::new(Algorithm::HS256)
        };
        let secret = EncodingKey::from_secret(&URL_SAFE_NO_PAD.decode(modulus).unwrap());
        let token = jsonwebtoken::encode(&header, &provider.claims(SUBJECT), &secret).unwrap();
        assert_refused(&provider, &token, "algorithm").await;
    }

    #[tokio::test]
    async fn the_algorithm_es256_is_refused() {
        let provider = StubProvider::start().await;
        let signature = URL_SAFE_NO_PAD.encode([1; 64]);
        let token = with_algorithm("ES256", KEY_A.kid, &provider.claims(SUBJECT), &signature);
        assert_refused(&provider, &token, "algorithm").await;
    }

    /// RFC 7515, 4.1.11: a header member that must be understood, and is not.
    #[tokio::test]
    async fn a_header_with_critical_members_is_refused() {
        let provider = StubProvider::start().await;
        for critical in [r#"["b64"]"#, "[]", "null"] {
            let header = format!(
                r#"{{"alg":"RS256","kid":"{}","b64":true,"crit":{critical}}}"#,
                KEY_A.kid
            );
            let token = sign_with_header(&header, &provider.claims(SUBJECT));
            assert_refused(&provider, &token, "critical_header").await;
        }
    }

    #[tokio::test]
    async fn the_type_in_the_header_does_not_matter() {
        let provider = StubProvider::start().await;
        for typ in ["", r#""typ":"JWT","#, r#""typ":"other","#] {
            let header = format!(r#"{{{typ}"alg":"RS256","kid":"{}"}}"#, KEY_A.kid);
            let token = sign_with_header(&header, &provider.claims(SUBJECT));
            assert!(provider.sign_in().authenticate(&token).await.is_ok());
        }
    }

    #[tokio::test]
    async fn an_unknown_key_is_refused() {
        let provider = StubProvider::start().await;
        let token = sign(KEY_B, &provider.claims(SUBJECT));
        assert_refused(&provider, &token, "unknown_key").await;
    }

    #[tokio::test]
    async fn a_token_that_names_no_key_is_refused() {
        let provider = StubProvider::start().await;
        for kid in [String::new(), "k".repeat(129)] {
            let token = sign_as(KEY_A, &kid, &provider.claims(SUBJECT));
            assert_refused(&provider, &token, "malformed").await;
        }
    }

    #[tokio::test]
    async fn a_signature_of_another_key_is_refused() {
        let provider = StubProvider::start().await;
        let token = sign_as(KEY_B, KEY_A.kid, &provider.claims(SUBJECT));
        assert_refused(&provider, &token, "signature").await;
    }

    #[tokio::test]
    async fn changed_claims_under_a_good_signature_are_refused() {
        let provider = StubProvider::start().await;
        let good = provider.token(SUBJECT);
        let signature = good.rsplit('.').next().unwrap();
        let token = with_algorithm("RS256", KEY_A.kid, &provider.claims("other"), signature);
        assert_refused(&provider, &token, "signature").await;
    }

    #[tokio::test]
    async fn a_token_over_8_kib_is_refused() {
        let provider = StubProvider::start().await;
        let padded = |bytes: usize| {
            let claims = with(&provider, "padding", json!("p".repeat(bytes)));
            sign(KEY_A, &claims)
        };
        let first_of = |length: usize| {
            (5000..6000)
                .map(padded)
                .find(|token| token.len() >= length)
                .unwrap()
        };
        let longest = first_of(8192);
        assert_eq!(longest.len(), 8192);
        assert!(provider.sign_in().authenticate(&longest).await.is_ok());
        let too_long = first_of(8193);
        assert_eq!(too_long.len(), 8193);
        assert_refused(&provider, &too_long, "malformed").await;
    }

    #[tokio::test]
    async fn a_token_that_is_no_json_is_refused() {
        let provider = StubProvider::start().await;
        let good = provider.token(SUBJECT);
        for token in [
            sign_raw(KEY_A, "no json"),
            sign_raw(KEY_A, "[]"),
            format!("bm8ganNvbg.{}", good.split_once('.').unwrap().1),
            format!("{good}.more"),
            "no token".to_owned(),
            String::new(),
        ] {
            assert_refused(&provider, &token, "malformed").await;
        }
    }

    /// The claims that are checked are the claims that are used.
    #[tokio::test]
    async fn a_claim_given_twice_is_refused() {
        let provider = StubProvider::start().await;
        let body = provider.claims(SUBJECT).to_string();
        for earlier in [
            r#""sub":"somebody-else""#,
            r#""azp":"other.clients.example.com""#,
            r#""iat":1"#,
            r#""email_verified":false"#,
        ] {
            let twice = format!("{{{earlier},{}", &body[1..]);
            assert_refused(&provider, &sign_raw(KEY_A, &twice), "malformed").await;
        }
    }

    #[tokio::test]
    async fn an_address_that_is_not_verified_is_left_out() {
        let provider = StubProvider::start().await;
        for value in [json!(false), json!("false"), json!(1), Value::Null] {
            let person = principal(&with(&provider, "email_verified", value)).await;
            assert_eq!(person.email, None);
            assert!(!person.claims.contains_key("email"), "nor in the claims");
        }
        let person = principal(&without(&provider, "email_verified")).await;
        assert_eq!(person.email, None);
        assert!(!person.claims.contains_key("email"), "nor in the claims");
    }

    #[tokio::test]
    async fn an_address_verified_as_text_is_kept() {
        let provider = StubProvider::start().await;
        let person = principal(&with(&provider, "email_verified", json!("true"))).await;
        assert_eq!(person.email.as_deref(), Some("test.person@example.com"));
        assert_eq!(person.claims["email"], "test.person@example.com");
    }

    #[tokio::test]
    async fn the_name_is_cleaned() {
        let provider = StubProvider::start().await;
        let person = principal(&with(&provider, "name", json!("  Test Person "))).await;
        assert_eq!(person.name.as_deref(), Some("Test Person"));
        let person = principal(&with(&provider, "name", json!("Test\u{7}"))).await;
        assert_eq!(person.name, None);
    }

    #[tokio::test]
    async fn no_debug_output_shows_the_person() {
        let provider = StubProvider::start().await;
        let sign_in = provider.sign_in();
        let person = sign_in.authenticate(&provider.token(SUBJECT)).await;
        let expired = sign(KEY_A, &with(&provider, "exp", json!(1)));
        let refused = sign_in.authenticate(&expired).await;
        assert!(person.is_ok() && refused.is_err());
        let shown = format!("{sign_in:?} {person:?} {refused:?}");
        assert!(shown.contains("google"), "the provider is shown");
        for secret in [SUBJECT, "Test Person", "test.person"] {
            assert!(!shown.contains(secret), "{secret} is shown");
        }
    }

    #[tokio::test]
    async fn keys_are_fetched_once() {
        let provider = StubProvider::start().await;
        let sign_in = provider.sign_in();
        for _ in 0..3 {
            let person = sign_in.authenticate(&provider.token(SUBJECT)).await;
            assert!(person.is_ok());
        }
        assert_eq!(provider.openid.jwks_fetches(), 1);
    }

    #[tokio::test]
    async fn keys_are_fetched_at_start_up_and_a_failure_then_is_not_final() {
        let provider = StubProvider::start().await;
        let sign_in = provider.sign_in();
        provider.openid.set_failing(true);
        sign_in.warm().await;
        assert_eq!(provider.openid.jwks_fetches(), 1);
        provider.openid.set_failing(false);
        sign_in.warm().await;
        sign_in.warm().await;
        assert_eq!(provider.openid.jwks_fetches(), 2);
        let person = sign_in.authenticate(&provider.token(SUBJECT)).await;
        assert!(person.is_ok());
        assert_eq!(provider.openid.jwks_fetches(), 2);
    }

    #[tokio::test]
    async fn a_new_key_is_fetched_when_a_token_names_it() {
        let provider = StubProvider::start().await;
        let sign_in = provider.sign_in();
        assert!(sign_in.authenticate(&provider.token(SUBJECT)).await.is_ok());
        provider.openid.publish(&[KEY_B]);
        let token = sign(KEY_B, &provider.claims(SUBJECT));
        assert!(sign_in.authenticate(&token).await.is_ok());
        assert_eq!(provider.openid.jwks_fetches(), 2);
        // The key that was taken away no longer counts.
        assert_eq!(
            sign_in.authenticate(&provider.token(SUBJECT)).await,
            Err(AuthenticationError::Rejected("unknown_key"))
        );
    }

    #[tokio::test]
    async fn unknown_keys_fetch_again_only_after_the_usual_wait() {
        let provider = StubProvider::start().await;
        let sign_in = OidcSignIn::with_timing(provider.settings(), KeyTiming::default()).unwrap();
        assert!(sign_in.authenticate(&provider.token(SUBJECT)).await.is_ok());
        for kid in ["forged-1", "forged-2"] {
            let token = sign_as(KEY_A, kid, &provider.claims(SUBJECT));
            assert!(sign_in.authenticate(&token).await.is_err());
        }
        assert_eq!(provider.openid.jwks_fetches(), 1);
    }

    #[tokio::test]
    async fn a_provider_that_is_down_is_unavailable_and_refuses_nobody() {
        let provider = StubProvider::start().await;
        let sign_in = provider.sign_in();
        provider.openid.set_failing(true);
        let error = sign_in
            .authenticate(&provider.token(SUBJECT))
            .await
            .unwrap_err();
        assert_eq!(
            error,
            AuthenticationError::Unavailable("HTTP 503".to_owned())
        );
        assert_eq!(
            crate::identity::unavailable(sign_in.provider()),
            AuthError::IdentityUnavailable
        );
        provider.openid.set_failing(false);
        assert!(sign_in.authenticate(&provider.token(SUBJECT)).await.is_ok());
    }
}
