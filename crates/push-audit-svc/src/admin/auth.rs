//! Who may use the admin listener: the operator token, or a Microsoft Entra ID user with the
//! audit admin app role. A refusal names its reason for the security log, never for the caller.

use axum::http::HeaderMap;
use axum::http::header::AUTHORIZATION;
use push_auth_core::entra::{EntraError, EntraSignIn, Reason};
use push_credentials::TokenDigests;
use uuid::Uuid;

use crate::config::AdminConfig;

/// Who was let in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    /// The Entra object id, or the nil id for the operator token.
    pub id: Uuid,
    /// `entra:<tenant>` or `operator-token`.
    pub session: String,
}

/// Why a caller was not let in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// No credential, or one that is not valid. The reason is for the log.
    Unauthorized(&'static str),
    /// A valid sign-in that lacks the audit admin role.
    Forbidden(&'static str),
    /// Entra ID's signing keys cannot be had, so no token can be checked.
    Unavailable,
}

pub struct Authenticator {
    tokens: Option<TokenDigests>,
    entra: Option<EntraSignIn>,
    token_disabled: bool,
}

impl Authenticator {
    pub fn new(config: &AdminConfig) -> Result<Authenticator, String> {
        let entra = config.entra.clone().map(EntraSignIn::new).transpose()?;
        Ok(Authenticator {
            tokens: config.tokens.clone(),
            entra,
            token_disabled: config.token_disabled,
        })
    }

    /// Checks the credential of a request.
    pub async fn identify(&self, headers: &HeaderMap) -> Result<Identity, Refusal> {
        let token = bearer(headers)?;
        let operator = self.tokens.as_ref().filter(|_| !self.token_disabled);
        if operator.is_some_and(|tokens| tokens.admits(token)) {
            return Ok(Identity {
                id: Uuid::nil(),
                session: "operator-token".to_string(),
            });
        }
        let Some(entra) = &self.entra else {
            let reason = if self.token_disabled {
                "token_disabled"
            } else {
                "token"
            };
            return Err(Refusal::Unauthorized(reason));
        };
        match entra.verify(token).await {
            Ok(identity) => Ok(Identity {
                id: identity.object_id,
                session: format!("entra:{}", identity.tenant_id),
            }),
            Err(EntraError::Rejected(Reason::Role)) => Err(Refusal::Forbidden("role")),
            Err(EntraError::Rejected(reason)) => Err(Refusal::Unauthorized(reason.as_str())),
            Err(EntraError::Unavailable(_)) => Err(Refusal::Unavailable),
        }
    }
}

/// The token of an `Authorization: Bearer` header.
fn bearer(headers: &HeaderMap) -> Result<&str, Refusal> {
    let header = headers
        .get(AUTHORIZATION)
        .ok_or(Refusal::Unauthorized("missing"))?;
    let text = header
        .to_str()
        .map_err(|_| Refusal::Unauthorized("malformed"))?;
    let (scheme, token) = text
        .split_once(' ')
        .ok_or(Refusal::Unauthorized("malformed"))?;
    let token = token.trim();
    if scheme.eq_ignore_ascii_case("bearer") && !token.is_empty() {
        Ok(token)
    } else {
        Err(Refusal::Unauthorized("malformed"))
    }
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    const TOKEN: &str = "an-operator-token-of-at-least-32-characters";

    fn authenticator(disabled: bool) -> Authenticator {
        Authenticator {
            tokens: Some(TokenDigests::new(TOKEN, None)),
            entra: None,
            token_disabled: disabled,
        }
    }

    fn headers(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, HeaderValue::from_str(value).unwrap());
        headers
    }

    #[tokio::test]
    async fn the_operator_token_is_let_in_as_the_operator() {
        let identity = authenticator(false)
            .identify(&headers(&format!("Bearer {TOKEN}")))
            .await
            .unwrap();

        assert_eq!(identity.id, Uuid::nil());
        assert_eq!(identity.session, "operator-token");
    }

    async fn refused(by: &Authenticator, headers: HeaderMap) -> Refusal {
        by.identify(&headers).await.unwrap_err()
    }

    #[tokio::test]
    async fn no_header_a_wrong_scheme_and_a_wrong_token_are_unauthorized() {
        let by = authenticator(false);

        assert_eq!(
            refused(&by, HeaderMap::new()).await,
            Refusal::Unauthorized("missing")
        );
        assert_eq!(
            refused(&by, headers(&format!("Basic {TOKEN}"))).await,
            Refusal::Unauthorized("malformed")
        );
        assert_eq!(
            refused(&by, headers("Bearer")).await,
            Refusal::Unauthorized("malformed")
        );
        assert_eq!(
            refused(&by, headers("Bearer not-the-token")).await,
            Refusal::Unauthorized("token")
        );
    }

    #[tokio::test]
    async fn a_disabled_token_is_refused_even_when_it_is_right() {
        let refused = authenticator(true)
            .identify(&headers(&format!("bearer {TOKEN}")))
            .await
            .unwrap_err();

        assert_eq!(refused, Refusal::Unauthorized("token_disabled"));
    }
}
