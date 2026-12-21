//! A failed audit record fails its chat change: both are written in one transaction.
//!
//! The test starts a Postgres container of its own (Docker must be running). A trigger makes
//! every insert into the outbox fail, as a broken audit write would.

use push_audit::AuditConfig;
use push_domain::audit::AuditSettings;
use push_domain::{
    ClientMsgId, ConversationId, DeleteMessage, DeviceId, EditText, MessageRef, Messaging,
    NoopNotifier, SendReceipt, SendText, SystemClock, UserId,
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
        .max_connections(2)
        .connect(&url)
        .await
        .expect("connect");
    (container, pool)
}

/// A user with one device.
async fn person(service: &Service) -> (UserId, DeviceId) {
    let (user, device) = (UserId::new(), DeviceId::new());
    service.register_user(user).await.unwrap();
    service.register_device(device, user).await.unwrap();
    (user, device)
}

fn text(sender: (UserId, DeviceId), conversation: ConversationId, body: &str) -> SendText {
    SendText {
        sender: sender.0,
        device: sender.1,
        conversation,
        client_msg_id: ClientMsgId::new(),
        body: body.as_bytes().to_vec(),
        client_ts: None,
    }
}

async fn count(pool: &PgPool, sql: &str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(pool).await.unwrap()
}

#[tokio::test]
async fn a_failed_audit_record_rolls_back_the_send_edit_or_delete() {
    let (_container, pool) = database().await;
    let config = AuditConfig {
        enabled: true,
        ..AuditConfig::default()
    };
    let service = Messaging::new(PgStore::new(pool.clone()), SystemClock, NoopNotifier)
        .with_audit(AuditSettings::new(config));
    let (alice, bob) = (person(&service).await, person(&service).await);
    service.contact_request(alice.0, bob.0).await.unwrap();
    service.contact_accept(bob.0, alice.0).await.unwrap();
    let chat = service.open_direct(alice.0, bob.0).await.unwrap();
    let kept: SendReceipt = service.send_text(text(alice, chat, "kept")).await.unwrap();
    let outbox = "SELECT count(*) FROM messaging.audit_outbox";
    let queued = count(&pool, outbox).await;
    let sent = "SELECT count(*) FROM messaging.audit_outbox WHERE kind = 'message.sent'";
    assert_eq!(
        count(&pool, sent).await,
        1,
        "the send that worked queued its record"
    );
    sqlx::raw_sql(
        "CREATE FUNCTION messaging.refuse_audit() RETURNS trigger LANGUAGE plpgsql AS
             $$ BEGIN RAISE EXCEPTION 'the audit record is refused'; END $$;
         CREATE TRIGGER refuse_audit BEFORE INSERT ON messaging.audit_outbox
             FOR EACH ROW EXECUTE FUNCTION messaging.refuse_audit();",
    )
    .execute(&pool)
    .await
    .unwrap();

    assert!(service.send_text(text(alice, chat, "lost")).await.is_err());
    let edit = EditText {
        sender: alice.0,
        device: alice.1,
        conversation: chat,
        client_msg_id: ClientMsgId::new(),
        target: MessageRef::Id(kept.message_id),
        body: b"changed".to_vec(),
        client_ts: None,
    };
    assert!(service.edit_text(edit).await.is_err());
    let delete = DeleteMessage {
        sender: alice.0,
        device: alice.1,
        conversation: chat,
        client_msg_id: ClientMsgId::new(),
        target: MessageRef::Id(kept.message_id),
    };
    assert!(service.delete_message(delete).await.is_err());

    let entries = "SELECT count(*) FROM messaging.message WHERE kind <> 4";
    assert_eq!(
        count(&pool, entries).await,
        1,
        "only the first message is stored"
    );
    let body: Vec<u8> =
        sqlx::query_scalar("SELECT body FROM messaging.message WHERE message_id = $1")
            .bind(kept.message_id.0)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(body, b"kept");
    assert_eq!(count(&pool, outbox).await, queued, "no record was added");
}
