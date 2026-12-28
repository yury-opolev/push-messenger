//! The admin history routes (spec 2026-12-18 invitations and admins, 7.6) over a stub of
//! message-svc's `AgentOwners` API that records the owner and the agent of each call: an
//! admin reads any agent's history with the agent's real owner, read only and audited.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use push_proto::id_bytes;
use push_proto::internal::v1 as internal;
use push_proto::v1::{Attachment, ContentType, ConversationKind, Deliver, EntryKind, HistoryPage};
use serde_json::{Value, json};
use uuid::Uuid;

use super::admin_routes::{admin, insert_agent, raw};
use super::agents::{call, setup};
use super::{capture_logs, captured_logs, security_events};
use crate::AuthError;
use crate::api::{Api, router};
use crate::calls::{CallCursor, CallEntry};
use crate::limits::{Limits, MemoryCounter};
use crate::owners::{AgentOwnerApi, AgentSettings, OutgoingAction, Resolve};
use crate::service::Auth;
use crate::stops::AgentStopApi;

/// Records `(call, owner, agent)` for every call; answers the same data to everyone.
#[derive(Debug)]
struct Recording {
    calls: Mutex<Vec<String>>,
    conversation: Uuid,
    message: Uuid,
    /// A conversation message-svc does not know.
    missing: Uuid,
    /// Makes the call history fail as an upstream outage would.
    is_broken: AtomicBool,
    /// Makes every list come back empty.
    is_empty: AtomicBool,
}

impl Recording {
    fn is_empty(&self) -> bool {
        self.is_empty.load(Ordering::SeqCst)
    }

    fn record(&self, call: String, owner: Uuid, agent: Uuid) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("{call} {owner} {agent}"));
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl AgentStopApi for Recording {}

#[async_trait::async_trait]
impl AgentOwnerApi for Recording {
    async fn policy(&self, owner: Uuid, agent: Uuid) -> Result<&'static str, AuthError> {
        self.record("policy".into(), owner, agent);
        Err(AuthError::NotFound)
    }
    async fn set_policy(
        &self,
        owner: Uuid,
        agent: Uuid,
        _: &str,
    ) -> Result<&'static str, AuthError> {
        self.record("set_policy".into(), owner, agent);
        Err(AuthError::NotFound)
    }
    async fn waiting(
        &self,
        owner: Uuid,
        agent: Uuid,
    ) -> Result<Vec<(Uuid, DateTime<Utc>)>, AuthError> {
        self.record("waiting".into(), owner, agent);
        Err(AuthError::NotFound)
    }
    async fn resolve(
        &self,
        owner: Uuid,
        agent: Uuid,
        _: Uuid,
        _: Resolve,
    ) -> Result<(), AuthError> {
        self.record("resolve".into(), owner, agent);
        Err(AuthError::NotFound)
    }
    async fn contacts(
        &self,
        owner: Uuid,
        agent: Uuid,
    ) -> Result<Vec<(Uuid, &'static str)>, AuthError> {
        self.record("contacts".into(), owner, agent);
        Err(AuthError::NotFound)
    }
    async fn remove(&self, owner: Uuid, agent: Uuid, _: Uuid) -> Result<(), AuthError> {
        self.record("remove".into(), owner, agent);
        Err(AuthError::NotFound)
    }
    async fn conversations(
        &self,
        owner: Uuid,
        agent: Uuid,
    ) -> Result<Vec<internal::AgentConversation>, AuthError> {
        self.record("conversations".into(), owner, agent);
        if self.is_empty() {
            return Ok(Vec::new());
        }
        Ok(vec![internal::AgentConversation {
            conversation_id: id_bytes(self.conversation),
            kind: ConversationKind::Group.into(),
            title: Some("Plans".into()),
            member_count: 3,
            last_activity_at: 1_790_000_000_000_000,
            message_count: 2,
            started_by_agent: true,
            ..internal::AgentConversation::default()
        }])
    }
    async fn history(
        &self,
        owner: Uuid,
        agent: Uuid,
        conversation: Uuid,
        _: Option<i64>,
        _: u32,
    ) -> Result<HistoryPage, AuthError> {
        self.record(format!("history {conversation}"), owner, agent);
        if conversation == self.missing {
            return Err(AuthError::NotFound);
        }
        if self.is_empty() {
            return Ok(HistoryPage::default());
        }
        Ok(HistoryPage {
            reaction_rev: None,
            entries: vec![Deliver {
                conversation_id: id_bytes(conversation),
                seq: 3,
                message_id: id_bytes(self.message),
                client_msg_id: id_bytes(Uuid::nil()),
                kind: EntryKind::Message.into(),
                sender_id: id_bytes(agent),
                content_type: ContentType::Text.into(),
                body: Some(b"hidden words".to_vec()),
                server_ts: 1_790_000_000_000_000,
                attachments: vec![Attachment {
                    attachment_id: id_bytes(self.message),
                    ..Attachment::default()
                }],
                ..Deliver::default()
            }],
            has_more: false,
        })
    }
    async fn attachment_link(
        &self,
        owner: Uuid,
        agent: Uuid,
        conversation: Uuid,
        message: Uuid,
        attachment: Uuid,
    ) -> Result<push_proto::v1::AttachmentLinkReply, AuthError> {
        let call = format!("attachment_link {conversation} {message} {attachment}");
        self.record(call, owner, agent);
        Ok(push_proto::v1::AttachmentLinkReply {
            url: "/v1/attachments/signed".into(),
            expires_at: 1_790_000_000_000_000,
            ..Default::default()
        })
    }
    async fn calls(
        &self,
        owner: Uuid,
        agent: Uuid,
        _: Option<CallCursor>,
        _: u32,
    ) -> Result<Vec<CallEntry>, AuthError> {
        self.record("calls".into(), owner, agent);
        if self.is_broken.load(Ordering::SeqCst) {
            return Err(AuthError::Unavailable);
        }
        if self.is_empty() {
            return Ok(Vec::new());
        }
        Ok(vec![CallEntry {
            call_id: self.conversation,
            peer_user_id: agent,
            direction: "out",
            started_at: DateTime::from_timestamp(1_790_000_000, 0).unwrap(),
            answered_at: None,
            ended_at: DateTime::from_timestamp(1_790_000_030, 0).unwrap(),
            duration_s: 0,
            outcome: "missed",
            started_by_agent: true,
            media: "audio",
            cursor: CallCursor {
                ended_at: 1_790_000_030_000_000,
                call_id: self.conversation,
            },
        }])
    }
    async fn settings(&self, owner: Uuid, agent: Uuid) -> Result<AgentSettings, AuthError> {
        self.record("settings".into(), owner, agent);
        Err(AuthError::NotFound)
    }
    async fn set_outgoing(
        &self,
        owner: Uuid,
        agent: Uuid,
        _: [Option<&'static str>; 4],
    ) -> Result<AgentSettings, AuthError> {
        self.record("set_outgoing".into(), owner, agent);
        Err(AuthError::NotFound)
    }
    async fn set_inbound(
        &self,
        owner: Uuid,
        agent: Uuid,
        _: crate::owners::Inbound,
        _: &'static str,
    ) -> Result<AgentSettings, AuthError> {
        self.record("set_inbound".into(), owner, agent);
        Err(AuthError::NotFound)
    }
    async fn outgoing(&self, owner: Uuid, agent: Uuid) -> Result<Vec<OutgoingAction>, AuthError> {
        self.record("outgoing".into(), owner, agent);
        Err(AuthError::NotFound)
    }
    async fn resolve_outgoing(
        &self,
        owner: Uuid,
        agent: Uuid,
        _: Uuid,
        _: bool,
    ) -> Result<OutgoingAction, AuthError> {
        self.record("resolve_outgoing".into(), owner, agent);
        Err(AuthError::NotFound)
    }
}

/// message-svc's answer: the agent sees everyone.
#[derive(Debug)]
struct Everyone;

#[async_trait::async_trait]
impl crate::Directory for Everyone {
    async fn visible_users(&self, _: Uuid, candidates: &[Uuid]) -> Result<Vec<Uuid>, AuthError> {
        Ok(candidates.to_vec())
    }
}

fn router_over(auth: &Auth, stub: &Arc<Recording>) -> Router {
    router(Api {
        auth: auth.clone(),
        limits: Limits::new(Arc::new(MemoryCounter::default())),
        client_ip_header: None,
        directory: Arc::new(Everyone),
        templates: Arc::new(crate::templates::NoTemplates),
        call_history: Arc::new(crate::calls::NoCalls),
        agent_owners: Arc::clone(stub) as Arc<dyn AgentOwnerApi>,
        push_subscriptions: Arc::new(crate::NoPushSubscriptions),
        turn: Arc::new(crate::turn::Turn::disabled()),
    })
}

fn recording() -> Arc<Recording> {
    Arc::new(Recording {
        calls: Mutex::default(),
        conversation: Uuid::now_v7(),
        message: Uuid::now_v7(),
        missing: Uuid::now_v7(),
        is_broken: AtomicBool::new(false),
        is_empty: AtomicBool::new(false),
    })
}

/// The four read routes under `prefix` (`/v1/agents/{id}` or `/v1/admin/agents/{id}`).
fn read_routes(prefix: &str, stub: &Recording) -> [String; 4] {
    let chat = stub.conversation;
    let message = stub.message;
    [
        format!("{prefix}/conversations"),
        format!("{prefix}/conversations/{chat}/messages?limit=5"),
        format!("{prefix}/conversations/{chat}/messages/{message}/attachments/{message}/link"),
        format!("{prefix}/calls?limit=5"),
    ]
}

#[tokio::test]
async fn an_admin_reads_another_owners_agent_with_the_real_owner() {
    let (world, auth, _, owner) = setup().await;
    let person = admin(&auth).await;
    let agent = insert_agent(&world.pool, owner.user_id, "viewed_agent", true, false).await;
    let stub = recording();
    let api = router_over(&auth, &stub);
    let owner_routes = read_routes(&format!("/v1/agents/{agent}"), &stub);
    let admin_routes = read_routes(&format!("/v1/admin/agents/{agent}"), &stub);

    for (own, admins) in owner_routes.iter().zip(&admin_routes) {
        let (status, expected) = call(&api, "GET", own, &owner.access_token, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{own}: {expected}");
        let (status, answer) = call(&api, "GET", admins, &person.access_token, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{admins}: {answer}");
        assert_eq!(answer, expected, "{admins}");
    }

    let calls = stub.calls();
    assert_eq!(calls.len(), 8);
    for (index, recorded) in calls.iter().enumerate() {
        assert!(
            recorded.ends_with(&format!("{} {agent}", owner.user_id)),
            "{recorded}"
        );
        assert!(
            !recorded.contains(&person.user_id.to_string()),
            "{recorded}"
        );
        if index % 2 == 1 {
            assert_eq!(recorded, &calls[index - 1], "the same call as the owner's");
        }
    }
}

#[tokio::test]
async fn a_pending_deleted_or_unknown_agent_is_404_and_message_svc_is_never_asked() {
    let (world, auth, _, owner) = setup().await;
    let person = admin(&auth).await;
    let pending = insert_agent(&world.pool, owner.user_id, "pending_one", false, false).await;
    let deleted = insert_agent(&world.pool, owner.user_id, "deleted_one", true, true).await;
    let stub = recording();
    let api = router_over(&auth, &stub);
    let not_agents = [
        pending.to_string(),
        deleted.to_string(),
        Uuid::now_v7().to_string(),
        owner.user_id.to_string(),
        "not-a-uuid".to_owned(),
    ];
    for agent in not_agents {
        for path in read_routes(&format!("/v1/admin/agents/{agent}"), &stub) {
            let (status, error) = call(&api, "GET", &path, &person.access_token, json!({})).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {error}");
            assert_eq!(error["error"]["code"], "not_found", "{path}");
        }
    }
    assert_eq!(stub.calls(), Vec::<String>::new());
}

#[tokio::test]
async fn the_audit_line_has_the_admin_the_agent_and_the_owner() {
    capture_logs();
    let (world, auth, _, owner) = setup().await;
    let person = admin(&auth).await;
    let agent = insert_agent(&world.pool, owner.user_id, "audited_agent", true, false).await;
    let stub = recording();
    let api = router_over(&auth, &stub);
    for path in read_routes(&format!("/v1/admin/agents/{agent}"), &stub) {
        let (status, _) = call(&api, "GET", &path, &person.access_token, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{path}");
    }
    let events: Vec<Value> = security_events()
        .into_iter()
        .filter(|event| event["agent_id"] == agent.to_string())
        .collect();
    let named = |name: &str| {
        let found: Vec<&Value> = events
            .iter()
            .filter(|event| event["event"] == name)
            .collect();
        assert_eq!(found.len(), 1, "{name} in {events:?}");
        found[0].clone()
    };
    for name in [
        "admin.view.conversations",
        "admin.view.history",
        "admin.view.attachment_link",
        "admin.view.calls",
    ] {
        let line = named(name);
        assert_eq!(line["user_id"], person.user_id.to_string(), "{name}");
        assert_eq!(line["owner_id"], owner.user_id.to_string(), "{name}");
    }
    let history = named("admin.view.history");
    assert_eq!(history["conversation_id"], stub.conversation.to_string());
    assert_eq!(history["count"], 1);
    assert_eq!(named("admin.view.conversations")["count"], 1);
    assert_eq!(named("admin.view.calls")["count"], 1);
    assert_eq!(
        named("admin.view.attachment_link")["conversation_id"],
        stub.conversation.to_string()
    );
    // The history just read holds these words, so their absence means something here.
    assert!(!captured_logs().contains("hidden words"));
}

#[tokio::test]
async fn there_is_no_admin_write_path() {
    let (world, auth, _, owner) = setup().await;
    let person = admin(&auth).await;
    let agent = insert_agent(&world.pool, owner.user_id, "read_only", true, false).await;
    let stub = recording();
    let api = router_over(&auth, &stub);
    let base = format!("/v1/admin/agents/{agent}");
    let other = Uuid::now_v7();
    for (method, path) in [
        ("PUT", format!("{base}/policy")),
        ("GET", format!("{base}/policy")),
        ("POST", format!("{base}/requests/{other}/approve")),
        ("GET", format!("{base}/outgoing")),
        ("POST", format!("{base}/outgoing/{other}/approve")),
        ("DELETE", format!("{base}/contacts/{other}")),
        ("POST", format!("{base}/conversations")),
        ("PUT", format!("{base}/calls")),
        // The agent itself may be deleted (see `admin_delete_agent`), never changed.
        ("PATCH", base.clone()),
    ] {
        let (status, _) = raw(&api, method, &path, &person.access_token, "{}").await;
        assert!(
            status == StatusCode::NOT_FOUND || status == StatusCode::METHOD_NOT_ALLOWED,
            "{method} {path}: {status}"
        );
    }
    assert_eq!(stub.calls(), Vec::<String>::new());
}

/// The security lines of `event`, with `status`, of `user`.
fn lines(event: &str, status: u16, user: Uuid) -> Vec<Value> {
    security_events()
        .into_iter()
        .filter(|line| {
            line["event"] == event
                && line["status"] == status
                && line["user_id"] == user.to_string()
        })
        .collect()
}

#[tokio::test]
async fn a_failed_view_of_an_admin_leaves_its_own_audit_line() {
    capture_logs();
    let (world, auth, _, owner) = setup().await;
    let person = admin(&auth).await;
    let agent = insert_agent(&world.pool, owner.user_id, "probed_agent", true, false).await;
    let unknown = Uuid::now_v7();
    let stub = recording();
    let api = router_over(&auth, &stub);
    let token = person.access_token.as_str();
    let admin_path = |agent: Uuid, tail: &str| format!("/v1/admin/agents/{agent}/{tail}");
    let ghost = stub.missing;

    let unknown_agent = admin_path(unknown, "conversations");
    let (status, _) = raw(&api, "GET", &unknown_agent, token, "").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let unknown_chat = admin_path(agent, &format!("conversations/{ghost}/messages"));
    let (status, _) = raw(&api, "GET", &unknown_chat, token, "").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = raw(&api, "GET", &admin_path(agent, "calls?limit=0"), token, "").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = raw(&api, "GET", &admin_path(agent, "calls?limit=5"), token, "").await;
    assert_eq!(status, StatusCode::OK);
    stub.is_broken.store(true, Ordering::SeqCst);
    let (status, _) = raw(&api, "GET", &admin_path(agent, "calls?limit=5"), token, "").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);

    let owner = owner.user_id;
    let cases = [
        ("admin.view.conversations", 404, "not_found", unknown, None),
        ("admin.view.history", 404, "not_found", agent, Some(owner)),
        ("admin.view.calls", 400, "invalid", agent, Some(owner)),
        ("admin.view.calls", 503, "unavailable", agent, Some(owner)),
    ];
    for (event, status, code, tried, real_owner) in cases {
        let found = lines(event, status, person.user_id);
        assert_eq!(found.len(), 1, "{event} {status}: {found:?}");
        assert_eq!(found[0]["user_id"], person.user_id.to_string());
        assert_eq!(found[0]["code"], code, "{event} {status}");
        assert_eq!(found[0]["agent_id"], tried.to_string());
        assert_eq!(
            found[0]["owner_id"],
            real_owner.map_or(Value::Null, |owner| json!(owner.to_string())),
            "{event} {status}"
        );
    }
    assert_eq!(lines("admin.view.calls", 200, person.user_id).len(), 1);
    let refused = security_events()
        .into_iter()
        .filter(|line| line["event"] == "admin.refused")
        .filter(|line| line["user_id"] == person.user_id.to_string())
        .count();
    assert_eq!(refused, 0, "an admitted admin is no refusal");
}

#[tokio::test]
async fn the_agent_of_a_disabled_owner_stays_readable() {
    let (world, auth, _, owner) = setup().await;
    let person = admin(&auth).await;
    let agent = insert_agent(&world.pool, owner.user_id, "orphaned", true, false).await;
    world.disable_by_sql(owner.user_id).await;
    let stub = recording();
    let api = router_over(&auth, &stub);
    for path in read_routes(&format!("/v1/admin/agents/{agent}"), &stub) {
        let (status, answer) = call(&api, "GET", &path, &person.access_token, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{path}: {answer}");
    }
    let calls = stub.calls();
    assert_eq!(calls.len(), 4);
    for recorded in calls {
        assert!(
            recorded.ends_with(&format!("{} {agent}", owner.user_id)),
            "{recorded}"
        );
    }
}

#[tokio::test]
async fn a_zero_limit_is_404_for_a_non_admin_and_400_for_an_admin() {
    let (world, auth, _, owner) = setup().await;
    let person = admin(&auth).await;
    let agent = insert_agent(&world.pool, owner.user_id, "limited", true, false).await;
    let stub = recording();
    let api = router_over(&auth, &stub);
    let chat = stub.conversation;
    let base = format!("/v1/admin/agents/{agent}");
    let missing = raw(&api, "GET", "/v1/nothing", &owner.access_token, "").await;
    for path in [
        format!("{base}/conversations/{chat}/messages?limit=0"),
        format!("{base}/calls?limit=0"),
    ] {
        assert_eq!(
            raw(&api, "GET", &path, &owner.access_token, "").await,
            missing
        );
        let (status, error) = call(&api, "GET", &path, &person.access_token, json!({})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {error}");
        assert_eq!(error["error"]["code"], "invalid", "{path}");
    }
    assert_eq!(stub.calls(), Vec::<String>::new());
}

#[tokio::test]
async fn an_empty_view_logs_a_count_of_zero() {
    capture_logs();
    let (world, auth, _, owner) = setup().await;
    let person = admin(&auth).await;
    let agent = insert_agent(&world.pool, owner.user_id, "quiet_agent", true, false).await;
    let stub = recording();
    stub.is_empty.store(true, Ordering::SeqCst);
    let api = router_over(&auth, &stub);
    let routes = read_routes(&format!("/v1/admin/agents/{agent}"), &stub);
    for path in [&routes[0], &routes[1], &routes[3]] {
        let (status, _) = call(&api, "GET", path, &person.access_token, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{path}");
    }
    for event in [
        "admin.view.conversations",
        "admin.view.history",
        "admin.view.calls",
    ] {
        let found = lines(event, 200, person.user_id);
        assert_eq!(found.len(), 1, "{event}");
        assert_eq!(found[0]["count"], 0, "{event}");
    }
}
