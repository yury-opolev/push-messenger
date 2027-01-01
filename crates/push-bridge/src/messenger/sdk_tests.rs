//! The real [`SdkMessenger`] against the SDK's fake auth server and agent gateway: each
//! method of the trait reaches the client. What the fake server does not serve answers an
//! error, which is as good here: the delegation ran.

use std::sync::Arc;
use std::time::Duration;

use push_sdk::testing::{AgentServer, FakeAuth};
use push_sdk::{
    ActivityState, Client, Config, ConversationId, FileSource, ImageUpload, MemorySecretStore,
    MessageId, OutgoingFile, Platform, ScanState, UserId,
};

use super::{Messenger, SdkMessenger};
use crate::test_dir::TestDir;
use crate::trail::{Trail, TrailLink};

const REPLY: &str = r#"{"tpl":"agent.reply@1","params":{"text":"hi"},"fallback":"hi"}"#;

struct Fixture {
    messenger: SdkMessenger,
    server: AgentServer,
    dir: TestDir,
    _auth: FakeAuth,
}

async fn fixture() -> Fixture {
    let auth = FakeAuth::start().await;
    let server = AgentServer::start(auth.identity.clone()).await;
    let config = Config {
        request_timeout: Duration::from_millis(300),
        attachments: true,
        files: true,
        ..Config::new(&auth.url, &server.url, ":memory:")
    };
    let (client, _events) = Client::open(config, Arc::new(MemorySecretStore::new())).unwrap();
    client
        .sign_in("agent@example.com", "password", "bridge", Platform::Desktop)
        .await
        .unwrap();
    client.connect().unwrap();
    client
        .wait_connected(Duration::from_secs(10))
        .await
        .unwrap();
    let messenger = SdkMessenger::new(client).unwrap();
    let dir = TestDir::new();
    Fixture {
        messenger,
        server,
        dir,
        _auth: auth,
    }
}

#[tokio::test]
async fn texts_cards_and_activity_reach_the_client() {
    let f = fixture().await;
    let m = &f.messenger;
    let peer = UserId::new();
    let conversation = m.direct(peer).await.unwrap();
    assert_eq!(m.me(), m.client().account().unwrap().unwrap().user_id);
    let id = m.send_rich(conversation, REPLY).unwrap();
    m.edit_rich(conversation, id, REPLY).unwrap();
    m.send_text(conversation, "plain").unwrap();
    let _ = m
        .activity(conversation, ActivityState::Working, Some("busy"))
        .await;
    assert!(m.audit(conversation).is_some());
    assert!(m.audit_status().is_none());
    assert!(m.audit(ConversationId::new()).is_none());
    assert!(m.send_rich(conversation, "not a card").is_err());
}

#[tokio::test]
async fn people_conversations_and_settings_are_read_through_the_client() {
    let f = fixture().await;
    let m = &f.messenger;
    let peer = UserId::new();
    let group = f.server.new_group(peer);
    let direct = f.server.new_direct(peer);
    let _ = m.owner().await;
    let _ = m.owner_name().await;
    let _ = m.profile().await;
    let _ = m.direct(peer).await;
    assert!(m.is_group_member(group).await.is_ok());
    assert_eq!(
        m.is_group_member(ConversationId::new()).await.ok(),
        Some(false)
    );
    assert!(m.existing_direct(peer).await.is_ok());
    assert!(m.is_direct(direct, peer).await.is_ok());
    let _ = m.texts_in(direct, (1, 5)).await;
    let _ = m.contact_state(peer).await;
    let _ = m.lookup("nobody").await;
    let _ = m.peers(vec![peer]).await;
    let _ = m.request_contact(peer).await;
    let _ = m.create_group("Friends", vec![peer]).await;
    let _ = m.add_members(group, vec![peer]).await;
    assert!(m.agent_settings().await.is_ok());
    assert!(m.outgoing_actions().await.is_ok());
}

#[tokio::test]
async fn reconnecting_asks_the_function_it_was_given() {
    let f = fixture().await;
    let error = f.messenger.reconnect().await.unwrap_err();
    assert!(error.to_string().contains("not available"), "{error}");
    let called = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = called.clone();
    let reconnect: super::Reconnect = Arc::new(move || {
        seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    });
    let messenger = f.messenger.with_reconnect(reconnect);
    assert!(messenger.reconnect().await.is_ok());
    assert_eq!(called.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
async fn attachments_and_files_reach_the_client() {
    let f = fixture().await;
    let m = &f.messenger;
    let conversation = m.direct(UserId::new()).await.unwrap();
    let (message, attachment) = (MessageId::new(), push_sdk::AttachmentId::new());
    assert!(m.download_attachment(message, attachment).await.is_err());
    assert!(
        m.save_attachment(message, attachment, f.dir.path())
            .await
            .is_err()
    );
    assert_eq!(
        m.scan_state(conversation, 1, attachment).await,
        None::<ScanState>
    );
    let image = ImageUpload {
        bytes: b"\x89PNG\r\n\x1a\nxxxxxxxxxxxx".to_vec(),
        media_type: "image/png".to_owned(),
    };
    let _ = m.send_images(conversation, vec![image], "look").await;
    let path = f.dir.path().join("a.txt");
    std::fs::write(&path, b"hello").unwrap();
    let file = OutgoingFile {
        name: "a.txt".to_owned(),
        source: FileSource::Path(path),
    };
    assert!(m.send_files(conversation, vec![file], "here").await.is_ok());
    assert_eq!(m.max_file_bytes(), None);
    let none = m.send_files(conversation, Vec::new(), "").await;
    assert!(none.is_err(), "a message needs a file");
}

/// A messenger that only does what the trait requires: the rest is the defaults'.
struct Bare(Trail, super::Outgoing);

impl TrailLink for Bare {
    fn trail(&self) -> &Trail {
        &self.0
    }
}

#[async_trait::async_trait]
impl Messenger for Bare {
    fn me(&self) -> UserId {
        UserId::new()
    }
    async fn owner(&self) -> Result<UserId, push_sdk::SdkError> {
        Ok(UserId::new())
    }
    fn outgoing(&self) -> &super::Outgoing {
        &self.1
    }
    async fn direct(&self, _: UserId) -> Result<ConversationId, push_sdk::SdkError> {
        Ok(ConversationId::new())
    }
    fn send_rich(
        &self,
        _: ConversationId,
        _: &str,
    ) -> Result<push_sdk::ClientMsgId, push_sdk::SdkError> {
        Ok(push_sdk::ClientMsgId::new())
    }
    fn edit_rich(
        &self,
        _: ConversationId,
        _: push_sdk::ClientMsgId,
        _: &str,
    ) -> Result<push_sdk::ClientMsgId, push_sdk::SdkError> {
        Ok(push_sdk::ClientMsgId::new())
    }
    fn send_text(
        &self,
        _: ConversationId,
        _: &str,
    ) -> Result<push_sdk::ClientMsgId, push_sdk::SdkError> {
        Ok(push_sdk::ClientMsgId::new())
    }
    fn mark_read(&self, _: ConversationId, _: i64) -> Result<(), push_sdk::SdkError> {
        Ok(())
    }
    async fn activity(
        &self,
        _: ConversationId,
        _: ActivityState,
        _: Option<&str>,
    ) -> Result<(), push_sdk::SdkError> {
        Ok(())
    }
    async fn is_direct(
        &self,
        _: ConversationId,
        _: UserId,
    ) -> Result<Option<bool>, push_sdk::SdkError> {
        Ok(None)
    }
    async fn texts_in(
        &self,
        _: ConversationId,
        _: super::Range,
    ) -> Result<Vec<push_sdk::Message>, push_sdk::SdkError> {
        Ok(Vec::new())
    }
}

#[tokio::test]
async fn what_a_messenger_does_not_offer_is_not_available_and_never_panics() {
    let m = Bare(Trail::new(), super::Outgoing::default());
    let (user, conversation) = (UserId::new(), ConversationId::new());
    assert!(m.profile().await.is_none() && m.owner_name().await.is_none());
    assert_eq!(
        m.contact_state(user).await.ok(),
        Some(push_sdk::ContactState::None)
    );
    assert!(m.open_direct(user).await.is_ok(), "opens as `direct` does");
    assert!(m.audit(conversation).is_none() && m.audit_status().is_none());
    assert_eq!(m.max_file_bytes(), None);
    assert_eq!(
        m.scan_state(conversation, 1, push_sdk::AttachmentId::new())
            .await,
        None
    );
    let errors = [
        m.reconnect().await.err(),
        m.lookup("a").await.err(),
        m.peers(vec![user]).await.err(),
        m.request_contact(user).await.err(),
        m.existing_direct(user).await.err(),
        m.is_group_member(conversation).await.err(),
        m.create_group("g", vec![user]).await.err(),
        m.add_members(conversation, vec![user]).await.err(),
        m.agent_settings().await.err(),
        m.outgoing_actions().await.err(),
        m.download_attachment(MessageId::new(), push_sdk::AttachmentId::new())
            .await
            .err(),
        m.send_images(conversation, Vec::new(), "").await.err(),
        m.save_attachment(
            MessageId::new(),
            push_sdk::AttachmentId::new(),
            std::path::Path::new("."),
        )
        .await
        .err(),
        m.send_files(conversation, Vec::new(), "").await.err(),
    ];
    for error in errors {
        let error = error.expect("an error").to_string();
        assert!(error.contains("not available"), "{error}");
    }
}
