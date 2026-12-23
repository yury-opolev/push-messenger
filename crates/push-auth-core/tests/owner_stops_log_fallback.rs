//! The owner's routes to stop an agent's chat when no `tracing` subscriber is set. `tracing`
//! then hands each event to the `log` crate, and builds the fields of the event for that
//! logger. The lib tests do not run that copy reliably (see
//! `operator_people_log_fallback.rs`), so this file is a test binary of its own and never
//! sets a subscriber. A real PostgreSQL is needed (Docker must be running).

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderName, Request, StatusCode};
use chrono::{DateTime, Utc};
use push_auth_core::api::{Api, router};
use push_auth_core::calls::{CallCursor, CallEntry};
use push_auth_core::limits::{Limits, MemoryCounter};
use push_auth_core::links::LinkSigner;
use push_auth_core::owners::{AgentSettings, OutgoingAction, Resolve};
use push_auth_core::password::Passwords;
use push_auth_core::tokens::AccessTokens;
use push_auth_core::turn::Turn;
use push_auth_core::{
    AgentOwnerApi, AgentStopApi, Auth, AuthError, JoinPolicy, NoCalls, NoDirectory, NoTemplates,
    Settings, Signup, Tokens, migrate_database,
};
use push_proto::internal::v1::AgentConversation;
use push_proto::v1::{AttachmentLinkReply, HistoryPage};
use sqlx::PgPool;
use testcontainers_modules::postgres::Postgres;
use testcontainers_modules::testcontainers::runners::AsyncRunner;
use testcontainers_modules::testcontainers::{ContainerAsync, ImageExt};
use tower::ServiceExt;
use tracing::log::{Level, LevelFilter, Log, Metadata, Record};
use uuid::Uuid;

/// Every record of target `security`, as `(level, text)`.
static RECORDS: Mutex<Vec<(Level, String)>> = Mutex::new(Vec::new());

struct Recorder;

impl Log for Recorder {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &Record<'_>) {
        if record.target() == "security" {
            let text = record.args().to_string();
            RECORDS.lock().unwrap().push((record.level(), text));
        }
    }

    fn flush(&self) {}
}

/// Sends every record of target `security` to [`RECORDS`], once for the whole binary.
fn install_recorder() {
    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| {
        tracing::log::set_logger(&Recorder).expect("no other logger");
        tracing::log::set_max_level(LevelFilter::Info);
    });
}

/// message-svc as far as stops go: it keeps nothing and says yes. Every other call is
/// `Unavailable`.
#[derive(Debug)]
struct Stops;

#[push_auth_core::async_trait]
impl AgentStopApi for Stops {
    async fn stop(&self, _: Uuid, _: Uuid, _: Uuid) -> Result<(), AuthError> {
        Ok(())
    }
    async fn allow(&self, _: Uuid, _: Uuid, _: Uuid) -> Result<(), AuthError> {
        Ok(())
    }
    async fn stops(&self, _: Uuid, _: Uuid) -> Result<Vec<Uuid>, AuthError> {
        Ok(vec![Uuid::nil()])
    }
}

#[push_auth_core::async_trait]
impl AgentOwnerApi for Stops {
    async fn policy(&self, _: Uuid, _: Uuid) -> Result<&'static str, AuthError> {
        Err(AuthError::Unavailable)
    }
    async fn set_policy(&self, _: Uuid, _: Uuid, _: &str) -> Result<&'static str, AuthError> {
        Err(AuthError::Unavailable)
    }
    async fn waiting(&self, _: Uuid, _: Uuid) -> Result<Vec<(Uuid, DateTime<Utc>)>, AuthError> {
        Err(AuthError::Unavailable)
    }
    async fn resolve(&self, _: Uuid, _: Uuid, _: Uuid, _: Resolve) -> Result<(), AuthError> {
        Err(AuthError::Unavailable)
    }
    async fn contacts(&self, _: Uuid, _: Uuid) -> Result<Vec<(Uuid, &'static str)>, AuthError> {
        Err(AuthError::Unavailable)
    }
    async fn remove(&self, _: Uuid, _: Uuid, _: Uuid) -> Result<(), AuthError> {
        Err(AuthError::Unavailable)
    }
    async fn conversations(&self, _: Uuid, _: Uuid) -> Result<Vec<AgentConversation>, AuthError> {
        Err(AuthError::Unavailable)
    }
    async fn history(
        &self,
        _: Uuid,
        _: Uuid,
        _: Uuid,
        _: Option<i64>,
        _: u32,
    ) -> Result<HistoryPage, AuthError> {
        Err(AuthError::Unavailable)
    }
    async fn attachment_link(
        &self,
        _: Uuid,
        _: Uuid,
        _: Uuid,
        _: Uuid,
        _: Uuid,
    ) -> Result<AttachmentLinkReply, AuthError> {
        Err(AuthError::Unavailable)
    }
    async fn calls(
        &self,
        _: Uuid,
        _: Uuid,
        _: Option<CallCursor>,
        _: u32,
    ) -> Result<Vec<CallEntry>, AuthError> {
        Err(AuthError::Unavailable)
    }
    async fn settings(&self, _: Uuid, _: Uuid) -> Result<AgentSettings, AuthError> {
        Err(AuthError::Unavailable)
    }
    async fn set_outgoing(
        &self,
        _: Uuid,
        _: Uuid,
        _: [Option<&'static str>; 4],
    ) -> Result<AgentSettings, AuthError> {
        Err(AuthError::Unavailable)
    }
    async fn set_inbound(
        &self,
        _: Uuid,
        _: Uuid,
        _: push_auth_core::owners::Inbound,
        _: &'static str,
    ) -> Result<AgentSettings, AuthError> {
        Err(AuthError::Unavailable)
    }
    async fn outgoing(&self, _: Uuid, _: Uuid) -> Result<Vec<OutgoingAction>, AuthError> {
        Err(AuthError::Unavailable)
    }
    async fn resolve_outgoing(
        &self,
        _: Uuid,
        _: Uuid,
        _: Uuid,
        _: bool,
    ) -> Result<OutgoingAction, AuthError> {
        Err(AuthError::Unavailable)
    }
}

/// The database, the public router with [`Stops`] as message-svc, the owner's session and
/// an agent of theirs.
struct World {
    _container: ContainerAsync<Postgres>,
    router: Router,
    owner: Tokens,
    agent: Uuid,
}

async fn world() -> World {
    let container = Postgres::default()
        .with_tag("17-alpine")
        .start()
        .await
        .expect("start a Postgres container (is Docker running?)");
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    migrate_database(&url).await.expect("migrate");
    let pool = PgPool::connect(&url).await.expect("connect");
    let settings = Settings {
        public_url: "https://api.example.com/".to_owned(),
        passwords: Passwords::new(64, 1, 1).unwrap(),
        links: LinkSigner::new(vec![3; 32]).unwrap(),
        tokens: AccessTokens::from_seed(&[5; 32], "wss://api.example.com/v1/socket").unwrap(),
        hash_concurrency: 4,
        hash_queue: 64,
        hash_wait: Duration::from_secs(5),
    };
    let auth = Auth::new(pool.clone(), settings).with_join_policy(JoinPolicy::Open);
    let owner = owner_session(&auth, &pool).await;
    let agent = insert_agent(&pool, owner.user_id).await;
    let router = router(Api {
        auth,
        limits: Limits::new(Arc::new(MemoryCounter::default())),
        client_ip_header: Some(HeaderName::from_static("x-real-ip")),
        directory: Arc::new(NoDirectory),
        templates: Arc::new(NoTemplates),
        call_history: Arc::new(NoCalls),
        agent_owners: Arc::new(Stops),
        push_subscriptions: Arc::new(push_auth_core::NoPushSubscriptions),
        turn: Arc::new(Turn::disabled()),
    });
    World {
        _container: container,
        router,
        owner,
        agent,
    }
}

/// A person with a verified password account and a device.
async fn owner_session(auth: &Auth, pool: &PgPool) -> Tokens {
    let email = "owner@example.com";
    let signup = Signup {
        email: email.to_owned(),
        password: "correct horse".to_owned(),
        handle: "owner".to_owned(),
        display_name: "Owner".to_owned(),
    };
    auth.signup(signup).await.unwrap();
    let link: String = sqlx::query_scalar(
        "SELECT payload->'params'->>'link' FROM auth.outbox WHERE kind = 'email.send' \
         AND payload->>'to' = $1",
    )
    .bind(email)
    .fetch_one(pool)
    .await
    .unwrap();
    auth.verify_email(link.split_once("?token=").unwrap().1)
        .await
        .unwrap();
    let registration = auth.login(email, "correct horse").await.unwrap().token;
    auth.register_device(&registration, Uuid::now_v7(), "Phone", "ios")
        .await
        .unwrap()
}

/// An enrolled agent of `owner`.
async fn insert_agent(pool: &PgPool, owner: Uuid) -> Uuid {
    let agent = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO auth.user_account \
         (user_id, handle, display_name, kind, owner_user_id, email_verified_at) \
         VALUES ($1, 'stopped_agent', 'Agent', 'agent', $2, now())",
    )
    .bind(agent)
    .bind(owner)
    .execute(pool)
    .await
    .unwrap();
    agent
}

/// One call as the owner, from the client IP 10.0.0.9.
async fn send(world: &World, method: &str, path: &str) -> StatusCode {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(
            "authorization",
            format!("Bearer {}", world.owner.access_token),
        )
        .header("x-real-ip", "10.0.0.9")
        .body(Body::empty())
        .unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([10, 0, 0, 9], 40000))));
    world
        .router
        .clone()
        .oneshot(request)
        .await
        .unwrap()
        .status()
}

/// The one record that names `event` and `who`.
fn only_record(event: &str, who: &str) -> (Level, String) {
    let records = RECORDS.lock().unwrap();
    let found: Vec<&(Level, String)> = records
        .iter()
        .filter(|(_, text)| text.contains(event) && text.contains(who))
        .collect();
    assert_eq!(found.len(), 1, "{event} of {who} in {records:?}");
    found[0].clone()
}

fn assert_record(event: &str, who: &str, fields: &[&str]) {
    let (level, text) = only_record(event, who);
    assert_eq!(level, Level::Info, "{text}");
    for field in fields {
        assert!(text.contains(field), "{field} is not in {text}");
    }
}

#[tokio::test]
async fn the_stop_routes_log_to_the_log_crate_without_a_subscriber() {
    install_recorder();
    let world = world().await;
    let (owner, agent, peer) = (world.owner.user_id, world.agent, Uuid::now_v7());
    let base = format!("/v1/agents/{agent}/stops");
    let who = format!("peer_id={peer}");
    let common = [
        format!("user_id={owner}"),
        format!("agent_id={agent}"),
        "ip=10.0.0.9".to_owned(),
    ];

    assert_eq!(send(&world, "GET", &base).await, StatusCode::OK);
    let listed = [
        common[0].as_str(),
        common[1].as_str(),
        "count=1",
        "status=200",
    ];
    assert_record("agent.stops.listed", &common[1], &listed);

    let path = format!("{base}/{peer}");
    assert_eq!(send(&world, "PUT", &path).await, StatusCode::NO_CONTENT);
    let stopped = [
        common[0].as_str(),
        common[1].as_str(),
        common[2].as_str(),
        "status=204",
    ];
    assert_record("agent.chat.stopped", &who, &stopped);

    assert_eq!(send(&world, "DELETE", &path).await, StatusCode::NO_CONTENT);
    let allowed = [
        common[0].as_str(),
        common[1].as_str(),
        common[2].as_str(),
        "status=204",
    ];
    assert_record("agent.chat.allowed", &who, &allowed);

    let stranger = format!("/v1/agents/{}/stops", Uuid::now_v7());
    assert_eq!(send(&world, "GET", &stranger).await, StatusCode::NOT_FOUND);
    let (level, text) = only_record("agent.owner.refused", "status=404");
    assert_eq!(level, Level::Warn, "{text}");
    assert!(!format!("{:?}", RECORDS.lock().unwrap()).contains(&world.owner.access_token));
}
