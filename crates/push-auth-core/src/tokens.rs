//! Sign-in credentials (spec §5.1): access tokens, signed JWTs (EdDSA) published as a
//! JWKS so the gateway can check them without calling auth-svc, and refresh tokens,
//! random strings stored only as SHA-256 hashes.

use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, Mac};
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation};
use rand::RngCore;
use rand::distr::{Alphanumeric, SampleString};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// How long an access token is valid.
pub const ACCESS_TOKEN_TTL: Duration = Duration::from_secs(30 * 60);
/// How long a refresh token is valid.
pub const REFRESH_TOKEN_TTL: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// The claims of an access token: "user `sub` on device `device_id`, email verified".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessClaims {
    pub sub: Uuid,
    pub device_id: Uuid,
    pub email_verified: bool,
    /// Expiry and issue time, in seconds since the Unix epoch.
    pub exp: i64,
    pub iat: i64,
    pub jti: Uuid,
    /// Fresh random alphanumeric text; empty only for tokens issued before this claim.
    #[serde(default)]
    pub nonce: String,
    /// The gateway's URL: the only service that accepts these tokens.
    pub aud: String,
}

/// Why an access token was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TokenError {
    #[error("the access token has expired")]
    Expired,
    #[error("the access token is not valid")]
    Invalid,
}

/// The PKCS#8 v1 prefix of an Ed25519 private key; the 32-byte seed follows it.
const PKCS8_ED25519_PREFIX: [u8; 16] = [
    0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20,
];

/// The public half of an Ed25519 signing key.
#[derive(Clone)]
struct PublicKey {
    decoding: DecodingKey,
    /// The public key, base64url: the JWK's `x`.
    x: String,
    /// The RFC 7638 thumbprint of the public key, base64url.
    kid: String,
}

impl PublicKey {
    fn jwk(&self) -> serde_json::Value {
        serde_json::json!({
            "kty": "OKP",
            "crv": "Ed25519",
            "alg": "EdDSA",
            "use": "sig",
            "kid": self.kid,
            "x": self.x,
        })
    }
}

/// Issues access tokens with one Ed25519 key and checks them with that key and,
/// during a secret rollover, an optional secondary one.
#[derive(Clone)]
pub struct AccessTokens {
    encoding: EncodingKey,
    primary: PublicKey,
    secondary: Option<PublicKey>,
    audience: String,
}

impl std::fmt::Debug for AccessTokens {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AccessTokens")
            .field("kid", &self.primary.kid)
            .field(
                "secondary_kid",
                &self.secondary.as_ref().map(|key| &key.kid),
            )
            .field("audience", &self.audience)
            .finish_non_exhaustive()
    }
}

/// An Ed25519 key from its 32-byte private seed.
fn load_key(seed: &[u8]) -> Result<(EncodingKey, PublicKey), String> {
    let seed: [u8; 32] = seed
        .try_into()
        .map_err(|_| "the signing key must be a 32-byte Ed25519 seed".to_owned())?;
    let pair = ring::signature::Ed25519KeyPair::from_seed_unchecked(&seed)
        .map_err(|_| "the signing key is not a valid Ed25519 seed".to_owned())?;
    let x = URL_SAFE_NO_PAD.encode(ring::signature::KeyPair::public_key(&pair));
    let mut der = PKCS8_ED25519_PREFIX.to_vec();
    der.extend_from_slice(&seed);
    let decoding = DecodingKey::from_ed_components(&x)
        .map_err(|_| "the public key cannot be loaded".to_owned())?;
    // RFC 7638: SHA-256 over the required members in lexicographic order.
    let thumbprint = format!(r#"{{"crv":"Ed25519","kty":"OKP","x":"{x}"}}"#);
    let kid = URL_SAFE_NO_PAD.encode(Sha256::digest(thumbprint.as_bytes()));
    Ok((
        EncodingKey::from_ed_der(&der),
        PublicKey { decoding, x, kid },
    ))
}

impl AccessTokens {
    /// Tokens signed with the Ed25519 key whose 32-byte private seed is `seed`, for the
    /// audience `audience` (the gateway's URL).
    pub fn from_seed(seed: &[u8], audience: impl Into<String>) -> Result<Self, String> {
        Self::from_seeds(seed, None, audience)
    }

    /// Like [`from_seed`](Self::from_seed), and when `secondary` is given, also accepts
    /// and publishes that key. Tokens are always issued with `primary`.
    pub fn from_seeds(
        primary: &[u8],
        secondary: Option<&[u8]>,
        audience: impl Into<String>,
    ) -> Result<Self, String> {
        let (encoding, primary) = load_key(primary)?;
        let secondary = secondary
            .map(|seed| {
                let (_, key) = load_key(seed).map_err(|error| format!("secondary {error}"))?;
                if key.kid == primary.kid {
                    return Err("the secondary signing key must differ from the primary".to_owned());
                }
                Ok(key)
            })
            .transpose()?;
        Ok(Self {
            encoding,
            primary,
            secondary,
            audience: audience.into(),
        })
    }

    /// The key id in every issued token's header: the primary key's.
    pub fn kid(&self) -> &str {
        &self.primary.kid
    }

    /// A new access token for `user` on `device`, issued at `now` (seconds since the Unix
    /// epoch), and its claims.
    pub fn issue(&self, user: Uuid, device: Uuid, now: i64) -> (String, AccessClaims) {
        let claims = AccessClaims {
            sub: user,
            device_id: device,
            email_verified: true,
            exp: now + ACCESS_TOKEN_TTL.as_secs() as i64,
            iat: now,
            jti: Uuid::now_v7(),
            nonce: Alphanumeric.sample_string(&mut rand::rng(), 64),
            aud: self.audience.clone(),
        };
        let mut header = Header::new(Algorithm::EdDSA);
        header.kid = Some(self.primary.kid.clone());
        let token = jsonwebtoken::encode(&header, &claims, &self.encoding)
            .expect("signing with a valid Ed25519 key cannot fail");
        (token, claims)
    }

    /// The claims of `token` if it is one of ours, for our audience, and not expired
    /// (no leeway). The header's `kid` selects the primary or secondary key; a token
    /// without one is checked against the primary only.
    pub fn verify(&self, token: &str) -> Result<AccessClaims, TokenError> {
        let header = jsonwebtoken::decode_header(token).map_err(|_| TokenError::Invalid)?;
        let key = match header.kid.as_deref() {
            None => &self.primary,
            Some(kid) if kid == self.primary.kid => &self.primary,
            Some(kid) => self
                .secondary
                .as_ref()
                .filter(|key| key.kid == kid)
                .ok_or(TokenError::Invalid)?,
        };
        let mut validation = Validation::new(Algorithm::EdDSA);
        validation.set_audience(&[&self.audience]);
        // Keep `exp` required: jsonwebtoken before 10.3 skips the check of a claim with
        // the wrong JSON type unless it is required (CVE-2026-25537). The gateway
        // (Plan 8) must require it too.
        validation.set_required_spec_claims(&["exp", "sub", "aud"]);
        validation.leeway = 0;
        jsonwebtoken::decode::<AccessClaims>(token, &key.decoding, &validation)
            .map(|data| data.claims)
            .map_err(|error| match error.kind() {
                jsonwebtoken::errors::ErrorKind::ExpiredSignature => TokenError::Expired,
                _ => TokenError::Invalid,
            })
    }

    /// The JSON Web Key Set with the primary public key, then the secondary if any,
    /// served at `GET /v1/auth/jwks`.
    pub fn jwks(&self) -> serde_json::Value {
        let keys: Vec<_> = std::iter::once(&self.primary)
            .chain(&self.secondary)
            .map(PublicKey::jwk)
            .collect();
        serde_json::json!({ "keys": keys })
    }
}

/// A new refresh token: 32 random bytes, base64url. Only [`refresh_hash`] of it is
/// stored.
pub fn new_refresh_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// The refresh token that follows `presented` when the request `request_id` rotates it with
/// `salt`: 43 characters, as a random one. It takes all three, and the database holds only
/// the hash of `presented`.
pub(crate) fn derived_refresh_token(presented: &str, request_id: Uuid, salt: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(presented.as_bytes())
        .expect("HMAC takes a key of any length");
    mac.update(b"push refresh token v1\0");
    mac.update(request_id.as_bytes());
    mac.update(salt);
    URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
}

/// The SHA-256 hash under which a refresh token is stored.
pub fn refresh_hash(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    const AUDIENCE: &str = "wss://api.example.com/v1/socket";

    fn tokens() -> AccessTokens {
        AccessTokens::from_seed(&[9; 32], AUDIENCE).unwrap()
    }

    fn now() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
    }

    #[test]
    fn an_issued_token_verifies_with_its_claims() {
        let (user, device) = (Uuid::now_v7(), Uuid::now_v7());
        let (token, claims) = tokens().issue(user, device, now());
        assert_eq!(claims.sub, user);
        assert_eq!(claims.device_id, device);
        assert!(claims.email_verified);
        assert_eq!(claims.exp - claims.iat, 1800);
        assert_eq!(claims.aud, AUDIENCE);
        assert_eq!(tokens().verify(&token), Ok(claims));
        let header = jsonwebtoken::decode_header(&token).unwrap();
        assert_eq!(header.alg, Algorithm::EdDSA);
        assert_eq!(header.kid.as_deref(), Some(tokens().kid()));
    }

    #[test]
    fn every_access_token_has_a_fresh_64_character_alphanumeric_nonce() {
        let issuer = tokens();
        let user = Uuid::now_v7();
        let issued_at = now();
        let mut nonces = std::collections::HashSet::new();
        for _ in 0..32 {
            let (token, _) = issuer.issue(user, user, issued_at);
            let claims = serde_json::to_value(issuer.verify(&token).unwrap()).unwrap();
            let nonce = claims["nonce"].as_str().expect("nonce must be a string");
            assert_eq!(nonce.len(), 64);
            assert!(nonce.bytes().all(|byte| byte.is_ascii_alphanumeric()));
            assert!(nonces.insert(nonce.to_owned()), "nonce was reused");
        }
    }

    #[test]
    fn tokens_issued_before_the_nonce_claim_still_verify() {
        let issuer = tokens();
        let (_, claims) = issuer.issue(Uuid::now_v7(), Uuid::now_v7(), now());
        let mut legacy = serde_json::to_value(claims).unwrap();
        legacy.as_object_mut().unwrap().remove("nonce");
        let token = jsonwebtoken::encode(&Header::new(Algorithm::EdDSA), &legacy, &issuer.encoding)
            .unwrap();
        assert!(issuer.verify(&token).unwrap().nonce.is_empty());
    }

    #[test]
    fn access_tokens_remain_valid_for_thirty_minutes() {
        let issuer = tokens();
        let user = Uuid::now_v7();
        let (valid, _) = issuer.issue(user, user, now() - 29 * 60);
        assert!(issuer.verify(&valid).is_ok());
        let (expired, _) = issuer.issue(user, user, now() - 30 * 60 - 1);
        assert_eq!(issuer.verify(&expired), Err(TokenError::Expired));
    }

    #[test]
    fn expired_foreign_and_other_audience_tokens_are_refused() {
        let user = Uuid::now_v7();
        let (expired, _) =
            tokens().issue(user, user, now() - ACCESS_TOKEN_TTL.as_secs() as i64 - 1);
        assert_eq!(tokens().verify(&expired), Err(TokenError::Expired));
        let stranger = AccessTokens::from_seed(&[10; 32], AUDIENCE).unwrap();
        let (foreign, _) = stranger.issue(user, user, now());
        assert_eq!(tokens().verify(&foreign), Err(TokenError::Invalid));
        let elsewhere = AccessTokens::from_seed(&[9; 32], "wss://other/v1/socket").unwrap();
        let (other_audience, _) = elsewhere.issue(user, user, now());
        assert_eq!(tokens().verify(&other_audience), Err(TokenError::Invalid));
        assert_eq!(tokens().verify("not.a.token"), Err(TokenError::Invalid));
    }

    #[test]
    fn the_jwks_publishes_the_public_key_that_verifies_tokens() {
        let jwks = tokens().jwks();
        let key = &jwks["keys"][0];
        assert_eq!(key["kty"], "OKP");
        assert_eq!(key["crv"], "Ed25519");
        assert_eq!(key["alg"], "EdDSA");
        assert_eq!(key["kid"], tokens().kid());
        // What the gateway will do: build the key from the JWK and check a token.
        let jwk: jsonwebtoken::jwk::Jwk = serde_json::from_value(key.clone()).unwrap();
        let decoding = DecodingKey::from_jwk(&jwk).unwrap();
        let mut validation = Validation::new(Algorithm::EdDSA);
        validation.set_audience(&[AUDIENCE]);
        let (token, claims) = tokens().issue(Uuid::now_v7(), Uuid::now_v7(), now());
        let decoded = jsonwebtoken::decode::<AccessClaims>(&token, &decoding, &validation);
        assert_eq!(decoded.unwrap().claims, claims);
    }

    #[test]
    fn a_seed_must_have_32_bytes_and_debug_hides_the_key() {
        assert!(AccessTokens::from_seed(&[1; 31], AUDIENCE).is_err());
        let shown = format!("{:?}", tokens());
        assert!(shown.starts_with("AccessTokens { kid: "), "{shown}");
        assert!(!shown.contains("encoding"), "{shown}");
    }

    fn overlap(primary: u8, secondary: u8) -> AccessTokens {
        AccessTokens::from_seeds(&[primary; 32], Some(&[secondary; 32]), AUDIENCE).unwrap()
    }

    #[test]
    fn overlap_verifies_tokens_from_either_key_and_issues_with_the_primary() {
        let (user, device) = (Uuid::now_v7(), Uuid::now_v7());
        let old = AccessTokens::from_seed(&[9; 32], AUDIENCE).unwrap();
        let new = AccessTokens::from_seed(&[10; 32], AUDIENCE).unwrap();
        // The validator has the new key as primary and keeps the old one as secondary.
        let validator = overlap(10, 9);
        let (from_old, old_claims) = old.issue(user, device, now());
        let (from_new, new_claims) = new.issue(user, device, now());
        assert_eq!(validator.verify(&from_old), Ok(old_claims));
        assert_eq!(validator.verify(&from_new), Ok(new_claims));
        let (issued, _) = validator.issue(user, device, now());
        let header = jsonwebtoken::decode_header(&issued).unwrap();
        assert_eq!(header.kid.as_deref(), Some(new.kid()));
        assert_eq!(validator.kid(), new.kid());
    }

    #[test]
    fn overlap_publishes_both_keys_primary_first() {
        let jwks = overlap(10, 9).jwks();
        let keys = jwks["keys"].as_array().unwrap();
        assert_eq!(keys.len(), 2);
        let primary = AccessTokens::from_seed(&[10; 32], AUDIENCE).unwrap();
        let secondary = AccessTokens::from_seed(&[9; 32], AUDIENCE).unwrap();
        assert_eq!(keys[0]["kid"], primary.kid());
        assert_eq!(keys[1]["kid"], secondary.kid());
        for key in keys {
            let jwk: jsonwebtoken::jwk::Jwk = serde_json::from_value(key.clone()).unwrap();
            DecodingKey::from_jwk(&jwk).unwrap();
            assert_eq!(key["alg"], "EdDSA");
        }
        assert_eq!(tokens().jwks()["keys"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn overlap_rejects_unknown_kid_expired_wrong_audience_and_tampered_tokens() {
        let user = Uuid::now_v7();
        let validator = overlap(10, 9);
        let third = AccessTokens::from_seed(&[11; 32], AUDIENCE).unwrap();
        let (unknown, _) = third.issue(user, user, now());
        assert_eq!(validator.verify(&unknown), Err(TokenError::Invalid));

        let secondary = AccessTokens::from_seed(&[9; 32], AUDIENCE).unwrap();
        let (expired, _) =
            secondary.issue(user, user, now() - ACCESS_TOKEN_TTL.as_secs() as i64 - 1);
        assert_eq!(validator.verify(&expired), Err(TokenError::Expired));

        let elsewhere = AccessTokens::from_seed(&[9; 32], "wss://other/v1/socket").unwrap();
        let (other_audience, _) = elsewhere.issue(user, user, now());
        assert_eq!(validator.verify(&other_audience), Err(TokenError::Invalid));

        // A valid secondary token whose kid claims the primary fails the signature check.
        let (valid, claims) = secondary.issue(user, user, now());
        let mut header = Header::new(Algorithm::EdDSA);
        header.kid = Some(validator.kid().to_owned());
        let mislabeled = jsonwebtoken::encode(&header, &claims, &secondary.encoding).unwrap();
        assert_eq!(validator.verify(&mislabeled), Err(TokenError::Invalid));
        let mut parts = valid.split('.').map(str::to_owned).collect::<Vec<_>>();
        parts[2] = parts[2].chars().rev().collect();
        assert_eq!(validator.verify(&parts.join(".")), Err(TokenError::Invalid));
    }

    #[test]
    fn tokens_without_a_kid_verify_against_the_primary_only() {
        let user = Uuid::now_v7();
        let validator = overlap(10, 9);
        let legacy = |seed: u8| {
            let issuer = AccessTokens::from_seed(&[seed; 32], AUDIENCE).unwrap();
            let (_, claims) = issuer.issue(user, user, now());
            jsonwebtoken::encode(&Header::new(Algorithm::EdDSA), &claims, &issuer.encoding).unwrap()
        };
        assert!(validator.verify(&legacy(10)).is_ok());
        assert_eq!(validator.verify(&legacy(9)), Err(TokenError::Invalid));
    }

    #[test]
    fn secondary_equal_to_primary_is_refused() {
        assert!(AccessTokens::from_seeds(&[9; 32], Some(&[9; 32]), AUDIENCE).is_err());
        assert!(AccessTokens::from_seeds(&[9; 32], Some(&[9; 31]), AUDIENCE).is_err());
    }

    #[test]
    fn refresh_tokens_are_random_and_hashed_with_sha256() {
        let (first, second) = (new_refresh_token(), new_refresh_token());
        assert_eq!(first.len(), 43);
        assert_ne!(first, second);
        assert_eq!(refresh_hash(&first), refresh_hash(&first));
        assert_ne!(refresh_hash(&first), refresh_hash(&second));
    }

    #[test]
    fn a_derived_refresh_token_needs_the_token_the_request_and_the_salt() {
        let (token, id, salt) = (new_refresh_token(), Uuid::new_v4(), [7; 32]);
        let derived = derived_refresh_token(&token, id, &salt);
        assert_eq!(derived.len(), 43);
        assert_eq!(derived, derived_refresh_token(&token, id, &salt));
        for other in [
            derived_refresh_token(&new_refresh_token(), id, &salt),
            derived_refresh_token(&token, Uuid::new_v4(), &salt),
            derived_refresh_token(&token, id, &[8; 32]),
        ] {
            assert_ne!(derived, other);
        }
    }
}
