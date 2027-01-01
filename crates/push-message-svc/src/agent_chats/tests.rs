use std::sync::{Arc, Mutex};

use push_domain::{
    AgentChatLimits, AgentPolicy, ClientMsgId, ContentType, DeviceId, InMemoryStore, NoopNotifier,
    OutgoingPolicy, OutgoingPolicyChange, SystemClock, UserId,
};
use push_proto::v1::{ErrorCode, SetReaction, request};
use push_proto::{error_from_status, id_bytes};
use tonic::Code;

use super::*;

type Service = Messaging<InMemoryStore, SystemClock, NoopNotifier>;

/// The log lines of one test.
#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Lines {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

async fn user(service: &Service) -> (UserId, DeviceId) {
    let (user, device) = (UserId::new(), DeviceId::new());
    service.register_user(user).await.unwrap();
    service.register_device(device, user).await.unwrap();
    (user, device)
}

/// An agent of `owner` that starts chats, and that other agents of `owner` may write to.
async fn agent(service: &Service, owner: UserId) -> (UserId, DeviceId) {
    let agent = user(service).await;
    service.enroll_agent(owner, agent.0).await.unwrap();
    let free = OutgoingPolicyChange {
        requests: Some(OutgoingPolicy::Allowed),
        chats: Some(OutgoingPolicy::Allowed),
        ..OutgoingPolicyChange::default()
    };
    service
        .set_outgoing_policy(owner, agent.0, free)
        .await
        .unwrap();
    service
        .set_agent_policy(owner, agent.0, AgentPolicy::AutoOwn)
        .await
        .unwrap();
    agent
}

fn counted() -> u64 {
    let text = render_metrics();
    let line = text.lines().last().unwrap();
    let (name, count) = line.split_once(' ').unwrap();
    assert_eq!(name, "push_agent_chat_limited_total");
    count.parse().unwrap()
}

/// A chat of two agents, and the messages of one of them.
async fn agents_chat(service: &Service) -> (ConversationId, impl Fn() -> SendMessage + use<>) {
    let (owner, _) = user(service).await;
    let one = agent(service, owner).await;
    let two = agent(service, owner).await;
    chat_of(service, one, two.0).await
}

async fn chat_of(
    service: &Service,
    (one, device): (UserId, DeviceId),
    two: UserId,
) -> (ConversationId, impl Fn() -> SendMessage + use<>) {
    service.contact_request(one, two).await.unwrap();
    let conversation = service.open_direct(one, two).await.unwrap();
    let message = move || SendMessage {
        sender: one,
        device,
        conversation,
        client_msg_id: ClientMsgId::new(),
        content_type: ContentType::Text,
        body: b"the secret plan".to_vec(),
        client_ts: None,
        attachments: Vec::new(),
        files_allowed: false,
        correlation: None,
        approvals_off: None,
    };
    (conversation, message)
}

/// `service` has a limit of one message in 5 minutes between agents.
pub(crate) async fn takes_one_message_in_5_minutes(service: &Service) {
    let (_, message) = agents_chat(service).await;
    service.send_message(message()).await.unwrap();
    let refused = service.send_message(message()).await;
    assert!(
        matches!(
            refused,
            Err(push_domain::DomainError::AgentChatLimited { .. })
        ),
        "{refused:?}"
    );
}

/// The same service has other limits for the sessions of one owner.
pub(crate) async fn takes_more_between_sessions(service: &Service) {
    let (owner, _) = user(service).await;
    let (one, two) = (user(service).await, user(service).await);
    for session in [one.0, two.0] {
        let computer = push_domain::ComputerId::new();
        let enrolled = service.enroll_session_agent(owner, session, computer);
        enrolled.await.unwrap();
    }
    let (_, message) = chat_of(service, one, two.0).await;
    for _ in 0..3 {
        service.send_message(message()).await.unwrap();
    }
}

#[tokio::test]
async fn a_refusal_is_final_counted_and_logged_without_the_content() {
    let service = Messaging::new(InMemoryStore::default(), SystemClock, NoopNotifier)
        .with_agent_chat_limits(AgentChatLimits {
            per_5_minutes: 1,
            per_hour: 0,
        });
    let (conversation, message) = agents_chat(&service).await;

    let lines = Lines::default();
    let writer = lines.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    // See `calls::ending`: a second subscriber keeps tracing from asking another thread only.
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    let _guard = tracing::subscriber::set_default(subscriber);
    tracing::callsite::rebuild_interest_cache();

    let before = counted();
    let sent = send(&service, message()).await.unwrap();
    assert_eq!(counted(), before);
    let status = send(&service, message()).await.unwrap_err();

    assert_eq!(status.code(), Code::ResourceExhausted);
    let error = error_from_status(&status);
    assert_eq!(
        (error.code(), error.retryable),
        (ErrorCode::RateLimited, false)
    );
    assert!(matches!(error.retry_after_s, Some(299..=300)), "{error:?}");
    assert_eq!(counted(), before + 1);
    let log = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
    assert_eq!(log.matches("agent.chat.limited").count(), 1, "{log}");
    assert!(log.contains(&conversation.0.to_string()), "{log}");
    assert!(!log.contains("secret"), "{log}");

    let react = |emoji: &str| {
        let set = SetReaction {
            change_id: id_bytes(ClientMsgId::new().0),
            conversation_id: id_bytes(conversation.0),
            message_id: id_bytes(sent.message_id.0),
            emoji: emoji.to_owned(),
        };
        let body = request::Body::SetReaction(set);
        crate::reactions::request(&service, message().sender, body)
    };
    react("\u{1f44d}").await.unwrap();
    assert_eq!(counted(), before + 1);
    let status = react("").await.unwrap_err();
    assert_eq!(status.code(), Code::ResourceExhausted);
    assert_eq!(counted(), before + 2);
    let log = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
    assert_eq!(log.matches("agent.chat.limited").count(), 2, "{log}");
}
