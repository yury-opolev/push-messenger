use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use push_domain::{ConversationId, Event, SystemEvent};
use push_proto::internal::v1::{
    AccountAgent, AccountDevice, AccountUser, AccountsResponse, ArchivedSession, BootReply,
    BootRequest, ComputerChange, accounts_server::Accounts as AccountsRpc,
};
use push_worker::accounts::AccountEvent;
use tokio_util::sync::CancellationToken;
use tonic::{Request, Response, Status};

use super::*;

struct ApplicationFailures {
    api: AccountsApi<InMemoryStore, SystemClock, Arc<RecordingNotifier>>,
    fail: Arc<AtomicBool>,
    attempts: Arc<AtomicUsize>,
}

#[tonic::async_trait]
impl AccountsRpc for ApplicationFailures {
    async fn boot(&self, request: Request<BootRequest>) -> Result<Response<BootReply>, Status> {
        self.api.boot(request).await
    }

    async fn agent_enrolled(
        &self,
        request: Request<AccountAgent>,
    ) -> Result<Response<AccountsResponse>, Status> {
        self.api.agent_enrolled(request).await
    }

    async fn user_verified(
        &self,
        request: Request<AccountUser>,
    ) -> Result<Response<AccountsResponse>, Status> {
        self.api.user_verified(request).await
    }

    async fn device_registered(
        &self,
        request: Request<AccountDevice>,
    ) -> Result<Response<AccountsResponse>, Status> {
        self.api.device_registered(request).await
    }

    async fn device_revoked(
        &self,
        request: Request<AccountDevice>,
    ) -> Result<Response<AccountsResponse>, Status> {
        self.api.device_revoked(request).await
    }

    async fn computers_changed(
        &self,
        request: Request<AccountUser>,
    ) -> Result<Response<AccountsResponse>, Status> {
        self.api.computers_changed(request).await
    }

    async fn session_archived(
        &self,
        request: Request<ArchivedSession>,
    ) -> Result<Response<AccountsResponse>, Status> {
        self.api.session_archived(request).await
    }

    async fn computer_changed(
        &self,
        request: Request<ComputerChange>,
    ) -> Result<Response<AccountsResponse>, Status> {
        self.api.computer_changed(request).await
    }

    async fn password_reset(
        &self,
        request: Request<AccountUser>,
    ) -> Result<Response<AccountsResponse>, Status> {
        self.api.password_reset(request).await
    }

    async fn user_deleted(
        &self,
        request: Request<AccountUser>,
    ) -> Result<Response<AccountsResponse>, Status> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        if self.fail.load(Ordering::SeqCst) {
            return Err(Status::unavailable("fixture application failure"));
        }
        self.api.user_deleted(request).await
    }
}

struct Server {
    address: SocketAddr,
    url: String,
    shutdown: CancellationToken,
    task: Option<tokio::task::JoinHandle<Result<(), tonic::transport::Error>>>,
}

impl Server {
    async fn start(
        world: &World,
        address: SocketAddr,
        fail: Arc<AtomicBool>,
        attempts: Arc<AtomicUsize>,
    ) -> Self {
        let listener = TcpListener::bind(address).await.unwrap();
        let address = listener.local_addr().unwrap();
        let shutdown = CancellationToken::new();
        let api = ApplicationFailures {
            api: AccountsApi::new(world.service.clone()),
            fail,
            attempts,
        };
        let task = tokio::spawn(
            tonic::transport::Server::builder()
                .add_service(AccountsServer::with_interceptor(
                    api,
                    InternalToken::accounts(Some(ACCOUNTS_TOKEN.into())),
                ))
                .serve_with_incoming_shutdown(
                    TcpListenerStream::new(listener),
                    shutdown.clone().cancelled_owned(),
                ),
        );
        Self {
            address,
            url: format!("http://{address}"),
            shutdown,
            task: Some(task),
        }
    }

    async fn stop(mut self) {
        self.shutdown.cancel();
        self.task.take().unwrap().await.unwrap().unwrap();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

struct Worker {
    shutdown: CancellationToken,
    task: Option<tokio::task::JoinHandle<anyhow::Result<()>>>,
}

impl Worker {
    async fn start(world: &World, url: &str) -> Self {
        let mut config = reconciliation_config(world);
        config.message_svc_url = url.into();
        let shutdown = CancellationToken::new();
        let task = tokio::spawn(push_worker::serve(
            config,
            TcpListener::bind("127.0.0.1:0").await.unwrap(),
            TcpListener::bind("127.0.0.1:0").await.unwrap(),
            shutdown.clone(),
        ));
        Self {
            shutdown,
            task: Some(task),
        }
    }

    async fn stop(mut self) {
        self.shutdown.cancel();
        self.task.take().unwrap().await.unwrap().unwrap();
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

async fn owner(world: &World) -> UserId {
    let owner = UserId::new();
    world.service.register_user(owner).await.unwrap();
    sqlx::query(
        "INSERT INTO auth.user_account (user_id, email, handle, display_name, password_hash, email_verified_at) \
         VALUES ($1, 'owner@example.com', 'owner', 'Owner', 'h', now())",
    ).bind(owner.0).execute(&world.auth).await.unwrap();
    owner
}

async fn agent_chat(world: &World, owner: UserId, index: usize) -> (UserId, ConversationId) {
    let agent = UserId::new();
    world.service.enroll_agent(owner, agent).await.unwrap();
    let chat = world.service.open_direct(owner, agent).await.unwrap();
    sqlx::query(
        "INSERT INTO auth.user_account (user_id, handle, display_name, kind, owner_user_id, \
         email_verified_at, disabled_at) VALUES ($1, $2, 'Agent', 'agent', $3, now(), now())",
    )
    .bind(agent.0)
    .bind(format!("gone-{index}"))
    .bind(owner.0)
    .execute(&world.auth)
    .await
    .unwrap();
    (agent, chat)
}

async fn boot(url: &str, token: Option<&str>) -> Result<BootReply, Status> {
    let mut client =
        push_proto::internal::v1::accounts_client::AccountsClient::connect(url.to_owned())
            .await
            .unwrap();
    let mut request = Request::new(BootRequest {});
    if let Some(token) = token {
        request.metadata_mut().insert(
            "authorization",
            push_worker::accounts::bearer(token).unwrap(),
        );
    }
    client
        .boot(request)
        .await
        .map(|response| response.into_inner())
}

#[tokio::test]
async fn boot_identity_is_authenticated_stable_and_changes_on_service_restart() {
    let world = world().await;
    let fail = Arc::new(AtomicBool::new(false));
    let attempts = Arc::new(AtomicUsize::new(0));
    let server = Server::start(
        &world,
        "127.0.0.1:0".parse().unwrap(),
        fail.clone(),
        attempts.clone(),
    )
    .await;
    assert_eq!(
        boot(&server.url, None).await.unwrap_err().code(),
        tonic::Code::Unauthenticated
    );
    let first = boot(&server.url, Some(ACCOUNTS_TOKEN)).await.unwrap();
    assert_eq!(first.boot_id.len(), 16);
    assert_eq!(
        boot(&server.url, Some(ACCOUNTS_TOKEN)).await.unwrap(),
        first
    );
    let address = server.address;
    server.stop().await;
    let server = Server::start(&world, address, fail, attempts).await;
    assert_ne!(
        boot(&server.url, Some(ACCOUNTS_TOKEN)).await.unwrap(),
        first
    );
    server.stop().await;
}

async fn applied(world: &World, owner: UserId, chats: &[ConversationId]) -> Vec<Event> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let mut events = Vec::new();
    loop {
        let list = world
            .service
            .list_conversations_with(owner, None, true)
            .await
            .unwrap();
        events.extend(world.notifier.take());
        let hidden = list
            .iter()
            .filter(|chat| chats.contains(&chat.conversation_id))
            .filter(|chat| chat.hidden && chat.peer_deleted)
            .count();
        let frames = events
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    Event::ConversationFlags {
                        hidden: true,
                        peer_deleted: true,
                        ..
                    }
                )
            })
            .count();
        if hidden == chats.len() && frames >= chats.len() {
            return events;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "deletion repair and frames did not arrive"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn message_service_restart_wakes_a_worker_that_already_completed_its_sweep() {
    let world = world().await;
    let owner = owner(&world).await;
    let fail = Arc::new(AtomicBool::new(false));
    let attempts = Arc::new(AtomicUsize::new(0));
    let server = Server::start(
        &world,
        "127.0.0.1:0".parse().unwrap(),
        fail.clone(),
        attempts.clone(),
    )
    .await;
    let worker = Worker::start(&world, &server.url).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let (_, chat) = agent_chat(&world, owner, 0).await;
    world.notifier.take();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !world
            .service
            .list_conversations_with(owner, None, true)
            .await
            .unwrap()[0]
            .hidden
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 0);
    let address = server.address;
    server.stop().await;
    let server = Server::start(&world, address, fail, attempts).await;
    applied(&world, owner, &[chat]).await;
    worker.stop().await;
    server.stop().await;
}

#[tokio::test]
async fn reconciliation_applies_deletions_beyond_the_first_bounded_page() {
    let world = world().await;
    let owner = owner(&world).await;
    let mut chats = Vec::new();
    for index in 0..105 {
        chats.push(agent_chat(&world, owner, index).await.1);
    }
    world.notifier.take();
    let worker = Worker::start(&world, &world.message_svc).await;
    let events = applied(&world, owner, &chats).await;
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(
                event,
                Event::ConversationFlags {
                    hidden: true,
                    peer_deleted: true,
                    ..
                }
            ))
            .count(),
        chats.len()
    );
    assert!(
        world
            .service
            .list_conversations(owner, None)
            .await
            .unwrap()
            .is_empty()
    );
    worker.stop().await;
}

#[tokio::test]
async fn reconciliation_retries_an_application_failure_and_later_delivers_flags() {
    let world = world().await;
    let owner = owner(&world).await;
    let (_, chat) = agent_chat(&world, owner, 0).await;
    world.notifier.take();
    let fail = Arc::new(AtomicBool::new(true));
    let attempts = Arc::new(AtomicUsize::new(0));
    let server = Server::start(
        &world,
        "127.0.0.1:0".parse().unwrap(),
        fail.clone(),
        attempts.clone(),
    )
    .await;
    let worker = Worker::start(&world, &server.url).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while attempts.load(Ordering::SeqCst) < 2 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "no application attempt"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        !world
            .service
            .list_conversations_with(owner, None, true)
            .await
            .unwrap()[0]
            .hidden
    );
    fail.store(false, Ordering::SeqCst);
    applied(&world, owner, &[chat]).await;
    assert!(attempts.load(Ordering::SeqCst) >= 3);
    worker.stop().await;
    server.stop().await;
}

#[tokio::test]
async fn concurrent_deletion_deliveries_and_reconciliation_apply_membership_once() {
    let world = world().await;
    let owner = owner(&world).await;
    let (agent, chat) = agent_chat(&world, owner, 0).await;
    let group = world
        .service
        .create_group(owner, "History", &[agent])
        .await
        .unwrap();
    world.notifier.take();
    let worker = Worker::start(&world, &world.message_svc).await;
    let accounts = Accounts::new(&world.message_svc, ACCOUNTS_TOKEN).unwrap();
    let mut deliveries = Vec::new();
    for _ in 0..12 {
        let accounts = accounts.clone();
        deliveries.push(tokio::spawn(async move {
            accounts
                .apply(AccountEvent::UserDeleted { user: agent.0 })
                .await
        }));
    }
    for delivery in deliveries {
        assert_eq!(delivery.await.unwrap(), Outcome::Done);
    }
    let events = applied(&world, owner, &[chat]).await;
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(
                event,
                Event::ConversationFlags {
                    hidden: true,
                    peer_deleted: true,
                    ..
                }
            ))
            .count(),
        1
    );
    let history = world.service.history(owner, group, None, 20).await.unwrap();
    assert_eq!(
        history
            .entries
            .iter()
            .filter(
                |entry| SystemEvent::decode(entry.body.as_deref().unwrap_or_default())
                    == Some(SystemEvent::MemberLeft { actor: agent })
            )
            .count(),
        1
    );
    assert_eq!(history.entries.last().unwrap().seq, 2);
    world
        .service
        .unhide_conversation(owner, chat)
        .await
        .unwrap();
    assert_eq!(
        accounts
            .apply(AccountEvent::UserDeleted { user: agent.0 })
            .await,
        Outcome::Done
    );
    assert!(
        !world
            .service
            .list_conversations_with(owner, None, true)
            .await
            .unwrap()
            .iter()
            .find(|row| row.conversation_id == chat)
            .unwrap()
            .hidden
    );
    worker.stop().await;
}
