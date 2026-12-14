use super::*;
use base64::Engine;
use sha2::Digest;

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Metadata {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    #[serde(default)]
    userinfo_endpoint: Option<String>,
    #[serde(default)]
    code_challenge_methods_supported: Vec<String>,
    #[serde(default)]
    scopes_supported: Vec<String>,
    #[serde(default)]
    registration_endpoint: Option<String>,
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
        if !self
            .code_challenge_methods_supported
            .iter()
            .any(|s| s == "S256")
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
        let Mode::Oauth {
            url,
            client_id,
            scopes,
            authority,
            broker,
        } = &c.config.mode
        else {
            unreachable!()
        };
        if *broker == crate::Broker::On {
            return Err("OS account broker is not available in this build; use broker auto/off or a supervised broker helper".into());
        }
        let client_id = client_id.clone().filter(|s| !s.is_empty());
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
        if !scopes.is_empty() {
            discovered_scopes = scopes.clone();
        }
        if discovered_scopes.is_empty() {
            discovered_scopes = metadata.scopes_supported.clone();
        }
        Ok((metadata, client_id, discovered_scopes, url.clone()))
    }

    pub(super) async fn sign_in(&self, c: &Connection) -> Result<(), String> {
        // Reuse a still-valid cached account silently before opening the browser.
        let cached = c.session.lock().await.tokens.is_some();
        if cached && self.access(c, false).await.is_ok() {
            return Ok(());
        }
        let (metadata, client_id, scopes, resource) = self.discover_oauth(c).await?;
        let verifier = zeroize::Zeroizing::new(random_secret());
        let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(sha2::Sha256::digest(verifier.as_bytes()));
        let state = random_secret();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|_| "cannot bind OAuth callback")?;
        let port = listener
            .local_addr()
            .map_err(|_| "cannot bind OAuth callback")?
            .port();
        let redirect = format!("http://127.0.0.1:{port}/callback");
        let client_id = match client_id {
            Some(id) => id,
            None => {
                let endpoint = metadata
                    .registration_endpoint
                    .as_ref()
                    .ok_or("set client_id to a registered public OAuth client")?;
                let r = self
                    .client
                    .post(endpoint)
                    .timeout(Duration::from_secs(15))
                    .json(&serde_json::json!({
                        "client_name":"push-agent-tray",
                        "redirect_uris":[redirect],
                        "grant_types":["authorization_code","refresh_token"],
                        "response_types":["code"],
                        "token_endpoint_auth_method":"none"
                    }))
                    .send()
                    .await
                    .map_err(|_| "public client registration failed")?;
                if !r.status().is_success() {
                    return Err("public client registration refused; configure client_id".into());
                }
                let v: serde_json::Value = serde_json::from_slice(&bounded(r).await?)
                    .map_err(|_| "invalid client registration")?;
                v.get("client_id")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty() && s.len() <= 4096)
                    .ok_or("invalid registered client ID")?
                    .to_owned()
            }
        };
        let (sender, mut receiver) = tokio::sync::mpsc::channel::<String>(1);
        let callback_state = state.clone();
        let callback = axum::Router::new().route(
            "/callback",
            axum::routing::get(
                move |headers: HeaderMap,
                      axum::extract::Query(q): axum::extract::Query<
                    std::collections::HashMap<String, String>,
                >| {
                    let sender = sender.clone();
                    let expected = callback_state.clone();
                    async move {
                        if headers.contains_key("origin")
                            || headers.get("host").and_then(|s| s.to_str().ok())
                                != Some(format!("127.0.0.1:{port}").as_str())
                            || q.get("state") != Some(&expected)
                        {
                            return (StatusCode::FORBIDDEN, "Invalid sign-in callback.");
                        }
                        if let Some(code) = q
                            .get("code")
                            .filter(|code| !code.is_empty() && code.len() <= 4096)
                        {
                            let _ = sender.try_send(code.clone());
                            (
                                StatusCode::OK,
                                "Sign-in received. You can close this browser window.",
                            )
                        } else {
                            (
                                StatusCode::BAD_REQUEST,
                                "Sign-in was not completed. Return to the tray.",
                            )
                        }
                    }
                },
            ),
        );
        let callback_task = tokio::spawn(async {
            let _ = axum::serve(listener, callback).await;
        });
        let mut auth = secure_url(&metadata.authorization_endpoint)?;
        auth.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", &client_id)
            .append_pair("redirect_uri", &redirect)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", &state)
            .append_pair("scope", &scopes.join(" "))
            .append_pair("resource", &resource);
        if let Err(error) = self.browser.open(auth.as_str()).await {
            callback_task.abort();
            return Err(error);
        }
        let code = tokio::select! {
            _=self.cancel.cancelled()=>None,
            r=tokio::time::timeout(Duration::from_secs(180),receiver.recv())=>r.ok().flatten()
        };
        callback_task.abort();
        let code = zeroize::Zeroizing::new(code.ok_or("sign-in cancelled or timed out")?);
        let response = self
            .client
            .post(&metadata.token_endpoint)
            .timeout(Duration::from_secs(15))
            .form(&[
                ("grant_type", "authorization_code"),
                ("code", &*code),
                ("client_id", &client_id),
                ("redirect_uri", &redirect),
                ("code_verifier", &*verifier),
                ("resource", &resource),
            ])
            .send()
            .await
            .map_err(|_| "token exchange failed")?;
        let mut tokens =
            token_response(response, None, metadata, client_id, resource, scopes).await?;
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
                tokens.account = v
                    .get("preferred_username")
                    .or_else(|| v.get("sub"))
                    .and_then(|s| s.as_str())
                    .map(|s| s.chars().take(256).collect());
            }
        }
        self.save(c, &tokens).await?;
        let mut session = c.session.lock().await;
        session.generation.cancel();
        session.generation = CancellationToken::new();
        self.ready(c, &tokens);
        session.tokens = Some(tokens);
        Ok(())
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
    })
}
