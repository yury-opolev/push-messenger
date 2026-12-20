use super::diagnostics::{Details, Outcome, Stage};
use super::*;
mod identity;
mod scopes;
use scopes::refresh_scopes;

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
        let chunk = chunk.map_err(|error| {
            if error.is_timeout() {
                "HTTP response timed out"
            } else {
                "HTTP response failed"
            }
        })?;
        if bytes.len() + chunk.len() > crate::MAX_CONTROL_BYTES {
            return Err("metadata response too large".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn bounded_traced(
    response: reqwest::Response,
    stage: Stage,
) -> Result<zeroize::Zeroizing<Vec<u8>>, String> {
    let mut detail = Details::http(&response);
    let started = tokio::time::Instant::now();
    let result = bounded(response).await.map(zeroize::Zeroizing::new);
    if let Err(error) = &result {
        detail.elapsed_ms = started.elapsed().as_millis().try_into().ok();
        detail.timed_out = Some(error == "HTTP response timed out");
        diagnostics::emit(stage, Outcome::Failed, detail);
    }
    result
}

fn callback_timeout(started: tokio::time::Instant) -> &'static str {
    let mut detail = http::elapsed(started, true);
    detail.callback_outcome = Some(crate::CallbackOutcome::Expired);
    diagnostics::emit(Stage::Callback, Outcome::Failed, detail);
    "sign-in timed out"
}

impl Manager {
    async fn metadata_json<T: serde::de::DeserializeOwned>(&self, url: &str) -> Result<T, String> {
        secure_url(url)?;
        let request = self.client.get(url).timeout(Duration::from_secs(10));
        let r = http::send(
            Stage::Discovery,
            request,
            Duration::from_secs(10),
            "discovery request failed",
            "discovery request timed out",
        )
        .await?;
        if !r.status().is_success() {
            diagnostics::emit(Stage::Discovery, Outcome::Failed, Details::http(&r));
            return Err("discovery request refused".into());
        }
        diagnostics::emit(Stage::Discovery, Outcome::Started, Details::http(&r));
        serde_json::from_slice(&bounded_traced(r, Stage::Discovery).await?)
            .map_err(|_| "invalid discovery metadata".into())
    }

    async fn discover_oauth(
        &self,
        c: &Connection,
    ) -> Result<(Metadata, Option<String>, Vec<String>, Option<String>), String> {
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
            let r = self.protected_response(url).await?;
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
        Ok((
            metadata,
            client_id,
            discovered_scopes,
            c.config.resource_indicator().map(str::to_owned),
        ))
    }

    async fn discover_traced(
        &self,
        c: &Connection,
    ) -> Result<(Metadata, Option<String>, Vec<String>, Option<String>), String> {
        diagnostics::emit(Stage::Discovery, Outcome::Started, Details::default());
        let discovered = self.discover_oauth(c).await;
        diagnostics::emit(
            Stage::Discovery,
            if discovered.is_ok() {
                Outcome::Ok
            } else {
                Outcome::Failed
            },
            Details::default(),
        );
        discovered
    }

    async fn protected_response(&self, url: &str) -> Result<reqwest::Response, String> {
        let request = self
            .client
            .get(url)
            .header("accept", "application/json, text/event-stream")
            .timeout(Duration::from_secs(10));
        http::send(
            Stage::Discovery,
            request,
            Duration::from_secs(10),
            "protected resource discovery failed",
            "protected resource discovery timed out",
        )
        .await
    }

    pub(super) async fn sign_in(&self, c: &Connection, epoch: &Epoch) -> Result<Tokens, String> {
        let (metadata, client_id, scopes, resource) = self.discover_traced(c).await?;
        let (challenge, verifier) = oauth2::PkceCodeChallenge::new_random_sha256();
        let state = oauth2::CsrfToken::new_random();
        let nonce = openidconnect::Nonce::new_random();
        let (redirect, listener) = if let Some(uri) = c.config.private_redirect() {
            (uri.to_owned(), None)
        } else {
            let (host, path, port) = c
                .config
                .loopback_redirect()
                .expect("loopback configuration");
            // Never resolve arbitrary DNS names; localhost is deliberately IPv4 loopback.
            let address = if host == "::1" { "::1" } else { "127.0.0.1" };
            let listener = tokio::net::TcpListener::bind((address, port))
                .await
                .map_err(|_| "cannot bind OAuth callback")?;
            let port = listener
                .local_addr()
                .map_err(|_| "cannot bind OAuth callback")?
                .port();
            let host = if host == "::1" { "[::1]" } else { host };
            (format!("http://{host}:{port}{path}"), Some(listener))
        };
        let private_receiver = if listener.is_none() {
            let (sender, receiver) = oneshot::channel();
            let mut session = lock(&c.session);
            check(&session, epoch)?;
            session.pending = Some(callback::Pending {
                redirect: crate::private_redirect(&redirect)?,
                issuer: metadata.issuer.clone(),
                state: state.clone(),
                generation: epoch.number,
                deadline: tokio::time::Instant::now() + Duration::from_secs(180),
                span: tracing::Span::current(),
                sender,
            });
            Some(receiver)
        } else {
            None
        };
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
            .append_pair("scope", &scopes.join(" "));
        if let Some(resource) = &resource {
            auth.query_pairs_mut().append_pair("resource", resource);
        }
        let started = tokio::time::Instant::now();
        let code = tokio::time::timeout(Duration::from_secs(180), async {
            let opened = self.browser.open(auth.as_str()).await;
            diagnostics::emit(
                Stage::AuthorizeOpened,
                if opened.is_ok() {
                    Outcome::Ok
                } else {
                    Outcome::Failed
                },
                Details::default(),
            );
            opened?;
            if let Some(listener) = listener {
                callback::loopback(listener, &redirect, state.secret(), &metadata.issuer).await
            } else {
                private_receiver
                    .expect("private callback receiver")
                    .await
                    .map_err(|_| "sign-in cancelled".to_owned())?
            }
        })
        .await
        .map_err(|_| callback_timeout(started))??;
        let code = zeroize::Zeroizing::new(code);
        let mut form = vec![
            ("grant_type", "authorization_code"),
            ("code", &*code),
            ("client_id", &client_id),
            ("redirect_uri", &redirect),
            ("code_verifier", verifier.secret()),
        ];
        if let Some(resource) = &resource {
            form.push(("resource", resource));
        }
        let request = self
            .client
            .post(&metadata.token_endpoint)
            .timeout(Duration::from_secs(15))
            .form(&form);
        let response = http::send(
            Stage::TokenExchange,
            request,
            Duration::from_secs(15),
            "token exchange failed",
            "token exchange timed out",
        )
        .await?;
        let mut tokens =
            token_response(response, None, metadata, client_id, resource, scopes).await?;
        self.verify_id_token(&mut tokens, &nonce).await?;
        self.lookup_account(&mut tokens).await?;
        Ok(tokens)
    }

    pub(super) async fn refresh(
        &self,
        tokens: &mut Tokens,
        configured_scopes: &[String],
    ) -> Result<(), String> {
        let scopes = refresh_scopes(&tokens.scopes, configured_scopes);
        let scope = scopes.join(" ");
        let refresh = tokens
            .refresh_token
            .as_deref()
            .ok_or("no refresh token; sign in again")?;
        let mut form = vec![
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh),
            ("client_id", &tokens.client_id),
        ];
        if !scope.is_empty() {
            form.push(("scope", scope.as_str()));
        }
        if let Some(resource) = &tokens.resource {
            form.push(("resource", resource));
        }
        let request = self
            .client
            .post(&tokens.metadata.token_endpoint)
            .timeout(Duration::from_secs(15))
            .form(&form);
        let response = http::send(
            Stage::Refresh,
            request,
            Duration::from_secs(15),
            "silent refresh failed",
            "silent refresh timed out",
        )
        .await?;
        let mut next = token_response(
            response,
            Some(tokens),
            tokens.metadata.clone(),
            tokens.client_id.clone(),
            tokens.resource.clone(),
            scopes,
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
    resource: Option<String>,
    scopes: Vec<String>,
) -> Result<Tokens, String> {
    let stage = if previous.is_some() {
        Stage::Refresh
    } else {
        Stage::TokenExchange
    };
    let mut detail = Details::http(&response);
    if !response.status().is_success() {
        let status = response.status().as_u16();
        diagnostics::emit(stage, Outcome::Failed, detail);
        let bytes = bounded_traced(response, stage).await?;
        if let Ok(value) = serde_json::from_slice::<Value>(&bytes) {
            diagnostics::emit(stage, Outcome::Failed, Details::provider(&value, status));
        }
        return Err("OAuth token request refused; sign in again".into());
    }
    let bytes = bounded_traced(response, stage).await?;
    let result = parse_tokens(
        &bytes,
        TokenContext {
            previous,
            metadata,
            client_id,
            resource,
            scopes,
        },
    );
    detail.error = result
        .is_err()
        .then_some(diagnostics::ErrorKind::InvalidResponse);
    diagnostics::emit(
        stage,
        if result.is_ok() {
            Outcome::Ok
        } else {
            Outcome::Failed
        },
        detail,
    );
    result
}

struct TokenContext<'a> {
    previous: Option<&'a Tokens>,
    metadata: Metadata,
    client_id: String,
    resource: Option<String>,
    scopes: Vec<String>,
}

fn parse_tokens(bytes: &[u8], context: TokenContext<'_>) -> Result<Tokens, String> {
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
    let mut wire: Wire = serde_json::from_slice(bytes).map_err(|_| "invalid token response")?;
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
            .or_else(|| context.previous.and_then(|t| t.refresh_token.clone())),
        expires_at: now().saturating_add(wire.expires_in.unwrap_or(300).min(365 * 86400)),
        account: None,
        scopes: wire.scope.map_or(context.scopes, |s| {
            s.split_whitespace().map(str::to_owned).collect()
        }),
        metadata: context.metadata,
        client_id: context.client_id,
        resource: context.resource,
        id_token: wire.id_token,
    })
}
