//! Desktop-owned OAuth and supervised helper runtime.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::extract::{Path, Request, State as AxumState};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex as AsyncMutex, Semaphore};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroize;

use crate::{ConnectionConfig, Link, Mode, State, Status, secure_url};

mod helper;
mod oauth;
mod store;
pub use store::SecureStore;

pub const MAX_BODY: usize = 4 * 1024 * 1024;
const MAX_RESPONSE: usize = 64 * 1024 * 1024;
const HEADER_TIMEOUT: Duration = Duration::from_secs(30);
const STREAM_IDLE: Duration = Duration::from_secs(60);
const STREAM_LIFETIME: Duration = Duration::from_secs(600);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn random_secret() -> String {
    let mut bytes = [0u8; 32];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes)
        .expect("OS randomness");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[async_trait::async_trait]
pub trait TokenStore: Send + Sync {
    async fn get(&self, key: &str) -> Result<Option<String>, String>;
    async fn set(&self, key: &str, value: &str) -> Result<(), String>;
    async fn clear(&self, key: &str) -> Result<(), String>;
}

/// Only an explicit tray action invokes this. Silent refresh never opens a browser.
#[async_trait::async_trait]
pub trait Browser: Send + Sync {
    async fn open(&self, url: &str) -> Result<(), String>;
}

#[derive(Clone, Copy)]
pub enum Action {
    SignIn,
    SignOut,
    Refresh,
    Test,
}

#[derive(Clone, Serialize, Deserialize)]
struct Tokens {
    access_token: String,
    refresh_token: Option<String>,
    expires_at: u64,
    account: Option<String>,
    scopes: Vec<String>,
    metadata: oauth::Metadata,
    client_id: String,
    resource: String,
}

impl Drop for Tokens {
    fn drop(&mut self) {
        self.access_token.zeroize();
        if let Some(token) = &mut self.refresh_token {
            token.zeroize();
        }
    }
}

struct Session {
    tokens: Option<Tokens>,
    target: Option<String>,
    generation: CancellationToken,
}

struct Connection {
    config: ConnectionConfig,
    key: String,
    status: Mutex<Status>,
    session: AsyncMutex<Session>,
    action: AsyncMutex<()>,
    helper: AsyncMutex<Option<(CancellationToken, tokio::task::JoinHandle<()>)>>,
}

/// One per desktop tray. Tasks are explicitly cancelled on Quit; no upstream credential
/// enters a Link, bridge environment, process argument or generated backend config.
pub struct Manager {
    client: reqwest::Client,
    connections: BTreeMap<String, Arc<Connection>>,
    store: Arc<dyn TokenStore>,
    browser: Arc<dyn Browser>,
    base_url: String,
    secret: String,
    cancel: CancellationToken,
    permits: Arc<Semaphore>,
    requests: Mutex<VecDeque<std::time::Instant>>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl Manager {
    pub async fn start(
        configs: Vec<ConnectionConfig>,
        store: Arc<dyn TokenStore>,
        browser: Arc<dyn Browser>,
    ) -> Result<Arc<Self>, String> {
        if configs.len() > 32 {
            return Err("at most 32 tray connections".into());
        }
        let mut connections = BTreeMap::new();
        for config in configs {
            config.validate()?;
            let (mode, resource, scopes) = match &config.mode {
                Mode::Oauth { url, scopes, .. } => (
                    "oauth",
                    secure_url(url)?.host_str().unwrap_or_default().to_owned(),
                    scopes.clone(),
                ),
                Mode::Helper { .. } => ("helper", "local helper".into(), vec![]),
            };
            use sha2::Digest;
            let key = format!(
                "{:x}",
                sha2::Sha256::digest(
                    serde_json::to_vec(&config).map_err(|_| "invalid connection")?
                )
            );
            let status = Status {
                name: config.name.clone(),
                mode: mode.into(),
                resource,
                state: State::Starting,
                account: None,
                scopes,
                expires_at: None,
                last_use: None,
                last_status: None,
                error: None,
                output: vec![],
            };
            let name = config.name.clone();
            if connections
                .insert(
                    name,
                    Arc::new(Connection {
                        config,
                        key,
                        status: Mutex::new(status),
                        session: AsyncMutex::new(Session {
                            tokens: None,
                            target: None,
                            generation: CancellationToken::new(),
                        }),
                        action: AsyncMutex::new(()),
                        helper: AsyncMutex::new(None),
                    }),
                )
                .is_some()
            {
                return Err("duplicate connection name".into());
            }
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|_| "cannot bind connection proxy")?;
        let base_url = format!(
            "http://{}/",
            listener
                .local_addr()
                .map_err(|_| "cannot bind connection proxy")?
        );
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .connect_timeout(Duration::from_secs(5))
            .read_timeout(STREAM_IDLE)
            .build()
            .map_err(|_| "cannot create HTTP client")?;
        let manager = Arc::new(Self {
            client,
            connections,
            store,
            browser,
            base_url,
            secret: random_secret(),
            cancel: CancellationToken::new(),
            permits: Arc::new(Semaphore::new(32)),
            requests: Mutex::default(),
            tasks: Mutex::default(),
        });
        let routes = axum::Router::new()
            .route("/mcp/{name}", any(proxy))
            .with_state(Arc::downgrade(&manager));
        let stopped = manager.cancel.clone();
        lock(&manager.tasks).push(tokio::spawn(async move {
            let _ = axum::serve(listener, routes)
                .with_graceful_shutdown(stopped.cancelled_owned())
                .await;
        }));
        // Helper readiness and secure-store access must never postpone agent autostart
        // indefinitely. Background initialization continues after this bounded wait.
        let mut started = Vec::new();
        for connection in manager.connections.values() {
            let m = manager.clone();
            let c = connection.clone();
            started.push(tokio::spawn(async move {
                m.initialize(c).await;
            }));
        }
        let _ = tokio::time::timeout(Duration::from_secs(30), async {
            for task in started {
                let _ = task.await;
            }
        })
        .await;
        let weak = Arc::downgrade(&manager);
        let stopped = manager.cancel.clone();
        lock(&manager.tasks).push(tokio::spawn(async move {
            loop {
                tokio::select! { _=stopped.cancelled()=>return, _=tokio::time::sleep(Duration::from_secs(30))=>{} }
                let Some(m)=weak.upgrade() else { return };
                for c in m.connections.values() {
                    if lock(&c.status).state == State::Ready && matches!(c.config.mode,Mode::Oauth {..}) {
                        let _=m.access(c,false).await;
                    }
                }
            }
        }));
        Ok(manager)
    }

    pub fn statuses(&self) -> Vec<Status> {
        self.connections
            .values()
            .map(|c| lock(&c.status).clone())
            .collect()
    }
    pub fn link(&self) -> Link {
        Link {
            base_url: self.base_url.clone(),
            secret: self.secret.clone(),
            connections: self.statuses(),
        }
    }
    pub fn shutdown(&self) {
        self.cancel.cancel();
        for task in lock(&self.tasks).drain(..) {
            task.abort();
        }
        for c in self.connections.values() {
            if let Ok(session) = c.session.try_lock() {
                session.generation.cancel();
            }
            if let Ok(helper) = c.helper.try_lock()
                && let Some((cancel, _)) = helper.as_ref()
            {
                cancel.cancel();
            }
        }
    }

    pub async fn serve_discovery(self: &Arc<Self>) -> Result<(), String> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let endpoint = crate::discovery_endpoint().ok_or("no user runtime directory")?;
        let mut listener = push_bridge_control::transport::Listener::bind(&endpoint)
            .map_err(|_| "cannot bind tray discovery")?;
        let weak = Arc::downgrade(self);
        let cancel = self.cancel.clone();
        let permits = Arc::new(Semaphore::new(8));
        lock(&self.tasks).push(tokio::spawn(async move {
            loop {
                let stream =
                    tokio::select! { _=cancel.cancelled()=>return, s=listener.accept()=>s };
                let Ok(mut stream) = stream else { return };
                let Ok(permit) = permits.clone().try_acquire_owned() else {
                    continue;
                };
                let weak = weak.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    let _ = tokio::time::timeout(Duration::from_secs(2), async {
                        let mut request = [0; 12];
                        stream.read_exact(&mut request).await.ok()?;
                        if &request != b"connections\n" {
                            return None;
                        }
                        let m = weak.upgrade()?;
                        let data = zeroize::Zeroizing::new(serde_json::to_vec(&m.link()).ok()?);
                        if data.len() > crate::MAX_CONTROL_BYTES {
                            return None;
                        }
                        stream.write_all(&data).await.ok()?;
                        stream.shutdown().await.ok()
                    })
                    .await;
                });
            }
        }));
        Ok(())
    }

    async fn initialize(self: Arc<Self>, c: Arc<Connection>) {
        match &c.config.mode {
            Mode::Oauth { .. } => {
                let loaded = self.store.get(&c.key).await;
                match loaded {
                    Ok(Some(value)) => {
                        let value = zeroize::Zeroizing::new(value);
                        match serde_json::from_str::<Tokens>(&value) {
                            Ok(tokens) if tokens.metadata.validate().is_ok() => {
                                c.session.lock().await.tokens = Some(tokens);
                                if self.access(&c, false).await.is_err() {
                                    self.fail(
                                        &c,
                                        State::NeedsSignIn,
                                        "silent token acquisition failed",
                                    );
                                }
                            }
                            _ => self.fail(
                                &c,
                                State::NeedsSignIn,
                                "stored credential is invalid; sign in again",
                            ),
                        }
                    }
                    Ok(None) => self.fail(&c, State::NeedsSignIn, "sign in from the tray"),
                    Err(_) => self.fail(&c, State::NeedsSignIn, "OS secure store unavailable"),
                }
            }
            Mode::Helper { .. } => {
                self.start_helper(c).await;
            }
        }
    }

    fn fail(&self, c: &Connection, state: State, message: &str) {
        let mut status = lock(&c.status);
        status.state = state;
        status.error = Some(message.into());
    }

    async fn save(&self, c: &Connection, tokens: &Tokens) -> Result<(), String> {
        let value = zeroize::Zeroizing::new(
            serde_json::to_string(tokens).map_err(|_| "cannot encode credential")?,
        );
        self.store
            .set(&c.key, &value)
            .await
            .map_err(|_| "OS secure store could not save credential".into())
    }

    fn ready(&self, c: &Connection, tokens: &Tokens) {
        let mut s = lock(&c.status);
        s.state = State::Ready;
        s.error = None;
        s.account = tokens.account.clone();
        s.scopes = tokens.scopes.clone();
        s.expires_at = Some(tokens.expires_at);
    }

    async fn access(&self, c: &Connection, force: bool) -> Result<String, String> {
        let mut session = c.session.lock().await;
        let Some(tokens) = session.tokens.as_mut() else {
            return Err("sign in from the tray".into());
        };
        if force || tokens.expires_at <= now() + 60 {
            match self.refresh(tokens).await {
                Ok(()) => {
                    if let Err(e) = self.save(c, tokens).await {
                        session.tokens = None;
                        self.fail(c, State::NeedsSignIn, &e);
                        return Err(e);
                    }
                }
                Err(_) => {
                    session.tokens = None;
                    session.generation.cancel();
                    self.fail(
                        c,
                        State::NeedsSignIn,
                        "silent refresh failed; sign in from the tray",
                    );
                    return Err("silent refresh failed".into());
                }
            }
        }
        self.ready(c, tokens);
        Ok(tokens.access_token.clone())
    }

    pub async fn action(self: &Arc<Self>, name: &str, action: Action) -> Result<(), String> {
        let c = self
            .connections
            .get(name)
            .ok_or("unknown connection")?
            .clone();
        let _guard = c
            .action
            .try_lock()
            .map_err(|_| "a connection action is already running")?;
        let result = match action {
            Action::SignOut => {
                if let Some((cancel, task)) = c.helper.lock().await.take() {
                    cancel.cancel();
                    let _ = tokio::time::timeout(Duration::from_secs(5), task).await;
                }
                let mut session = c.session.lock().await;
                session.generation.cancel();
                session.tokens = None;
                session.target = None;
                {
                    let mut s = lock(&c.status);
                    s.state = State::SignedOut;
                    s.account = None;
                    s.expires_at = None;
                    s.error = None;
                }
                self.store
                    .clear(&c.key)
                    .await
                    .map_err(|_| "OS secure store could not clear credential".into())
            }
            Action::SignIn if matches!(c.config.mode, Mode::Helper { .. }) => {
                self.start_helper(c.clone()).await;
                Ok(())
            }
            Action::Refresh if matches!(c.config.mode, Mode::Helper { .. }) => {
                self.stop_helper(&c).await;
                self.start_helper(c.clone()).await;
                Ok(())
            }
            Action::SignIn => self.sign_in(&c).await,
            Action::Refresh => self.access(&c, true).await.map(|_| ()),
            Action::Test => self.test(&c).await,
        };
        if result.is_err() && !matches!(action, Action::SignOut) {
            let state = if matches!(action, Action::Test) {
                lock(&c.status).state.clone()
            } else if matches!(c.config.mode, Mode::Oauth { .. }) {
                State::NeedsSignIn
            } else {
                State::Failing
            };
            self.fail(
                &c,
                state,
                match action {
                    Action::SignIn => "sign-in failed; check connection registration and try again",
                    Action::Refresh => "silent refresh failed; sign in from the tray",
                    _ => "MCP initialize test failed",
                },
            );
        }
        result
    }

    async fn test(&self, c: &Connection) -> Result<(), String> {
        let request=self.client.post(format!("{}mcp/{}",self.base_url,c.config.name))
            .bearer_auth(&self.secret).header("accept","application/json, text/event-stream")
            .json(&serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
                "protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"push-agent-tray","version":"1"}}}));
        let response = tokio::time::timeout(HEADER_TIMEOUT, request.send())
            .await
            .map_err(|_| "test timed out")?
            .map_err(|_| "test failed")?;
        let code = response.status().as_u16();
        {
            let mut s = lock(&c.status);
            s.last_use = Some(now());
            s.last_status = Some(code);
        }
        if !response.status().is_success() {
            return Err("MCP initialize refused".into());
        }
        let sse = response
            .headers()
            .get("content-type")
            .and_then(|s| s.to_str().ok())
            .is_some_and(|s| s.starts_with("text/event-stream"));
        let mut stream = response.bytes_stream();
        tokio::time::timeout(HEADER_TIMEOUT, async {
            let mut bytes = Vec::new();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(|_| "initialize stream failed")?;
                if bytes.len() + chunk.len() > crate::MAX_CONTROL_BYTES {
                    return Err("initialize response too large".into());
                }
                bytes.extend_from_slice(&chunk);
                let text = String::from_utf8_lossy(&bytes).replace("\r\n", "\n");
                let messages = if sse {
                    text.split("\n\n")
                        .map(|event| {
                            event
                                .lines()
                                .filter_map(|l| l.strip_prefix("data:"))
                                .map(str::trim_start)
                                .collect::<Vec<_>>()
                                .join("\n")
                        })
                        .collect()
                } else {
                    vec![text]
                };
                for message in messages {
                    if let Ok(value) = serde_json::from_str::<serde_json::Value>(&message) {
                        if value.get("id") != Some(&serde_json::json!(1)) {
                            continue;
                        }
                        return if value.get("error").is_none()
                            && value
                                .pointer("/result/protocolVersion")
                                .and_then(|v| v.as_str())
                                .is_some()
                        {
                            Ok(())
                        } else {
                            Err("invalid initialize response".into())
                        };
                    }
                }
            }
            Err("invalid initialize response".into())
        })
        .await
        .map_err(|_| "initialize response timed out")?
    }

    async fn target(
        &self,
        c: &Connection,
    ) -> Result<(String, Option<zeroize::Zeroizing<String>>), String> {
        if lock(&c.status).state != State::Ready {
            return Err("connection not ready".into());
        }
        match &c.config.mode {
            Mode::Oauth { url, .. } => Ok((
                url.clone(),
                Some(zeroize::Zeroizing::new(self.access(c, false).await?)),
            )),
            Mode::Helper { .. } => {
                let s = c.session.lock().await;
                Ok((s.target.clone().ok_or("helper unavailable")?, None))
            }
        }
    }
}

impl Drop for Manager {
    fn drop(&mut self) {
        self.shutdown();
        self.secret.zeroize();
    }
}

async fn proxy(
    AxumState(weak): AxumState<std::sync::Weak<Manager>>,
    Path(name): Path<String>,
    request: Request,
) -> Response {
    use subtle::ConstantTimeEq;
    let Some(m) = weak.upgrade() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let port = url::Url::parse(&m.base_url)
        .ok()
        .and_then(|u| u.port())
        .unwrap_or_default();
    let headers = request.headers();
    if headers.contains_key("origin")
        || headers.get_all("host").iter().count() != 1
        || !headers
            .get("host")
            .and_then(|h| h.to_str().ok())
            .is_some_and(|h| h == format!("127.0.0.1:{port}") || h == format!("localhost:{port}"))
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let expected = format!("Bearer {}", m.secret);
    if headers.get_all("authorization").iter().count() != 1
        || !headers
            .get("authorization")
            .is_some_and(|v| bool::from(v.as_bytes().ct_eq(expected.as_bytes())))
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if !matches!(
        *request.method(),
        axum::http::Method::GET | axum::http::Method::POST | axum::http::Method::DELETE
    ) {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    {
        let mut r = lock(&m.requests);
        let now = std::time::Instant::now();
        while r
            .front()
            .is_some_and(|t| now.duration_since(*t) >= Duration::from_secs(1))
        {
            r.pop_front();
        }
        if r.len() >= 120 {
            return StatusCode::TOO_MANY_REQUESTS.into_response();
        }
        r.push_back(now);
    }
    let Ok(permit) = m.permits.clone().try_acquire_owned() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    let Some(c) = m.connections.get(&name) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let start = std::time::Instant::now();
    let response = forward(&m, c, request, permit).await;
    let status = response.status();
    {
        let mut s = lock(&c.status);
        s.last_use = Some(now());
        s.last_status = Some(status.as_u16());
        if status.is_server_error() && s.error.is_none() {
            s.error = Some(format!("MCP request failed ({})", status.as_u16()));
        } else if status.is_success() && s.state == State::Ready {
            s.error = None;
        }
    }
    tracing::info!(
        connection = name,
        status = status.as_u16(),
        duration_ms = start.elapsed().as_millis() as u64
    );
    response
}

async fn forward(
    m: &Manager,
    c: &Connection,
    request: Request,
    permit: tokio::sync::OwnedSemaphorePermit,
) -> Response {
    let (parts, body) = request.into_parts();
    let body = match tokio::time::timeout(
        Duration::from_secs(10),
        axum::body::to_bytes(body, MAX_BODY),
    )
    .await
    {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(_)) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
        Err(_) => return StatusCode::REQUEST_TIMEOUT.into_response(),
    };
    let generation = c.session.lock().await.generation.clone();
    let mut attempt = 0;
    let response = loop {
        let (target, token) = match m.target(c).await {
            Ok(t) => t,
            Err(_) => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
        };
        let mut req = m
            .client
            .request(parts.method.clone(), target)
            .body(body.clone());
        for name in [
            "accept",
            "content-type",
            "mcp-session-id",
            "mcp-protocol-version",
            "last-event-id",
        ] {
            if let Some(value) = parts.headers.get(name) {
                req = req.header(name, value);
            }
        }
        if let Some(token) = token {
            req = req.bearer_auth(&*token);
        }
        let sent = tokio::select! {
            _=m.cancel.cancelled()=>return StatusCode::SERVICE_UNAVAILABLE.into_response(),
            _=generation.cancelled()=>return StatusCode::SERVICE_UNAVAILABLE.into_response(),
            r=tokio::time::timeout(HEADER_TIMEOUT,req.send())=>r
        };
        let response = match sent {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => return StatusCode::BAD_GATEWAY.into_response(),
            Err(_) => return StatusCode::GATEWAY_TIMEOUT.into_response(),
        };
        if response.status() != StatusCode::UNAUTHORIZED
            || !matches!(c.config.mode, Mode::Oauth { .. })
        {
            break response;
        }
        if attempt > 0 || m.access(c, true).await.is_err() {
            m.fail(
                c,
                State::NeedsSignIn,
                "server refused authorization; sign in from the tray",
            );
            let mut s = c.session.lock().await;
            s.generation.cancel();
            s.tokens = None;
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        attempt += 1;
    };
    let status = response.status();
    let mut out = HeaderMap::new();
    for name in [
        "content-type",
        "mcp-session-id",
        "mcp-protocol-version",
        "cache-control",
        "retry-after",
    ] {
        if let Some(v) = response.headers().get(name) {
            out.insert(axum::http::HeaderName::from_static(name), v.clone());
        }
    }
    let cancel = m.cancel.clone();
    let stream = response.bytes_stream();
    let expires = tokio::time::Instant::now() + STREAM_LIFETIME;
    let stream = futures_util::stream::unfold(
        (stream, 0usize, permit),
        move |(mut stream, total, permit)| {
            let cancel = cancel.clone();
            let generation = generation.clone();
            async move {
                let next = tokio::select! {
                    _=cancel.cancelled()=>return None,
                    _=generation.cancelled()=>return None,
                    _=tokio::time::sleep_until(expires)=>return None,
                    r=tokio::time::timeout(STREAM_IDLE,stream.next())=>r
                };
                match next {
                    Ok(Some(Ok(bytes))) if total.saturating_add(bytes.len()) <= MAX_RESPONSE => {
                        let count = total + bytes.len();
                        Some((Ok::<_, std::io::Error>(bytes), (stream, count, permit)))
                    }
                    Ok(None) => None,
                    _ => Some((
                        Err(std::io::Error::other(
                            "MCP response exceeded streaming bounds",
                        )),
                        (stream, MAX_RESPONSE, permit),
                    )),
                }
            }
        },
    );
    (status, out, Body::from_stream(stream)).into_response()
}

#[cfg(test)]
mod tests;
