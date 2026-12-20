use super::*;
use openidconnect::core::{CoreIdToken, CoreIdTokenVerifier, CoreJsonWebKeySet};
use openidconnect::{AccessToken, AccessTokenHash, ClientId, IssuerUrl, Nonce};

impl Manager {
    pub(super) async fn lookup_account(&self, tokens: &mut Tokens) -> Result<(), String> {
        let Some(userinfo) = &tokens.metadata.userinfo_endpoint else {
            return Ok(());
        };
        let request = self
            .client
            .get(userinfo)
            .bearer_auth(&tokens.access_token)
            .timeout(Duration::from_secs(10));
        let response = http::send(
            Stage::IdVerify,
            request,
            Duration::from_secs(10),
            "account lookup failed",
            "account lookup timed out",
        )
        .await?;
        diagnostics::emit(
            Stage::IdVerify,
            if response.status().is_success() {
                Outcome::Started
            } else {
                Outcome::Refused
            },
            Details::http(&response),
        );
        if response.status().is_success() {
            let value: Value =
                serde_json::from_slice(&bounded_traced(response, Stage::IdVerify).await?)
                    .map_err(|_| "invalid account response")?;
            if tokens.account.is_none() {
                tokens.account = value
                    .get("preferred_username")
                    .or_else(|| value.get("sub"))
                    .and_then(Value::as_str)
                    .map(|value| value.chars().take(256).collect());
            }
        }
        Ok(())
    }

    pub(super) async fn verify_id_token(
        &self,
        tokens: &mut Tokens,
        nonce: &Nonce,
    ) -> Result<(), String> {
        if tokens.id_token.is_none() {
            return Ok(());
        }
        let result = self.verify_identity(tokens, nonce).await;
        diagnostics::emit(
            Stage::IdVerify,
            if result.is_ok() {
                Outcome::Ok
            } else {
                Outcome::Failed
            },
            Details {
                error: result.is_err().then_some(diagnostics::ErrorKind::Identity),
                ..Details::default()
            },
        );
        result
    }

    pub(super) async fn verify_identity(
        &self,
        tokens: &mut Tokens,
        nonce: &Nonce,
    ) -> Result<(), String> {
        let keys: CoreJsonWebKeySet = self
            .metadata_json(
                tokens
                    .metadata
                    .jwks_uri
                    .as_deref()
                    .ok_or("ID token issuer has no JWKS URI")?,
            )
            .await?;
        let verifier = CoreIdTokenVerifier::new_public_client(
            ClientId::new(tokens.client_id.clone()),
            IssuerUrl::new(tokens.metadata.issuer.clone()).map_err(|_| "invalid issuer")?,
            keys,
        )
        .set_allowed_algs(
            tokens
                .metadata
                .id_token_signing_alg_values_supported
                .clone(),
        );
        let id_token: CoreIdToken = tokens
            .id_token
            .as_deref()
            .ok_or("missing ID token")?
            .parse()
            .map_err(|_| "invalid ID token")?;
        let claims = id_token
            .claims(&verifier, nonce)
            .map_err(|_| "ID token verification failed")?;
        if let Some(expected) = claims.access_token_hash() {
            verify_hash(tokens, &id_token, &verifier, expected)?;
        }
        tokens.account = Some(
            claims
                .preferred_username()
                .map(|s| s.as_str())
                .unwrap_or_else(|| claims.subject().as_str())
                .chars()
                .take(256)
                .collect(),
        );
        Ok(())
    }
}

fn verify_hash(
    tokens: &Tokens,
    id_token: &CoreIdToken,
    verifier: &CoreIdTokenVerifier<'_>,
    expected: &AccessTokenHash,
) -> Result<(), String> {
    let actual = AccessTokenHash::from_token(
        &AccessToken::new(tokens.access_token.clone()),
        id_token
            .signing_alg()
            .map_err(|_| "invalid ID token algorithm")?,
        id_token
            .signing_key(verifier)
            .map_err(|_| "invalid ID token key")?,
    )
    .map_err(|_| "invalid access token hash")?;
    if &actual != expected {
        return Err("access token hash mismatch".into());
    }
    Ok(())
}
