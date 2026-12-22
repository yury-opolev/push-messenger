//! The one-time audit backfill against PostgreSQL: it runs once ever, waits while the sink is
//! down, and two runners at the same time record each message once.
//!
//! The test starts a Postgres container of its own (Docker must be running).

use push_audit::AuditConfig;
use push_domain::audit::{AuditSettings, BackfillStep};
use push_domain::{
    ClientMsgId, ConversationId, DeleteMessage, DeviceId, MessageRef, Messaging, NoopNotifier,
    SendReceipt, SendText, SystemClock, UserId,
};
use push_store::{PgStore, migrate_database};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use testcontainers_modules::postgres::Postgres;
use testcontainers_modules::testcontainers::runners::AsyncRunner;
use testcontainers_modules::testcontainers::{ContainerAsync, ImageExt};

type Service = Messaging<PgStore, SystemClock, NoopNotifier>;

async fn database() -> (ContainerAsync<Postgres>, PgPool) {
    let container = Postgres::default()
        .with_tag("17-alpine")
        .start()
        .await
        .expect("start a Postgres container (is Docker running?)");
    let port = container
        .get_host_port_ipv4(5432)
        .await
        .expect("the Postgres port");
    // Docker publishes ports on IPv4; "localhost" would try IPv6 first on every connect.
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    migrate_database(&url).await.expect("migrate");
    let pool = PgPoolOptions::new()
        .max_connections(8)
        .connect(&url)
        .await
        .expect("connect");
    (container, pool)
}

fn service(pool: &PgPool, config: Option<AuditConfig>) -> Service {
    let service = Messaging::new(PgStore::new(pool.clone()), SystemClock, NoopNotifier);
    match config {
        Some(config) => service.with_audit(AuditSettings::new(config)),
        None => service,
    }
}

fn backfilling() -> AuditConfig {
    AuditConfig {
        enabled: true,
        backfill: true,
        ..AuditConfig::default()
    }
}

struct Person {
    user: UserId,
    device: DeviceId,
}

async fn person(service: &Service) -> Person {
    let (user, device) = (UserId::new(), DeviceId::new());
    service.register_user(user).await.unwrap();
    service.register_device(device, user).await.unwrap();
    Person { user, device }
}

async fn say(service: &Service, who: &Person, chat: ConversationId, body: &str) -> SendReceipt {
    let text = SendText {
        sender: who.user,
        device: who.device,
        conversation: chat,
        client_msg_id: ClientMsgId::new(),
        body: body.as_bytes().to_vec(),
        client_ts: None,
    };
    service.send_text(text).await.unwrap()
}

/// Three conversations with `per_chat` messages from Alice each, stored while audit is off,
/// and one message deleted in each. Returns how many messages are live from Alice, Alice and the chats.
async fn history(pool: &PgPool, per_chat: usize) -> (usize, Person, Vec<ConversationId>) {
    let plain = service(pool, None);
    let alice = person(&plain).await;
    let mut chats = Vec::new();
    for _ in 0..3 {
        let bob = person(&plain).await;
        plain.contact_request(alice.user, bob.user).await.unwrap();
        plain.contact_accept(bob.user, alice.user).await.unwrap();
        let chat = plain.open_direct(alice.user, bob.user).await.unwrap();
        for number in 0..per_chat {
            say(&plain, &alice, chat, &format!("old {number}")).await;
        }
        let gone = say(&plain, &bob, chat, "gone").await;
        let delete = DeleteMessage {
            sender: bob.user,
            device: bob.device,
            conversation: chat,
            client_msg_id: ClientMsgId::new(),
            target: MessageRef::Id(gone.message_id),
        };
        plain.delete_message(delete).await.unwrap();
        chats.push(chat);
    }
    (3 * per_chat, alice, chats)
}

/// A live message in each chat: the first one records the conversation and tells its members,
/// as the backfill requires.
async fn announce(service: &Service, alice: &Person, chats: &[ConversationId]) {
    for chat in chats {
        say(service, alice, *chat, "live").await;
    }
}

async fn sink_alive(pool: &PgPool) {
    sqlx::query(
        "INSERT INTO messaging.audit_sink_state (singleton, healthy_until) \
         VALUES (true, now() + interval '10 minutes') \
         ON CONFLICT (singleton) DO UPDATE SET healthy_until = EXCLUDED.healthy_until",
    )
    .execute(pool)
    .await
    .unwrap();
}

async fn count(pool: &PgPool, kind: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM messaging.audit_outbox WHERE kind = $1")
        .bind(kind)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Runs batches of `limit` messages until the backfill is done or waits.
async fn run(service: &Service, limit: u32) -> BackfillStep {
    loop {
        match service.backfill_batch(limit).await.unwrap() {
            BackfillStep::Moved(_) => {}
            other => return other,
        }
    }
}

#[tokio::test]
async fn the_backfill_runs_once_ever_and_skips_what_was_deleted() {
    let (_container, pool) = database().await;
    let (live, alice, chats) = history(&pool, 4).await;
    let service = service(&pool, Some(backfilling()));
    announce(&service, &alice, &chats).await;

    assert_eq!(
        run(&service, 200).await,
        BackfillStep::Waiting,
        "no sink yet"
    );
    let row = "SELECT count(*) FROM messaging.audit_backfill";
    assert_eq!(count(&pool, "backfill.started").await, 0);
    assert_eq!(
        sqlx::query_scalar::<_, i64>(row)
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );

    sink_alive(&pool).await;
    assert_eq!(run(&service, 5).await, BackfillStep::Done);

    let expected = i64::try_from(live).unwrap();
    assert_eq!(count(&pool, "message.backfilled").await, expected);
    assert_eq!(count(&pool, "conversation.backfilled").await, 3);
    assert_eq!(count(&pool, "backfill.started").await, 1);
    assert_eq!(count(&pool, "backfill.finished").await, 1);
    let finished: (i64, i64, bool) = sqlx::query_as(
        "SELECT conversations, messages, finished_at IS NOT NULL FROM messaging.audit_backfill",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(finished, (3, expected, true));

    assert_eq!(run(&service, 200).await, BackfillStep::Done);
    assert_eq!(
        count(&pool, "message.backfilled").await,
        expected,
        "once ever"
    );
}

#[tokio::test]
async fn two_runners_at_once_record_each_message_once() {
    let (_container, pool) = database().await;
    let (live, alice, chats) = history(&pool, 6).await;
    sink_alive(&pool).await;
    let (first, second) = (
        service(&pool, Some(backfilling())),
        service(&pool, Some(backfilling())),
    );
    announce(&first, &alice, &chats).await;

    let (one, two) = tokio::join!(run(&first, 4), run(&second, 4));

    assert_eq!((one, two), (BackfillStep::Done, BackfillStep::Done));
    let expected = i64::try_from(live).unwrap();
    assert_eq!(count(&pool, "message.backfilled").await, expected);
    let distinct: i64 = sqlx::query_scalar(
        "SELECT count(DISTINCT payload::jsonb -> 'payload' ->> 'message_id') \
         FROM messaging.audit_outbox WHERE kind = 'message.backfilled'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(distinct, expected, "no message twice");
    assert_eq!(count(&pool, "conversation.backfilled").await, 3);
    assert_eq!(count(&pool, "backfill.started").await, 1);
    assert_eq!(count(&pool, "backfill.finished").await, 1);
}

/// What a drain would do: counts the records of `kinds`, then deletes every row, which frees
/// the capacity they held.
async fn drain(pool: &PgPool, kinds: [&str; 2]) -> [i64; 2] {
    let counted = [count(pool, kinds[0]).await, count(pool, kinds[1]).await];
    sqlx::query("DELETE FROM messaging.audit_outbox")
        .execute(pool)
        .await
        .unwrap();
    counted
}

#[tokio::test]
async fn a_big_conversation_is_backfilled_in_small_batches_without_refusing_live_records() {
    let (_container, pool) = database().await;
    let plain = service(&pool, None);
    let (alice, bob) = (person(&plain).await, person(&plain).await);
    plain.contact_request(alice.user, bob.user).await.unwrap();
    plain.contact_accept(bob.user, alice.user).await.unwrap();
    let chat = plain.open_direct(alice.user, bob.user).await.unwrap();
    for number in 0..300 {
        say(&plain, &alice, chat, &format!("old {number}")).await;
    }
    let mut config = backfilling();
    config.buffer.max_records = 2_000;
    let service = service(&pool, Some(config));
    say(&service, &alice, chat, "live").await;
    sink_alive(&pool).await;

    let (mut backfilled, mut live) = (0, 0);
    let (mut waits, mut sent_live) = (0, 0);
    loop {
        match service.backfill_batch(200).await.unwrap() {
            BackfillStep::Moved(_) if sent_live < 3 => {
                sent_live += 1;
                say(&service, &alice, chat, "live").await;
            }
            BackfillStep::Moved(_) => {}
            BackfillStep::Waiting => {
                waits += 1;
                assert!(waits < 100, "the backfill waits for ever");
                let [moved, sent] = drain(&pool, ["message.backfilled", "message.sent"]).await;
                (backfilled, live) = (backfilled + moved, live + sent);
            }
            other => {
                assert_eq!(other, BackfillStep::Done);
                break;
            }
        }
    }

    let [moved, sent] = drain(&pool, ["message.backfilled", "message.sent"]).await;
    assert_eq!(backfilled + moved, 300);
    assert!(live + sent >= 2, "live records were queued meanwhile");
    let refused: i64 = sqlx::query_scalar(
        "SELECT coalesce(sum(refused), 0)::bigint FROM messaging.audit_capacity",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(refused, 0, "no live record was refused");
}

/// Messages sent while the conversation was not recorded stay out of the backfill, whether
/// the conversation was recorded first (live_first) or unrecorded from the start.
async fn unrecorded_messages_stay_out(live_first: bool) {
    let (_container, pool) = database().await;
    let plain = service(&pool, None);
    let (alice, bob) = (person(&plain).await, person(&plain).await);
    plain.contact_request(alice.user, bob.user).await.unwrap();
    plain.contact_accept(bob.user, alice.user).await.unwrap();
    let chat = plain.open_direct(alice.user, bob.user).await.unwrap();
    say(&plain, &alice, chat, "history").await;
    if !live_first {
        // The last message before a first decision that is not a send is left out too.
        say(&plain, &alice, chat, "last before").await;
    }
    let mut config = backfilling();
    config.opt_out.people = push_audit::OptOutRule::Allowed;
    let service = service(&pool, Some(config));
    if live_first {
        say(&service, &alice, chat, "live").await;
    }
    for who in [&alice, &bob] {
        service
            .set_audit_opt_out(who.user, Some(true))
            .await
            .unwrap();
    }
    say(&service, &alice, chat, "unrecorded").await;
    service
        .set_audit_opt_out(alice.user, Some(false))
        .await
        .unwrap();
    sink_alive(&pool).await;

    assert_eq!(run(&service, 200).await, BackfillStep::Done);

    let bodies: Vec<String> = sqlx::query_scalar(
        "SELECT payload::jsonb -> 'payload' ->> 'body' FROM messaging.audit_outbox \
         WHERE kind = 'message.backfilled'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(bodies, ["history"]);
}

#[tokio::test]
async fn a_message_sent_while_the_conversation_was_not_recorded_is_not_backfilled() {
    unrecorded_messages_stay_out(true).await;
}

#[tokio::test]
async fn a_conversation_unrecorded_from_the_start_keeps_its_unrecorded_messages_out() {
    unrecorded_messages_stay_out(false).await;
}
