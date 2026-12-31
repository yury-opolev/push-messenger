//! The relay end to end (Docker must be running): auth-svc's outbox in its own database,
//! drained by the worker's role into the worker's queue, and applied in an in-process
//! message-svc through its `Accounts` API.

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use push_auth_core::outbox::{ComputerChange, ConnectedBy, EndedBy, Event};
use push_domain::{DomainError, InMemoryStore, Messaging, RecordingNotifier, SystemClock, UserId};
use push_email::{LogSender, Templates};
use push_message_svc::{AccountsApi, InternalToken, MessagingApi};
use push_proto::id_bytes;
use push_proto::internal::v1::IdentifyRequest;
use push_proto::internal::v1::accounts_server::AccountsServer;
use push_proto::internal::v1::messaging_client::MessagingClient;
use push_proto::internal::v1::messaging_server::MessagingServer;
use push_worker::accounts::Accounts;
use push_worker::email::Mailer;
use push_worker::jobs::Jobs;
use push_worker::queue::{Job, Outcome, Queue};
use push_worker::relay::OutboxRelay;
use serde_json::json;
use sqlx::PgPool;
use testcontainers_modules::postgres::Postgres;
use testcontainers_modules::testcontainers::runners::AsyncRunner;
use testcontainers_modules::testcontainers::{ContainerAsync, ImageExt};
use tokio::net::TcpListener;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::transport::Channel;
use uuid::Uuid;

/// The shared token message-svc requires for its `Accounts` API.
const ACCOUNTS_TOKEN: &str = "accounts-token-for-the-relay-tests";

#[path = "relay/reconciliation.rs"]
mod reconciliation;

struct World {
    _container: ContainerAsync<Postgres>,
    /// auth-svc's database as its owner, to write events.
    auth: PgPool,
    source: PgPool,
    queue: Queue,
    relay: OutboxRelay,
    mailer: Mailer,
    jobs: Jobs,
    message_svc: String,
    messaging: MessagingClient<Channel>,
    service: Arc<Messaging<InMemoryStore, SystemClock, Arc<RecordingNotifier>>>,
    notifier: Arc<RecordingNotifier>,
    worker_url: String,
    source_url: String,
    store: InMemoryStore,
}

/// Postgres with auth-svc's database (migrated, the worker's role granted its access) and
/// the worker's (owned by the worker's role, migrated), and message-svc in this process.
async fn world() -> World {
    let container = Postgres::default()
        .with_tag("17-alpine")
        .start()
        .await
        .expect("start a Postgres container (is Docker running?)");
    eprintln!("relay fixture container: {}", container.id());
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let server = format!("127.0.0.1:{port}");
    let admin = PgPool::connect(&format!("postgres://postgres:postgres@{server}/postgres"))
        .await
        .unwrap();
    for statement in [
        "CREATE ROLE push_worker LOGIN PASSWORD 'worker-secret'",
        "CREATE DATABASE push_auth",
        "CREATE DATABASE push_worker OWNER push_worker",
    ] {
        sqlx::query(statement).execute(&admin).await.unwrap();
    }
    admin.close().await;
    let auth_url = format!("postgres://postgres:postgres@{server}/push_auth");
    push_auth_core::migrate_database(&auth_url).await.unwrap();
    push_auth_core::grant_worker_access(&auth_url, "push_worker")
        .await
        .unwrap();
    let worker_url = format!("postgres://push_worker:worker-secret@{server}/push_worker");
    push_worker::migrate_database(&worker_url).await.unwrap();

    let pool = PgPool::connect(&worker_url).await.unwrap();
    let queue = Queue::new(pool.clone(), Duration::from_secs(60));
    let mailer = Mailer::new(pool, Arc::new(LogSender), Templates::default());
    let source_url = format!("postgres://push_worker:worker-secret@{server}/push_auth");
    let source = PgPool::connect(&source_url).await.unwrap();
    let (message_svc, service, notifier, store) = message_svc().await;
    World {
        _container: container,
        auth: PgPool::connect(&auth_url).await.unwrap(),
        relay: OutboxRelay::new(source.clone(), queue.clone(), 100),
        source,
        queue,
        jobs: Jobs::new(
            Accounts::new(&message_svc, ACCOUNTS_TOKEN).unwrap(),
            mailer.clone(),
        ),
        mailer,
        messaging: MessagingClient::connect(message_svc.clone()).await.unwrap(),
        message_svc,
        service,
        notifier,
        worker_url,
        source_url,
        store,
    }
}

#[tokio::test]
async fn deleted_agent_query_is_bounded_and_grants_no_account_access() {
    let world = world().await;
    let owner = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO auth.user_account (user_id, email, handle, display_name, password_hash, email_verified_at) \
         VALUES ($1, 'owner@example.com', 'owner', 'Owner', 'h', now())",
    ).bind(owner).execute(&world.auth).await.unwrap();
    let deleted = Uuid::now_v7();
    for (id, handle, disabled) in [(deleted, "gone", true), (Uuid::now_v7(), "live", false)] {
        sqlx::query(
            "INSERT INTO auth.user_account (user_id, handle, display_name, kind, owner_user_id, \
             email_verified_at, disabled_at) VALUES ($1, $2, 'Agent', 'agent', $3, now(), \
             CASE WHEN $4 THEN now() END)",
        )
        .bind(id)
        .bind(handle)
        .bind(owner)
        .bind(disabled)
        .execute(&world.auth)
        .await
        .unwrap();
    }
    let rows: sqlx::Result<Vec<(Uuid, Uuid)>> =
        sqlx::query_as("SELECT user_id, owner_user_id FROM auth.deleted_agents_after($1, $2)")
            .bind(None::<Uuid>)
            .bind(1i32)
            .fetch_all(&world.source)
            .await;
    assert!(rows.is_ok(), "{rows:?}");
    assert_eq!(rows.unwrap(), [(deleted, owner)]);
    let rows: Vec<(Uuid, Uuid)> =
        sqlx::query_as("SELECT user_id, owner_user_id FROM auth.deleted_agents_after($1, $2)")
            .bind(deleted)
            .bind(100i32)
            .fetch_all(&world.source)
            .await
            .unwrap();
    assert!(rows.is_empty());
    assert!(
        sqlx::query("SELECT * FROM auth.user_account")
            .execute(&world.source)
            .await
            .is_err()
    );
    sqlx::query(
        "INSERT INTO auth.user_account (user_id, handle, display_name, kind, owner_user_id, \
         email_verified_at, disabled_at) SELECT id, 'gone-' || n, 'Agent', 'agent', $1, now(), now() \
         FROM unnest($2::uuid[]) WITH ORDINALITY AS ids(id, n)",
    ).bind(owner).bind((0..101).map(|_| Uuid::now_v7()).collect::<Vec<_>>())
        .execute(&world.auth).await.unwrap();
    let rows: Vec<(Uuid, Uuid)> =
        sqlx::query_as("SELECT user_id, owner_user_id FROM auth.deleted_agents_after($1, $2)")
            .bind(None::<Uuid>)
            .bind(10_000i32)
            .fetch_all(&world.source)
            .await
            .unwrap();
    assert_eq!(rows.len(), 100);
    sqlx::raw_sql("CREATE ROLE outsider; GRANT USAGE ON SCHEMA auth TO outsider")
        .execute(&world.auth)
        .await
        .unwrap();
    let mut connection = world.auth.acquire().await.unwrap();
    sqlx::query("SET ROLE outsider")
        .execute(&mut *connection)
        .await
        .unwrap();
    assert!(
        sqlx::query("SELECT * FROM auth.deleted_agents_after(NULL, 100)")
            .execute(&mut *connection)
            .await
            .is_err()
    );
}

/// message-svc's `Messaging` and `Accounts` APIs on an in-memory store; its URL.
async fn message_svc() -> (
    String,
    Arc<Messaging<InMemoryStore, SystemClock, Arc<RecordingNotifier>>>,
    Arc<RecordingNotifier>,
    InMemoryStore,
) {
    let notifier = Arc::new(RecordingNotifier::default());
    let store = InMemoryStore::default();
    let messaging = Arc::new(Messaging::new(store.clone(), SystemClock, notifier.clone()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tonic::transport::Server::builder()
        .add_service(MessagingServer::new(MessagingApi::new(Arc::clone(
            &messaging,
        ))))
        .add_service(AccountsServer::with_interceptor(
            AccountsApi::new(messaging.clone()),
            InternalToken::accounts(Some(ACCOUNTS_TOKEN.to_owned())),
        ))
        .serve_with_incoming(TcpListenerStream::new(listener));
    tokio::spawn(server);
    (url, messaging, notifier, store)
}

async fn deleted_chats(
    world: &World,
    owner: push_domain::UserId,
) -> Vec<push_domain::ConversationId> {
    use push_domain::{Store, Tx, UserId};
    world.service.register_user(owner).await.unwrap();
    sqlx::query(
        "INSERT INTO auth.user_account (user_id, email, handle, display_name, password_hash, email_verified_at) \
         VALUES ($1, 'owner@example.com', 'owner', 'Owner', 'h', now())",
    ).bind(owner.0).execute(&world.auth).await.unwrap();
    let mut chats = Vec::new();
    for (handle, legacy, enrolled) in [
        ("missing", false, true),
        ("legacy", true, true),
        ("unordered", true, false),
    ] {
        let agent = UserId::new();
        world.service.register_user(agent).await.unwrap();
        if enrolled {
            world.service.enroll_agent(owner, agent).await.unwrap();
        } else {
            world.service.contact_request(owner, agent).await.unwrap();
            world.service.contact_accept(agent, owner).await.unwrap();
        }
        let chat = world.service.open_direct(owner, agent).await.unwrap();
        sqlx::query(
            "INSERT INTO auth.user_account (user_id, handle, display_name, kind, owner_user_id, \
             email_verified_at, disabled_at) VALUES ($1, $2, 'Agent', 'agent', $3, now(), now())",
        )
        .bind(agent.0)
        .bind(handle)
        .bind(owner.0)
        .execute(&world.auth)
        .await
        .unwrap();
        if legacy {
            let mut tx = world.store.begin().await.unwrap();
            tx.mark_user_deleted(agent, chrono::Utc::now())
                .await
                .unwrap();
            tx.commit().await.unwrap();
        }
        chats.push(chat);
    }
    chats
}

fn reconciliation_config(world: &World) -> push_worker::Config {
    push_worker::Config::from_lookup(|name| match name {
        "PUSH_DATABASE_URL" => Some(world.worker_url.clone()),
        "PUSH_AUTH_DATABASE_URL" => Some(world.source_url.clone()),
        "PUSH_MESSAGE_SVC_URL" => Some(world.message_svc.clone()),
        "PUSH_ACCOUNTS_TOKEN" => Some(ACCOUNTS_TOKEN.into()),
        "PUSH_EMAIL_SENDER" => Some("none".into()),
        _ => None,
    })
    .unwrap()
}

async fn wait_for_hidden(
    world: &World,
    owner: push_domain::UserId,
    count: usize,
) -> Vec<push_domain::Event> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let mut events = Vec::new();
    loop {
        let list = world
            .service
            .list_conversations_with(owner, None, true)
            .await
            .unwrap();
        events.extend(world.notifier.take());
        let flags = events
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    push_domain::Event::ConversationFlags {
                        hidden: true,
                        peer_deleted: true,
                        ..
                    }
                )
            })
            .count();
        if list.len() == count
            && flags == count
            && list.iter().all(|chat| chat.hidden && chat.peer_deleted)
        {
            return events;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "startup did not repair deletions"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn startup_pass(
    world: &World,
    owner: push_domain::UserId,
    chats: &[push_domain::ConversationId],
    config: &push_worker::Config,
    first: bool,
) {
    let shutdown = tokio_util::sync::CancellationToken::new();
    let worker = tokio::spawn(push_worker::serve(
        config.clone(),
        TcpListener::bind("127.0.0.1:0").await.unwrap(),
        TcpListener::bind("127.0.0.1:0").await.unwrap(),
        shutdown.clone(),
    ));
    if first {
        let events = wait_for_hidden(world, owner, chats.len()).await;
        for chat in chats {
            assert!(events.iter().any(|event| matches!(
                event, push_domain::Event::ConversationFlags { conversation, hidden: true, peer_deleted: true, .. }
                if conversation == chat
            )));
            world
                .service
                .unhide_conversation(owner, *chat)
                .await
                .unwrap();
        }
    } else {
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(
            world
                .service
                .list_conversations_with(owner, None, true)
                .await
                .unwrap()
                .iter()
                .all(|chat| !chat.hidden && chat.peer_deleted)
        );
    }
    shutdown.cancel();
    worker.await.unwrap().unwrap();
}

#[tokio::test]
async fn startup_repairs_missing_and_legacy_deletions_and_preserves_unhide() {
    let world = world().await;
    let owner = push_domain::UserId::new();
    let chats = deleted_chats(&world, owner).await;
    world.notifier.take();
    let config = reconciliation_config(&world);
    for first in [true, false] {
        startup_pass(&world, owner, &chats, &config, first).await;
    }
}

/// Writes `event` to auth-svc's outbox as auth-svc does; returns its id.
async fn write(pool: &PgPool, event: &Event) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO auth.outbox (event_id, kind, payload) VALUES ($1, $2, $3)")
        .bind(id)
        .bind(event.kind())
        .bind(event.payload())
        .execute(pool)
        .await
        .unwrap();
    id
}

async fn outbox_size(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM auth.outbox")
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Runs every due job once, in the order given; the outcomes.
async fn run(world: &World, jobs: &[Job]) -> Vec<Outcome> {
    let mut outcomes = Vec::new();
    for job in jobs {
        let outcome = world.jobs.run(job).await;
        world.queue.finish(job, outcome.clone()).await.unwrap();
        outcomes.push(outcome);
    }
    outcomes
}

/// Seconds since the Unix epoch.
fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

/// Whether message-svc accepts the device, with an access token issued a second from now:
/// after any password reset relayed so far.
async fn identifies(world: &World, user: Uuid, device: Uuid) -> bool {
    identifies_at(world, user, device, unix_now() + 1).await
}

/// Whether message-svc accepts the device with an access token issued at `issued_at`.
async fn identifies_at(world: &World, user: Uuid, device: Uuid, issued_at: i64) -> bool {
    world
        .messaging
        .clone()
        .identify(IdentifyRequest {
            user_id: id_bytes(user),
            device_id: id_bytes(device),
            issued_at,
        })
        .await
        .is_ok()
}

#[tokio::test]
async fn events_move_from_the_outbox_to_the_queue_once() {
    let world = world().await;
    let user = Uuid::now_v7();
    let first = write(&world.auth, &Event::UserVerified { user_id: user }).await;
    let second = write(
        &world.auth,
        &Event::UserPasswordReset {
            user_id: user,
            reset_at: unix_now(),
        },
    )
    .await;
    // A worker that died after queueing the first event, before deleting it.
    world
        .queue
        .enqueue(&[push_worker::queue::NewJob {
            id: first,
            kind: "user.verified".to_owned(),
            payload: json!({"user_id": user}),
        }])
        .await
        .unwrap();

    assert_eq!(world.relay.drain_once().await.unwrap(), 2);
    assert_eq!(outbox_size(&world.auth).await, 0);
    assert_eq!(world.relay.drain_once().await.unwrap(), 0);
    let ids: Vec<Uuid> = world
        .queue
        .claim(10)
        .await
        .unwrap()
        .iter()
        .map(|job| job.id)
        .collect();
    assert_eq!(ids, [first, second]);
}

#[tokio::test]
async fn owned_agent_enrollment_is_a_durable_account_event() {
    let world = world().await;
    let (owner, agent) = (Uuid::now_v7(), Uuid::now_v7());
    sqlx::query(
        "INSERT INTO auth.outbox (event_id, kind, payload) VALUES ($1, 'agent.enrolled', $2)",
    )
    .bind(Uuid::now_v7())
    .bind(json!({"user_id": agent, "owner_user_id": owner}))
    .execute(&world.auth)
    .await
    .unwrap();
    assert_eq!(world.relay.drain_once().await.unwrap(), 1);
    let jobs = world.queue.claim(10).await.unwrap();
    assert_eq!(run(&world, &jobs).await, vec![Outcome::Done]);
}

/// The events of an enrollment and of the first device may come in any order. Whichever comes
/// first must say that the agent is one of a session, or it could reach anybody meanwhile.
#[tokio::test]
async fn each_first_event_of_a_session_agent_keeps_it_to_its_owner() {
    let world = world().await;
    let (owner, stranger, computer) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    for user_id in [owner, stranger] {
        write(&world.auth, &Event::UserVerified { user_id }).await;
    }
    let (enrolled, registered, device) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let events = [
        Event::SessionAgentEnrolled {
            user_id: enrolled,
            owner_user_id: owner,
            computer_id: computer,
        },
        Event::SessionDeviceRegistered {
            user_id: registered,
            device_id: device,
            owner_user_id: owner,
            computer_id: computer,
        },
    ];
    for event in &events {
        write(&world.auth, event).await;
    }
    world.relay.drain_once().await.unwrap();
    let jobs = world.queue.claim(10).await.unwrap();
    assert_eq!(run(&world, &jobs).await, vec![Outcome::Done; 4]);
    assert!(identifies(&world, registered, device).await);
    for agent in [enrolled, registered] {
        let service = &world.service;
        let refused = service
            .contact_request(UserId(agent), UserId(stranger))
            .await;
        assert_eq!(refused, Err(DomainError::NotAllowed));
        service
            .open_direct(UserId(agent), UserId(owner))
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn changed_computers_reach_their_owner_and_nobody_else() {
    let world = world().await;
    let user_id = Uuid::now_v7();
    write(&world.auth, &Event::ComputersChanged { user_id }).await;
    world.relay.drain_once().await.unwrap();
    let jobs = world.queue.claim(10).await.unwrap();
    assert_eq!(run(&world, &jobs).await, [Outcome::Done]);
    let owner = UserId(user_id);
    let told = push_domain::Event::ComputersChanged { owner };
    assert_eq!(world.notifier.take(), [told]);
}

#[tokio::test]
async fn a_new_computer_is_told_to_its_owner_with_its_name_and_way() {
    let world = world().await;
    let (user_id, computer_id) = (Uuid::now_v7(), Uuid::now_v7());
    let changed = |change| Event::ComputerChanged {
        user_id,
        computer_id,
        key_thumbprint: "key".to_owned(),
        name: "Desk".to_owned(),
        change,
        changed_at: Utc::now(),
    };
    let connected = |is_new| ComputerChange::Connected {
        by: ConnectedBy::Code,
        is_new,
    };
    for event in [
        changed(connected(true)),
        changed(connected(false)),
        changed(ComputerChange::Renamed),
        changed(ComputerChange::Ended(EndedBy::Time)),
    ] {
        write(&world.auth, &event).await;
    }
    world.relay.drain_once().await.unwrap();
    let jobs = world.queue.claim(10).await.unwrap();
    assert_eq!(run(&world, &jobs).await, vec![Outcome::Done; 4]);
    let told = push_domain::Event::ComputerConnected {
        owner: UserId(user_id),
        computer: push_domain::ComputerId(computer_id),
        name: "Desk".to_owned(),
        by: push_audit::record::system::ConnectedBy::Code,
    };
    assert_eq!(world.notifier.take(), [told]);
}

#[tokio::test]
async fn an_archived_session_hides_its_chat_until_it_is_back() {
    let world = world().await;
    let (owner, agent) = (Uuid::now_v7(), Uuid::now_v7());
    let enrolled = Event::SessionAgentEnrolled {
        user_id: agent,
        owner_user_id: owner,
        computer_id: Uuid::now_v7(),
    };
    let service = &world.service;
    let mut hidden = Vec::new();
    let later = Utc::now() + Duration::from_secs(3600);
    let archived = |archived, seconds| Event::SessionArchived {
        user_id: agent,
        owner_user_id: owner,
        archived,
        changed_at: later + Duration::from_secs(seconds),
    };
    for event in [
        enrolled,
        archived(true, 0),
        archived(false, 1),
        archived(true, 0),
    ] {
        write(&world.auth, &event).await;
        world.relay.drain_once().await.unwrap();
        let jobs = world.queue.claim(10).await.unwrap();
        assert_eq!(run(&world, &jobs).await, [Outcome::Done]);
        service
            .open_direct(UserId(agent), UserId(owner))
            .await
            .unwrap();
        let listed = service
            .list_conversations_with(UserId(owner), None, true)
            .await
            .unwrap();
        hidden.push(listed[0].hidden);
    }
    assert_eq!(hidden, [false, true, false, false]);
}

#[tokio::test]
async fn relayed_events_register_and_revoke_devices_in_message_svc_in_any_order() {
    let world = world().await;
    let (user, phone, tablet) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    // auth-svc reset the password a minute before the relay.
    let reset_at = unix_now() - 60;
    for event in [
        Event::UserVerified { user_id: user },
        Event::DeviceRegistered {
            user_id: user,
            device_id: phone,
        },
        Event::DeviceRegistered {
            user_id: user,
            device_id: tablet,
        },
        Event::DeviceRevoked {
            user_id: user,
            device_id: tablet,
        },
        Event::UserPasswordReset {
            user_id: user,
            reset_at,
        },
    ] {
        write(&world.auth, &event).await;
    }
    world.relay.drain_once().await.unwrap();
    let mut jobs = world.queue.claim(10).await.unwrap();
    // The worst order: everything backwards, so the revocation comes first.
    jobs.reverse();
    let outcomes = run(&world, &jobs).await;
    assert_eq!(outcomes, vec![Outcome::Done; 5]);
    assert!(identifies(&world, user, phone).await);
    assert!(!identifies(&world, user, tablet).await);
    // The reset counts from auth-svc's time, not the relay's.
    assert!(!identifies_at(&world, user, phone, reset_at).await);
    assert!(identifies_at(&world, user, phone, reset_at + 1).await);

    // Delivered again (at least once): nothing changes.
    for event in [
        Event::DeviceRegistered {
            user_id: user,
            device_id: tablet,
        },
        Event::DeviceRegistered {
            user_id: user,
            device_id: phone,
        },
    ] {
        write(&world.auth, &event).await;
    }
    world.relay.drain_once().await.unwrap();
    let jobs = world.queue.claim(10).await.unwrap();
    assert_eq!(run(&world, &jobs).await, vec![Outcome::Done; 2]);
    assert!(identifies(&world, user, phone).await);
    assert!(!identifies(&world, user, tablet).await);
}

#[tokio::test]
async fn events_that_can_never_apply_are_poison_and_outages_are_retried() {
    let world = world().await;
    let (alice, bob, device) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    write(
        &world.auth,
        &Event::DeviceRegistered {
            user_id: alice,
            device_id: device,
        },
    )
    .await;
    world.relay.drain_once().await.unwrap();
    let jobs = world.queue.claim(10).await.unwrap();
    assert_eq!(run(&world, &jobs).await, [Outcome::Done]);

    // Bob's event names Alice's device; another event is malformed; a kind nobody knows.
    write(
        &world.auth,
        &Event::DeviceRevoked {
            user_id: bob,
            device_id: device,
        },
    )
    .await;
    world.relay.drain_once().await.unwrap();
    let mut jobs = world.queue.claim(10).await.unwrap();
    jobs.push(Job {
        id: Uuid::now_v7(),
        kind: "device.registered".to_owned(),
        payload: json!({"user_id": bob}),
        attempts: 1,
        claimed_at: Utc::now(),
    });
    jobs.push(Job {
        id: Uuid::now_v7(),
        kind: "sms.send".to_owned(),
        payload: json!({}),
        attempts: 1,
        claimed_at: Utc::now(),
    });
    for job in &jobs {
        let outcome = world.jobs.run(job).await;
        assert!(
            matches!(outcome, Outcome::Poison(_)),
            "{}: {outcome:?}",
            job.kind
        );
    }
    assert!(identifies(&world, alice, device).await);

    // message-svc is not there, or refuses a wrong token: retried, for as long as it
    // takes.
    let unused = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gone = format!("http://{}", unused.local_addr().unwrap());
    drop(unused);
    let wrong_token = "not-the-accounts-token-of-this-cluster";
    for accounts in [
        Accounts::new(&gone, ACCOUNTS_TOKEN).unwrap(),
        Accounts::new(&world.message_svc, wrong_token).unwrap(),
    ] {
        let outcome = Jobs::new(accounts, world.mailer.clone())
            .run(&Job {
                id: Uuid::now_v7(),
                kind: "user.verified".to_owned(),
                payload: json!({"user_id": alice}),
                attempts: 1,
                claimed_at: Utc::now(),
            })
            .await;
        assert!(
            matches!(
                outcome,
                Outcome::Failed {
                    max_attempts: None,
                    ..
                }
            ),
            "{outcome:?}"
        );
    }
}
