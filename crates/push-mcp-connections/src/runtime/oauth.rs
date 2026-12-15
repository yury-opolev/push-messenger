use super::*;

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Metadata {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    #[serde(default)]
    userinfo_endpoint: Option<String>,
    #[serde(default)]
    code_challenge_methods_supported: Option<Vec<String>>,
    #[serde(default)]
    scopes_supported: Vec<String>,
    #[serde(default)]
    registration_endpoint: Option<String>,
    #[serde(default)]
    jwks_uri: Option<String>,
    #[serde(default = "default_signing_algs")]
    id_token_signing_alg_values_supported: Vec<openidconnect::core::CoreJwsSigningAlgorithm>,
}

fn default_signing_algs() -> Vec<openidconnect::core::CoreJwsSigningAlgorithm> {
    vec![openidconnect::core::CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha256]
}

impl Metadata {
    pub(super) fn validate(&self) -> Result<(), String> {
        secure_url(&self.issuer)?;
        secure_url(&self.authorization_endpoint)?;
        secure_url(&self.token_endpoint)?;
        if let Some(u) = &self.userinfo_endpoint {
            secure_url(u)?;
        }
        if let Some(u) = &self.registration_endpoint {
            secure_url(u)?;
        }
        if let Some(u) = &self.jwks_uri {
            secure_url(u)?;
        }
        if self
            .code_challenge_methods_supported
            .as_ref()
            .is_some_and(|methods| !methods.iter().any(|s| s == "S256"))
        {
            return Err("authorization server must support PKCE S256".into());
        }
        Ok(())
    }
}

pub(super) async fn bounded(response: reqwest::Response) -> Result<Vec<u8>, String> {
    let mut stream = response.bytes_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| "HTTP response failed")?;
        if bytes.len() + chunk.len() > crate::MAX_CONTROL_BYTES {
            return Err("metadata response too large".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

impl Manager {
    async fn metadata_json<T: serde::de::DeserializeOwned>(&self, url: &str) -> Result<T, String> {
        secure_url(url)?;
        let r = self
            .client
            .get(url)
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|_| "discovery request failed")?;
        if !r.status().is_success() {
            return Err("discovery request refused".into());
        }
        serde_json::from_slice(&bounded(r).await?).map_err(|_| "invalid discovery metadata".into())
    }

    async fn discover_oauth(
        &self,
        c: &Connection,
    ) -> Result<(Metadata, Option<String>, Vec<String>, String), String> {
        let ConnectionConfig {
            url,
            client_id,
            scopes,
            authority,
            ..
        } = &c.config;
        let client_id = Some(client_id.clone());
        let (issuer, mut discovered_scopes) = if let Some(authority) = authority {
            (authority.clone(), vec![])
        } else {
            let r = self
                .client
                .get(url)
                .header("accept", "application/json, text/event-stream")
                .timeout(Duration::from_secs(10))
                .send()
                .await
                .map_err(|_| "protected resource discovery failed")?;
            let challenge = r
                .headers()
                .get("www-authenticate")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            let metadata = challenge
                .split("resource_metadata=\"")
                .nth(1)
                .and_then(|s| s.split('"').next())
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    let mut u = secure_url(url).expect("validated URL");
                    let path = format!(
                        "/.well-known/oauth-protected-resource{}",
                        u.path().trim_end_matches('/')
                    );
                    u.set_path(&path);
                    u.set_query(None);
                    u.to_string()
                });
            #[derive(Deserialize)]
            struct Resource {
                resource: String,
                authorization_servers: Vec<String>,
                #[serde(default)]
                scopes_supported: Vec<String>,
            }
            let resource: Resource = self.metadata_json(&metadata).await?;
            if resource.resource != *url {
                return Err("protected-resource metadata resource mismatch".into());
            }
            (
                resource
                    .authorization_servers
                    .first()
                    .ok_or("no authorization server advertised")?
                    .clone(),
                resource.scopes_supported,
            )
        };
        let base = secure_url(&issuer)?;
        let mut metadata_url = base.clone();
        metadata_url.set_path(&format!(
            "/.well-known/oauth-authorization-server{}",
            base.path().trim_end_matches('/')
        ));
        metadata_url.set_query(None);
        let metadata: Metadata = match self.metadata_json(metadata_url.as_str()).await {
            Ok(m) => m,
            Err(_) => {
                self.metadata_json(&format!(
                    "{}/.well-known/openid-configuration",
                    issuer.trim_end_matches('/')
                ))
                .await?
            }
        };
        if metadata.issuer.trim_end_matches('/') != issuer.trim_end_matches('/') {
            return Err("authorization server issuer mismatch".into());
        }
        metadata.validate()?;
        discovered_scopes.clear();
        discovered_scopes.extend(scopes.iter().cloned());
        Ok((metadata, client_id, discovered_scopes, url.clone()))
    }

    pub(super) async fn sign_in(&self, c: &Connection) -> Result<Tokens, String> {
        let (metadata, client_id, scopes, resource) = self.discover_oauth(c).await?;
        let (challenge, verifier) = oauth2::PkceCodeChallenge::new_random_sha256();
        let state = oauth2::CsrfToken::new_random();
        let nonce = openidconnect::Nonce::new_random();
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", c.config.redirect_port))
            .await
            .map_err(|_| "cannot bind OAuth callback")?;
        let port = listener
            .local_addr()
            .map_err(|_| "cannot bind OAuth callback")?
            .port();
        let redirect = format!("http://127.0.0.1:{port}/callback");
        let client_id = client_id.ok_or("public client_id is required")?;
        let mut auth = secure_url(&metadata.authorization_endpoint)?;
        auth.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", &client_id)
            .append_pair("redirect_uri", &redirect)
            .append_pair("code_challenge", challenge.as_str())
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", state.secret())
            .append_pair("nonce", nonce.secret())
            .append_pair("scope", &scopes.join(" "))
            .append_pair("resource", &resource);
        self.browser.open(auth.as_str()).await?;
        let code = tokio::time::timeout(Duration::from_secs(180), async {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let (mut stream, _) = listener.accept().await.map_err(|_| "callback failed")?;
            drop(listener);
            let mut request = Vec::new();
            loop {
                let byte = tokio::time::timeout(Duration::from_secs(5), stream.read_u8())
                    .await
                    .map_err(|_| "callback timed out")?
                    .map_err(|_| "callback failed")?;
                request.push(byte);
                if request.ends_with(b"\r\n\r\n") {
                    break;
                }
                if request.len() > 16 * 1024 {
                    return Err("callback too large");
                }
            }
            let request = std::str::from_utf8(&request).map_err(|_| "invalid callback")?;
            let mut lines = request.split("\r\n");
            let first = lines.next().unwrap_or_default();
            let target = first
                .strip_prefix("GET ")
                .and_then(|s| s.strip_suffix(" HTTP/1.1"))
                .unwrap_or("");
            let url = url::Url::parse(&format!("http://127.0.0.1:{port}{target}"))
                .map_err(|_| "invalid callback")?;
            let headers: Vec<_> = lines.filter_map(|l| l.split_once(':')).collect();
            let hosts: Vec<_> = headers
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("host"))
                .collect();
            let query: Vec<_> = url.query_pairs().collect();
            let states: Vec<_> = query.iter().filter(|(k, _)| k == "state").collect();
            let codes: Vec<_> = query.iter().filter(|(k, _)| k == "code").collect();
            let valid = url.path() == "/callback"
                && hosts.len() == 1
                && hosts[0].1.trim() == format!("127.0.0.1:{port}")
                && !headers
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case("origin"))
                && states.len() == 1
                && states[0].1 == *state.secret()
                && codes.len() == 1
                && !codes[0].1.is_empty()
                && codes[0].1.len() <= 4096;
            let response = if valid { "200 OK" } else { "403 Forbidden" };
            let _ = stream
                .write_all(
                    format!(
                        "HTTP/1.1 {response}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
                    )
                    .as_bytes(),
                )
                .await;
            if valid {
                Ok(codes[0].1.to_string())
            } else {
                Err("invalid sign-in callback")
            }
        })
        .await
        .map_err(|_| "sign-in timed out")??;
        let code = zeroize::Zeroizing::new(code);
        let response = self
            .client
            .post(&metadata.token_endpoint)
            .timeout(Duration::from_secs(15))
            .form(&[
                ("grant_type", "authorization_code"),
                ("code", &*code),
                ("client_id", &client_id),
                ("redirect_uri", &redirect),
                ("code_verifier", verifier.secret()),
                ("resource", &resource),
            ])
            .send()
            .await
            .map_err(|_| "token exchange failed")?;
        let mut tokens =
            token_response(response, None, metadata, client_id, resource, scopes).await?;
        if let Some(id_token) = &tokens.id_token {
            use openidconnect::core::{CoreIdToken, CoreIdTokenVerifier, CoreJsonWebKeySet};
            use openidconnect::{AccessToken, AccessTokenHash, ClientId, IssuerUrl};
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
            let id_token: CoreIdToken = id_token.parse().map_err(|_| "invalid ID token")?;
            let claims = id_token
                .claims(&verifier, &nonce)
                .map_err(|_| "ID token verification failed")?;
            if let Some(expected) = claims.access_token_hash() {
                let actual = AccessTokenHash::from_token(
                    &AccessToken::new(tokens.access_token.clone()),
                    id_token
                        .signing_alg()
                        .map_err(|_| "invalid ID token algorithm")?,
                    id_token
                        .signing_key(&verifier)
                        .map_err(|_| "invalid ID token key")?,
                )
                .map_err(|_| "invalid access token hash")?;
                if &actual != expected {
                    return Err("access token hash mismatch".into());
                }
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
        }
        if let Some(userinfo) = &tokens.metadata.userinfo_endpoint {
            let r = self
                .client
                .get(userinfo)
                .bearer_auth(&tokens.access_token)
                .timeout(Duration::from_secs(10))
                .send()
                .await
                .map_err(|_| "account lookup failed")?;
            if r.status().is_success() {
                let v: serde_json::Value = serde_json::from_slice(&bounded(r).await?)
                    .map_err(|_| "invalid account response")?;
                // Never trust an unverified ID token's claims. Read identity only from
                // the TLS-protected issuer userinfo endpoint using its access token.
                if tokens.account.is_none() {
                    tokens.account = v
                        .get("preferred_username")
                        .or_else(|| v.get("sub"))
                        .and_then(|s| s.as_str())
                        .map(|s| s.chars().take(256).collect());
                }
            }
        }
        Ok(tokens)
    }

    pub(super) async fn refresh(&self, tokens: &mut Tokens) -> Result<(), String> {
        let refresh = tokens
            .refresh_token
            .as_deref()
            .ok_or("no refresh token; sign in again")?;
        let response = self
            .client
            .post(&tokens.metadata.token_endpoint)
            .timeout(Duration::from_secs(15))
            .form(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh),
                ("client_id", &tokens.client_id),
                ("resource", &tokens.resource),
            ])
            .send()
            .await
            .map_err(|_| "silent refresh failed")?;
        let mut next = token_response(
            response,
            Some(tokens),
            tokens.metadata.clone(),
            tokens.client_id.clone(),
            tokens.resource.clone(),
            tokens.scopes.clone(),
        )
        .await?;
        next.account = tokens.account.clone();
        *tokens = next;
        Ok(())
    }
}

async fn token_response(
    response: reqwest::Response,
    previous: Option<&Tokens>,
    metadata: Metadata,
    client_id: String,
    resource: String,
    scopes: Vec<String>,
) -> Result<Tokens, String> {
    if !response.status().is_success() {
        return Err("OAuth token request refused; sign in again".into());
    }
    let bytes = zeroize::Zeroizing::new(bounded(response).await?);
    #[derive(Deserialize)]
    struct Wire {
        access_token: String,
        #[serde(default)]
        refresh_token: Option<String>,
        token_type: String,
        expires_in: Option<u64>,
        scope: Option<String>,
        id_token: Option<String>,
    }
    let mut wire: Wire = serde_json::from_slice(&bytes).map_err(|_| "invalid token response")?;
    if !wire.token_type.eq_ignore_ascii_case("bearer")
        || wire.access_token.is_empty()
        || wire.access_token.len() > 16 * 1024
        || wire.access_token.contains(['\r', '\n'])
        || wire.expires_in.unwrap_or(0) == 0
    {
        wire.access_token.zeroize();
        if let Some(s) = wire.refresh_token.as_mut() {
            s.zeroize();
        }
        return Err("unsupported token response".into());
    }
    Ok(Tokens {
        access_token: wire.access_token,
        refresh_token: wire
            .refresh_token
            .or_else(|| previous.and_then(|t| t.refresh_token.clone())),
        expires_at: now().saturating_add(wire.expires_in.unwrap_or(300).min(365 * 86400)),
        account: None,
        scopes: wire.scope.map_or(scopes, |s| {
            s.split_whitespace().map(str::to_owned).collect()
        }),
        metadata,
        client_id,
        resource,
        id_token: wire.id_token,
    })
}
