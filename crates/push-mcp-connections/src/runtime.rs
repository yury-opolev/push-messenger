//! OAuth and upstream HTTP live only in the desktop supervisor.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::BufReader;
use tokio::sync::{Mutex as AsyncMutex, Semaphore, mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroize;

use crate::{ConnectionConfig, Link, State, Status, adapter, secure_url};
mod callback;
mod oauth;
mod store;
pub use store::SecureStore;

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

#[async_trait::async_trait]
pub trait TokenStore: Send + Sync {
    async fn cleanup(&self) -> Result<(), String> {
        Ok(())
    }
    async fn get(&self, key: &str) -> Result<Option<String>, String>;
    async fn set(&self, key: &str, value: &str) -> Result<(), String>;
    async fn clear(&self, key: &str) -> Result<(), String>;
}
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
    Cancel,
}

#[derive(Clone)]
struct Tokens {
    access_token: String,
    refresh_token: Option<String>,
    expires_at: u64,
    account: Option<String>,
    scopes: Vec<String>,
    metadata: oauth::Metadata,
    client_id: String,
    resource: Option<String>,
    id_token: Option<String>,
}
impl Drop for Tokens {
    fn drop(&mut self) {
        self.access_token.zeroize();
        if let Some(token) = &mut self.refresh_token {
            token.zeroize();
        }
        if let Some(token) = &mut self.id_token {
            token.zeroize();
        }
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Credential {
    binding: String,
    refresh_token: String,
    account: Option<String>,
    scopes: Vec<String>,
    metadata: oauth::Metadata,
    client_id: String,
    resource: Option<String>,
}
impl Drop for Credential {
    fn drop(&mut self) {
        self.refresh_token.zeroize();
    }
}
#[derive(Clone)]
struct Epoch {
    number: u64,
    cancel: CancellationToken,
}
struct Session {
    epoch: Epoch,
    tokens: Option<Tokens>,
    status: Status,
    revoking: bool,
    pending: Option<callback::Pending>,
}
struct Connection {
    enabled: std::sync::atomic::AtomicBool,
    config: ConnectionConfig,
    key: String,
    binding: String,
    session: Mutex<Session>,
    action: AsyncMutex<()>,
    refresh: AsyncMutex<()>,
    writes: mpsc::UnboundedSender<Write>,
}
enum Write {
    Save {
        epoch: Epoch,
        credential: Box<Credential>,
        done: oneshot::Sender<Result<(), String>>,
    },
    Clear {
        done: oneshot::Sender<Result<(), String>>,
    },
}

pub struct Manager {
    client: reqwest::Client,
    connections: BTreeMap<String, Arc<Connection>>,
    store: Arc<dyn TokenStore>,
    browser: Arc<dyn Browser>,
    cancel: CancellationToken,
    permits: Arc<Semaphore>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl Manager {
    pub async fn start(
        configs: Vec<ConnectionConfig>,
        store: Arc<dyn TokenStore>,
        browser: Arc<dyn Browser>,
    ) -> Result<Arc<Self>, String> {
        crate::validate_configs(&configs)?;
        let cleanup = if configs.is_empty() {
            Ok(())
        } else {
            store.cleanup().await
        };
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .connect_timeout(Duration::from_secs(5))
            .read_timeout(STREAM_IDLE)
            .build()
            .map_err(|_| "cannot create HTTP client")?;
        let mut connections = BTreeMap::new();
        let mut writers = Vec::new();
        for config in configs {
            config.validate()?;
            use sha2::Digest;
            let binding = format!(
                "{:x}",
                sha2::Sha256::digest(serde_json::to_vec(&config).unwrap())
            );
            let status = Status {
                name: config.name.clone(),
                mode: "oauth".into(),
                resource: secure_url(&config.url)?
                    .host_str()
                    .unwrap_or_default()
                    .into(),
                state: State::Starting,
                account: None,
                scopes: config.scopes.clone(),
                expires_at: None,
                last_use: None,
                last_status: None,
                error: None,
            };
            let (writes, receiver) = mpsc::unbounded_channel();
            let c = Arc::new(Connection {
                enabled: std::sync::atomic::AtomicBool::new(true),
                key: format!("v2/{}", config.name),
                config,
                binding,
                session: Mutex::new(Session {
                    epoch: Epoch {
                        number: 0,
                        cancel: CancellationToken::new(),
                    },
                    tokens: None,
                    status,
                    revoking: false,
                    pending: None,
                }),
                action: AsyncMutex::new(()),
                refresh: AsyncMutex::new(()),
                writes,
            });
            if connections
                .insert(c.config.name.clone(), c.clone())
                .is_some()
            {
                return Err("duplicate connection name".into());
            }
            writers.push((c, receiver));
        }
        let m = Arc::new(Self {
            client,
            connections,
            store,
            browser,
            cancel: CancellationToken::new(),
            permits: Arc::new(Semaphore::new(32)),
            tasks: Mutex::default(),
        });
        for (c, receiver) in writers {
            let store = m.store.clone();
            let weak = Arc::downgrade(&c);
            lock(&m.tasks).push(tokio::spawn(async move {
                store_worker(weak, store, receiver).await
            }));
            if let Err(error) = &cleanup {
                let mut session = lock(&c.session);
                session.status.state = State::NeedsSignIn;
                session.status.error = Some(
                    store::public_error(error)
                        .unwrap_or("Secure credential storage unavailable")
                        .into(),
                );
            } else {
                let manager = m.clone();
                let epoch = lock(&c.session).epoch.clone();
                lock(&m.tasks).push(tokio::spawn(
                    async move { manager.initialize(c, epoch).await },
                ));
            }
        }
        let weak = Arc::downgrade(&m);
        let cancel = m.cancel.clone();
        lock(&m.tasks).push(tokio::spawn(async move {
            loop {
                tokio::select! { _=cancel.cancelled()=>break, _=tokio::time::sleep(Duration::from_secs(30))=>{} }
                let Some(m) = weak.upgrade() else { break };
                for c in m.connections.values() {
                    if lock(&c.session).status.state == State::Ready {
                        let epoch = lock(&c.session).epoch.clone();
                        let _ = m.access(c, &epoch, false).await;
                    }
                }
            }
        }));
        Ok(m)
    }
    pub fn statuses(&self) -> Vec<Status> {
        self.connections
            .values()
            .filter(|c| c.enabled.load(std::sync::atomic::Ordering::SeqCst))
            .map(|c| lock(&c.session).status.clone())
            .collect()
    }
    pub fn link(&self) -> Link {
        Link {
            connections: self.statuses(),
        }
    }
    pub fn config(&self, name: &str) -> Option<&ConnectionConfig> {
        self.connections.get(name).map(|c| &c.config)
    }
    pub async fn remove(self: &Arc<Self>, name: &str) -> Result<(), String> {
        let c = self.connections.get(name).ok_or("unknown connection")?;
        {
            let _session = lock(&c.session);
            c.enabled.store(false, std::sync::atomic::Ordering::SeqCst);
        }
        let result = self.action(name, Action::SignOut).await;
        if result.is_err() {
            let _session = lock(&c.session);
            c.enabled.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        result
    }
    pub fn shutdown(&self) {
        self.cancel.cancel();
        for c in self.connections.values() {
            let mut session = lock(&c.session);
            session.epoch.cancel.cancel();
            session.pending = None;
        }
        for task in lock(&self.tasks).drain(..) {
            task.abort();
        }
    }
    pub async fn serve_discovery(self: &Arc<Self>) -> Result<(), String> {
        self.serve_endpoint(crate::discovery_endpoint().ok_or("no user runtime directory")?)
            .await
    }
    async fn serve_endpoint(
        self: &Arc<Self>,
        endpoint: push_bridge_control::Endpoint,
    ) -> Result<(), String> {
        let mut listener = push_bridge_control::transport::Listener::bind(&endpoint)
            .map_err(|_| "cannot bind tray connections IPC")?;
        let weak = Arc::downgrade(self);
        let cancel = self.cancel.clone();
        let permits = Arc::new(Semaphore::new(64));
        lock(&self.tasks).push(tokio::spawn(async move {
            loop {
                let stream = tokio::select! { _=cancel.cancelled()=>break, s=listener.accept()=>s };
                let Ok(stream) = stream else { break };
                let Ok(permit) = permits.clone().try_acquire_owned() else {
                    continue;
                };
                let Some(m) = weak.upgrade() else { break };
                let cancel = cancel.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    tokio::select! { _=cancel.cancelled()=>{}, _=m.serve_stream(stream)=>{} }
                });
            }
        }));
        Ok(())
    }
    async fn serve_stream(self: Arc<Self>, stream: push_bridge_control::transport::Stream) {
        let (reader, mut writer) = tokio::io::split(stream);
        let mut reader = BufReader::new(reader);
        let first = tokio::time::timeout(
            Duration::from_secs(2),
            adapter::read_message(&mut reader, crate::MAX_CONTROL_BYTES),
        )
        .await;
        let Ok(Ok(Some(first))) = first else { return };
        let Ok(first) = serde_json::from_slice::<Value>(&first) else {
            return;
        };
        if let Some(uri) = first.get("oauth_callback").and_then(Value::as_str) {
            let outcome = if first.as_object().is_some_and(|o| o.len() == 1) {
                self.callback_outcome(uri)
            } else {
                crate::CallbackOutcome::InvalidParameters
            };
            let _ = adapter::write_message(
                &mut writer,
                &json!({"accepted":outcome.accepted(),"reason":outcome}),
            )
            .await;
            return;
        }
        if first.get("status") == Some(&Value::Bool(true)) {
            let _ =
                adapter::write_message(&mut writer, &serde_json::to_value(self.link()).unwrap())
                    .await;
            return;
        }
        let Some(name) = first.get("connect").and_then(Value::as_str) else {
            return;
        };
        let connection = self.connections.get(name).cloned();
        let session = Arc::new(AdapterSession::default());
        let (tx, mut rx) = mpsc::channel::<Value>(32);
        let mut requests = tokio::task::JoinSet::new();
        let mut pending = Vec::new();
        loop {
            tokio::select! {
                data = adapter::read_buffered(&mut reader, &mut pending, crate::MAX_MESSAGE) => {
                    let Ok(Some(data)) = data else { break };
                    let Ok(message) = serde_json::from_slice::<Value>(&data) else { break };
                    let id = message.get("id").cloned().unwrap_or(Value::Null);
                    let Some(c) = connection.clone() else {
                        let _ = adapter::write_message(&mut writer, &adapter::error(id, "unknown connection in tray")).await;
                        break;
                    };
                    if requests.len() >= 32 {
                        let _ = tx.try_send(adapter::error(id, "too many MCP requests"));
                        continue;
                    }
                    let start_events=message_method_initialized(&data)&&!session_get_started(&session);
                    let m = self.clone();
                    let tx = tx.clone();
                    let session = session.clone();
                    requests.spawn(async move {
                        let epoch = lock(&c.session).epoch.clone();
                        let result = tokio::select! {
                            _=epoch.cancel.cancelled()=>Err("signed out".into()),
                            r=m.forward(&c, &epoch, session.clone(), &message, &tx)=>r
                        };
                        if result.is_ok()&&start_events {
                            tokio::select! {
                                _=epoch.cancel.cancelled()=>{},
                                _=m.stream_events(&c,&epoch,session,&tx)=>{}
                            }
                        }
                        if let Err(error) = result
                            && message.get("id").is_some() {
                            {
                                let mut s = lock(&c.session);
                                if check(&s, &epoch).is_ok() { s.status.error=Some(error.clone()); }
                            }
                            let _ = tx.send(adapter::error(id, &error)).await;
                        }
                    });
                }
                Some(message) = rx.recv() => {
                    if !matches!(tokio::time::timeout(Duration::from_secs(10),
                        adapter::write_message(&mut writer, &message)).await, Ok(Ok(()))) { break; }
                }
                Some(_) = requests.join_next(), if !requests.is_empty() => {}
            }
        }
        requests.abort_all();
    }
    async fn initialize(self: Arc<Self>, c: Arc<Connection>, epoch: Epoch) {
        let result = async {
            let Some(account_key) = self.store.get(&c.key).await? else {
                return Err("sign in from the tray".into());
            };
            if !account_key.starts_with(&format!("{}/", c.key)) {
                return Err("invalid stored account".into());
            }
            let value = zeroize::Zeroizing::new(
                self.store
                    .get(&account_key)
                    .await?
                    .ok_or("missing stored credential")?,
            );
            let credential: Credential =
                serde_json::from_str(&value).map_err(|_| "invalid stored credential")?;
            credential.metadata.validate()?;
            if credential.binding != c.binding
                || credential.client_id != c.config.client_id
                || credential.resource.as_deref() != c.config.resource_indicator()
            {
                return Err("stored credential does not match configuration".into());
            }
            let tokens = Tokens {
                access_token: String::new(),
                refresh_token: Some(credential.refresh_token.clone()),
                expires_at: 0,
                account: credential.account.clone(),
                scopes: credential.scopes.clone(),
                metadata: credential.metadata.clone(),
                client_id: credential.client_id.clone(),
                resource: credential.resource.clone(),
                id_token: None,
            };
            {
                let mut session = lock(&c.session);
                check(&session, &epoch)?;
                session.tokens = Some(tokens);
            }
            self.access(&c, &epoch, true).await.map(|_| ())
        };
        let result: Result<(), String> = tokio::select! {
            _=epoch.cancel.cancelled()=>return, r=result=>r
        };
        if let Err(error) = result {
            self.fail(
                &c,
                &epoch,
                store::public_error(&error)
                    .unwrap_or("silent acquisition failed; sign in from the tray"),
            );
        }
    }
    fn install(&self, c: &Connection, epoch: &Epoch, tokens: Tokens) -> Result<(), String> {
        let mut s = lock(&c.session);
        check(&s, epoch)?;
        s.status.state = State::Ready;
        s.status.error = None;
        s.status.account = tokens.account.clone();
        s.status.scopes = tokens.scopes.clone();
        s.status.expires_at = Some(tokens.expires_at);
        s.tokens = Some(tokens);
        Ok(())
    }
    fn fail(&self, c: &Connection, epoch: &Epoch, message: &str) {
        let mut s = lock(&c.session);
        if check(&s, epoch).is_ok() {
            s.status.state = State::NeedsSignIn;
            s.status.error = Some(message.into());
            s.tokens = None;
            s.pending = None;
        }
    }
    async fn save(&self, c: &Connection, epoch: &Epoch, tokens: &Tokens) -> Result<(), String> {
        let credential = Credential {
            binding: c.binding.clone(),
            refresh_token: tokens
                .refresh_token
                .clone()
                .ok_or("provider did not issue a refresh token")?,
            account: tokens.account.clone(),
            scopes: tokens.scopes.clone(),
            metadata: tokens.metadata.clone(),
            client_id: tokens.client_id.clone(),
            resource: tokens.resource.clone(),
        };
        let (done, receiver) = oneshot::channel();
        {
            let session = lock(&c.session);
            check(&session, epoch)?;
            c.writes
                .send(Write::Save {
                    epoch: epoch.clone(),
                    credential: Box::new(credential),
                    done,
                })
                .map_err(|_| "secure store worker unavailable")?;
        }
        receiver
            .await
            .map_err(|_| "secure store worker unavailable")?
    }
    async fn access(
        &self,
        c: &Connection,
        epoch: &Epoch,
        force: bool,
    ) -> Result<zeroize::Zeroizing<String>, String> {
        let future = async {
            let _refresh = c.refresh.lock().await;
            let mut tokens = {
                let s = lock(&c.session);
                check(&s, epoch)?;
                s.tokens
                    .clone()
                    .ok_or_else(|| format!("{} needs sign-in in the tray", c.config.name))?
            };
            if force || tokens.expires_at <= now() + 60 {
                if self.refresh(&mut tokens, &c.config.scopes).await.is_err() {
                    self.fail(c, epoch, "silent refresh failed; sign in from the tray");
                    return Err(format!("{} needs sign-in in the tray", c.config.name));
                }
                if let Err(error) = self.save(c, epoch, &tokens).await {
                    self.fail(
                        c,
                        epoch,
                        store::public_error(&error)
                            .unwrap_or("OS secure store unavailable; sign in again"),
                    );
                    return Err(error);
                }
                self.install(c, epoch, tokens.clone())?;
            }
            check(&lock(&c.session), epoch)?;
            Ok(zeroize::Zeroizing::new(tokens.access_token.clone()))
        };
        tokio::select! { _=epoch.cancel.cancelled()=>Err("signed out".into()), r=future=>r }
    }
    pub async fn action(self: &Arc<Self>, name: &str, action: Action) -> Result<(), String> {
        let c = self
            .connections
            .get(name)
            .ok_or("unknown connection")?
            .clone();
        if matches!(action, Action::SignOut | Action::Cancel) {
            let epoch = {
                let mut s = lock(&c.session);
                s.epoch.cancel.cancel();
                s.epoch = Epoch {
                    number: s.epoch.number + 1,
                    cancel: CancellationToken::new(),
                };
                s.tokens = None;
                s.revoking = true;
                s.pending = None;
                s.status.state = State::SignedOut;
                s.status.account = None;
                s.status.expires_at = None;
                s.status.error = None;
                s.epoch.clone()
            };
            let (done, receiver) = oneshot::channel();
            c.writes
                .send(Write::Clear { done })
                .map_err(|_| "secure store worker unavailable")?;
            let result = receiver
                .await
                .map_err(|_| "secure store worker unavailable")?;
            let mut s = lock(&c.session);
            if s.epoch.number == epoch.number {
                s.revoking = false;
                if let Err(error) = &result {
                    s.status.error = Some(
                        store::public_error(error)
                            .unwrap_or("OS secure store could not clear credential")
                            .into(),
                    );
                }
            }
            return result;
        }
        let _action = c
            .action
            .try_lock()
            .map_err(|_| "a connection action is already running")?;
        let epoch = {
            let mut s = lock(&c.session);
            if !c.enabled.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("connection was removed".into());
            }
            if s.revoking {
                return Err("sign-out is completing".into());
            }
            if matches!(action, Action::SignIn) {
                s.epoch.cancel.cancel();
                s.epoch = Epoch {
                    number: s.epoch.number + 1,
                    cancel: CancellationToken::new(),
                };
                s.status.state = State::SigningIn;
                s.pending = None;
                s.tokens = None;
                s.status.account = None;
                s.status.expires_at = None;
            }
            s.epoch.clone()
        };
        let result = tokio::select! {
            _=epoch.cancel.cancelled()=>Err("signed out".into()),
            r=async {
                match action {
                    Action::SignIn => {
                        let tokens = self.sign_in(&c, &epoch).await?;
                        self.save(&c, &epoch, &tokens).await?;
                        self.install(&c, &epoch, tokens)
                    }
                    Action::Refresh => self.access(&c, &epoch, true).await.map(|_| ()),
                    Action::Test => self.test(&c, &epoch).await,
                    _ => unreachable!()
                }
            }=>r
        };
        {
            let mut s = lock(&c.session);
            if check(&s, &epoch).is_ok() {
                s.pending = None;
            }
        }
        if let Err(error) = &result {
            let mut s = lock(&c.session);
            if check(&s, &epoch).is_ok() {
                s.status.error = Some(if error.starts_with("Authorization refused: ") {
                    error.clone()
                } else if let Some(error) = store::public_error(error) {
                    error.into()
                } else {
                    "Connection action failed; check registration or sign in again".into()
                });
                if !matches!(action, Action::Test) {
                    s.status.state = State::NeedsSignIn;
                    s.tokens = None;
                }
            }
        }
        result
    }
    async fn test(&self, c: &Connection, epoch: &Epoch) -> Result<(), String> {
        let (sender, mut receiver) = mpsc::channel(8);
        let message = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"push-agent-tray","version":"1"}}});
        let future = self.forward(c, epoch, Arc::default(), &message, &sender);
        tokio::pin!(future);
        tokio::time::timeout(HEADER_TIMEOUT, async {
            loop {
                tokio::select! {
                    biased;
                    Some(value)=receiver.recv()=>{
                        if value["id"] == 1 { return if value.pointer("/result/protocolVersion").and_then(Value::as_str).is_some() {
                            Ok(())
                        } else { Err("invalid initialize response".into()) }; }
                    }
                    r=&mut future=>{
                        r?;
                        while let Ok(value)=receiver.try_recv() {
                            if value["id"]==1 && value.pointer("/result/protocolVersion").and_then(Value::as_str).is_some() {
                                return Ok(());
                            }
                        }
                        return Err("invalid initialize response".into());
                    },
                }
            }
        }).await.map_err(|_| "initialize timed out")?
    }
    async fn forward(
        &self,
        c: &Connection,
        epoch: &Epoch,
        session: Arc<AdapterSession>,
        message: &Value,
        sender: &mpsc::Sender<Value>,
    ) -> Result<(), String> {
        {
            let mut session_epoch = lock(&session.epoch);
            if session_epoch.is_some_and(|n| n != epoch.number) {
                return Err("signed out; restart this backend adapter".into());
            }
            *session_epoch = Some(epoch.number);
        }
        let _permit = self
            .permits
            .clone()
            .try_acquire_owned()
            .map_err(|_| "too many MCP requests")?;
        let token = self.access(c, epoch, false).await?;
        let mut attempts = 0;
        let mut token = token;
        let response = loop {
            let id = session.id.lock().await.clone();
            let mut request = self
                .client
                .post(&c.config.url)
                .bearer_auth(&*token)
                .header("accept", "application/json, text/event-stream")
                .json(message);
            if let Some(id) = id {
                request = request.header("mcp-session-id", id);
            }
            if let Some(version) = message
                .pointer("/params/protocolVersion")
                .and_then(Value::as_str)
            {
                if version.len() > 128 {
                    return Err("invalid protocol version".into());
                }
                *session.version.lock().await = Some(version.to_owned());
            }
            if let Some(version) = session.version.lock().await.clone() {
                request = request.header("mcp-protocol-version", version);
            }
            let response = tokio::time::timeout(HEADER_TIMEOUT, request.send())
                .await
                .map_err(|_| "MCP request timed out")?
                .map_err(|_| "MCP request failed")?;
            {
                let mut s = lock(&c.session);
                check(&s, epoch)?;
                s.status.last_use = Some(now());
                s.status.last_status = Some(response.status().as_u16());
                if response.status().is_success() {
                    s.status.error = None;
                }
            }
            if response.status() != reqwest::StatusCode::UNAUTHORIZED {
                break response;
            }
            if attempts > 0 {
                self.fail(
                    c,
                    epoch,
                    "server refused authorization; sign in from the tray",
                );
                return Err(format!("{} needs sign-in in the tray", c.config.name));
            }
            token = self.access(c, epoch, true).await?;
            attempts += 1;
        };
        if !response.status().is_success() {
            return Err("MCP server refused request".into());
        }
        if let Some(id) = response.headers().get("mcp-session-id") {
            let id = id.to_str().map_err(|_| "invalid MCP session id")?;
            if id.len() > 1024 {
                return Err("invalid MCP session id".into());
            }
            *session.id.lock().await = Some(id.to_owned());
        }
        let sse = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|s| s.starts_with("text/event-stream"));
        let negotiated = (message["method"] == "initialize").then_some(&session.version);
        let body = consume(
            response,
            sse,
            sender,
            message.get("id").cloned(),
            None,
            negotiated,
        );
        tokio::select! {
            _=epoch.cancel.cancelled()=>Err("signed out".into()),
            r=tokio::time::timeout(STREAM_LIFETIME, body)=>r.map_err(|_| "MCP stream expired")?
        }
    }
    async fn stream_events(
        &self,
        c: &Connection,
        epoch: &Epoch,
        session: Arc<AdapterSession>,
        sender: &mpsc::Sender<Value>,
    ) -> Result<(), String> {
        if *lock(&session.epoch) != Some(epoch.number) {
            return Err("signed out".into());
        }
        let Some(id) = session.id.lock().await.clone() else {
            return Ok(());
        };
        'events: loop {
            let mut token = self.access(c, epoch, false).await?;
            let mut attempts = 0;
            let response = loop {
                let mut request = self
                    .client
                    .get(&c.config.url)
                    .bearer_auth(&*token)
                    .header("accept", "text/event-stream")
                    .header("mcp-session-id", &id);
                if let Some(version) = session.version.lock().await.clone() {
                    request = request.header("mcp-protocol-version", version);
                }
                if let Some(last) = session.last_event.lock().await.as_deref()
                    && !last.is_empty()
                {
                    request = request.header("last-event-id", last);
                }
                let response = match tokio::time::timeout(HEADER_TIMEOUT, request.send()).await {
                    Ok(Ok(response)) => response,
                    _ => {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        continue 'events;
                    }
                };
                if response.status().as_u16() != 401 {
                    break response;
                }
                if attempts > 0 {
                    self.fail(
                        c,
                        epoch,
                        "server refused authorization; sign in from the tray",
                    );
                    return Err("connection needs sign-in in the tray".into());
                }
                token = self.access(c, epoch, true).await?;
                attempts += 1;
            };
            if response.status().as_u16() == 405 {
                return Ok(());
            }
            if !response.status().is_success() {
                return Err("MCP event stream unavailable".into());
            }
            let _ = tokio::time::timeout(
                STREAM_LIFETIME,
                consume(
                    response,
                    true,
                    sender,
                    None,
                    Some(&session.last_event),
                    None,
                ),
            )
            .await;
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
}
impl Drop for Manager {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn check(session: &Session, epoch: &Epoch) -> Result<(), String> {
    if session.epoch.number != epoch.number || epoch.cancel.is_cancelled() || session.revoking {
        Err("signed out".into())
    } else {
        Ok(())
    }
}

#[derive(Default)]
struct AdapterSession {
    id: AsyncMutex<Option<String>>,
    last_event: AsyncMutex<Option<String>>,
    version: AsyncMutex<Option<String>>,
    epoch: Mutex<Option<u64>>,
    get_started: std::sync::atomic::AtomicBool,
}

fn message_method_initialized(data: &[u8]) -> bool {
    serde_json::from_slice::<Value>(data).is_ok_and(|v| v["method"] == "notifications/initialized")
}
fn session_get_started(session: &AdapterSession) -> bool {
    session
        .get_started
        .swap(true, std::sync::atomic::Ordering::SeqCst)
}

async fn consume(
    response: reqwest::Response,
    sse: bool,
    sender: &mpsc::Sender<Value>,
    expected: Option<Value>,
    last_event: Option<&AsyncMutex<Option<String>>>,
    negotiated: Option<&AsyncMutex<Option<String>>>,
) -> Result<(), String> {
    let mut stream = response.bytes_stream();
    let mut bytes = Vec::new();
    let mut total = 0usize;
    let mut previous_cr = false;
    while let Some(chunk) = tokio::time::timeout(STREAM_IDLE, stream.next())
        .await
        .map_err(|_| "MCP stream idle")?
    {
        let chunk = chunk.map_err(|_| "MCP stream failed")?;
        total = total.saturating_add(chunk.len());
        if bytes.len() + chunk.len() > crate::MAX_MESSAGE || total > 64 * 1024 * 1024 {
            return Err("MCP response too large".into());
        }
        if sse {
            for byte in chunk {
                if byte == b'\n' && previous_cr {
                    previous_cr = false;
                    continue;
                }
                previous_cr = byte == b'\r';
                bytes.push(if previous_cr { b'\n' } else { byte });
            }
        } else {
            bytes.extend_from_slice(&chunk);
        }
        if sse {
            while let Some(end) = bytes.windows(2).position(|w| w == b"\n\n") {
                let frame: Vec<_> = bytes.drain(..end + 2).collect();
                let text = std::str::from_utf8(&frame).map_err(|_| "invalid MCP stream")?;
                if let Some(last_event) = last_event
                    && let Some(id) = text
                        .lines()
                        .filter_map(|line| line.strip_prefix("id:"))
                        .map(|s| s.strip_prefix(' ').unwrap_or(s))
                        .next_back()
                {
                    if id.len() > 1024 || id.chars().any(char::is_control) {
                        return Err("invalid MCP event ID".into());
                    }
                    *last_event.lock().await = Some(id.into());
                }
                let data = text
                    .lines()
                    .filter_map(|l| l.strip_prefix("data:"))
                    .map(|s| s.strip_prefix(' ').unwrap_or(s))
                    .collect::<Vec<_>>()
                    .join("\n");
                if !data.is_empty() {
                    let message: Value =
                        serde_json::from_str(&data).map_err(|_| "invalid MCP stream message")?;
                    let complete = deliver(message, sender, expected.as_ref(), negotiated).await?;
                    if complete {
                        return Ok(());
                    }
                }
            }
        }
    }
    if !sse && !bytes.is_empty() {
        let message: Value =
            serde_json::from_slice(&bytes).map_err(|_| "invalid MCP JSON response")?;
        let complete = deliver(message, sender, expected.as_ref(), negotiated).await?;
        if complete {
            return Ok(());
        }
    }
    if expected.is_some() {
        Err("MCP stream ended before response".into())
    } else {
        Ok(())
    }
}

async fn deliver(
    message: Value,
    sender: &mpsc::Sender<Value>,
    expected: Option<&Value>,
    negotiated: Option<&AsyncMutex<Option<String>>>,
) -> Result<bool, String> {
    let complete = expected.is_some_and(|id| message.get("id") == Some(id))
        && (message.get("result").is_some() || message.get("error").is_some());
    if complete
        && message.get("result").is_some()
        && let Some(negotiated) = negotiated
    {
        let version = message
            .pointer("/result/protocolVersion")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && s.len() <= 128 && s.bytes().all(|b| b.is_ascii_graphic()))
            .ok_or("invalid negotiated MCP protocol version")?;
        *negotiated.lock().await = Some(version.into());
    }
    sender.send(message).await.map_err(|_| "adapter closed")?;
    Ok(complete)
}

// Serialize native-store operations rather than cancelling spawn_blocking writes.
// Clear is ordered after any already-started write and stale generations cannot enqueue
// another one. Thus successful sign-out also means durable deletion has completed.
async fn store_worker(
    c: std::sync::Weak<Connection>,
    store: Arc<dyn TokenStore>,
    mut receiver: mpsc::UnboundedReceiver<Write>,
) {
    let mut known = BTreeSet::new();
    while let Some(command) = receiver.recv().await {
        let Some(c) = c.upgrade() else { break };
        match command {
            Write::Save {
                epoch,
                credential,
                done,
            } => {
                let result = async {
                    check(&lock(&c.session), &epoch)?;
                    use sha2::Digest;
                    let key = format!(
                        "{}/{:x}",
                        c.key,
                        sha2::Sha256::digest(
                            credential
                                .account
                                .as_deref()
                                .unwrap_or("default")
                                .as_bytes()
                        )
                    );
                    let previous = match store.get(&c.key).await {
                        Ok(previous) => previous,
                        Err(error) if store::invalid_record(&error) => {
                            tracing::warn!("Discarding damaged credentials before new sign-in");
                            store.clear(&c.key).await?;
                            None
                        }
                        Err(error) => return Err(error),
                    };
                    if let Some(previous) = previous
                        && previous.starts_with(&format!("{}/", c.key))
                        && previous != key
                    {
                        known.insert(previous.clone());
                        store.clear(&previous).await?;
                    }
                    check(&lock(&c.session), &epoch)?;
                    known.insert(key.clone());
                    let value = zeroize::Zeroizing::new(
                        serde_json::to_string(&credential).map_err(|_| "invalid credential")?,
                    );
                    store.set(&key, &value).await?;
                    check(&lock(&c.session), &epoch)?;
                    store.set(&c.key, &key).await?;
                    check(&lock(&c.session), &epoch)
                }
                .await;
                let _ = done.send(result);
            }
            Write::Clear { done } => {
                let result = async {
                    let previous = store.get(&c.key).await;
                    if let Ok(Some(key)) = &previous
                        && key.starts_with(&format!("{}/", c.key))
                    {
                        known.insert(key.clone());
                    }
                    let mut result = Ok(());
                    for key in &known {
                        result = result.and(store.clear(key).await);
                    }
                    result = result.and(store.clear(&c.key).await);
                    result?;
                    // A successful group deletion does not require decoding its old index.
                    if let Err(error) = previous
                        && !store::invalid_record(&error)
                    {
                        return Err(error);
                    }
                    known.clear();
                    Ok(())
                }
                .await;
                let _ = done.send(result);
            }
        }
    }
}

#[cfg(test)]
mod tests;
