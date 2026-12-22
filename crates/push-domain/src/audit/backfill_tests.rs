//! The one-time backfill (D8), through the service with the memory store.

use chrono::{TimeDelta, Utc};
use push_audit::record::{AuditRecord, Body, Payload, RecordKind, Timestamp};
use push_audit::{AuditConfig, Content, OptOutRule, Scope};

use super::{
    AuditBackfillTx, AuditSettings, AuditTx, BACKFILL_MIN_BOUND, BackfillCursor, BackfillStep,
};
use crate::ids::{ClientMsgId, ConversationId, DeviceId, UserId};
use crate::model::SendReceipt;
use crate::send::SendText;
use crate::store::{Store, Tx};
use crate::testing::{TestService, befriend, service, user};
use crate::{DeleteMessage, EditText, MessageRef};

struct Person {
    user: UserId,
    device: DeviceId,
}

async fn person(svc: &TestService) -> Person {
    let (user, device) = (user(svc).await, DeviceId::new());
    svc.register_device(device, user).await.unwrap();
    Person { user, device }
}

async fn chat(svc: &TestService, a: &Person, b: &Person) -> ConversationId {
    befriend(svc, a.user, b.user).await;
    svc.open_direct(a.user, b.user).await.unwrap()
}

async fn say(svc: &TestService, who: &Person, chat: ConversationId, body: &str) -> SendReceipt {
    let text = SendText {
        sender: who.user,
        device: who.device,
        conversation: chat,
        client_msg_id: ClientMsgId::new(),
        body: body.as_bytes().to_vec(),
        client_ts: None,
    };
    svc.send_text(text).await.unwrap()
}

fn backfilling() -> AuditConfig {
    AuditConfig {
        enabled: true,
        backfill: true,
        ..AuditConfig::default()
    }
}

/// The service with audit on as `config` says, and a sink writer that is alive.
async fn audited(svc: TestService, config: AuditConfig) -> TestService {
    let svc = svc.with_audit(AuditSettings::new(config));
    let mut tx = svc.store.begin().await.unwrap();
    tx.set_audit_heartbeat(Some(Utc::now() + TimeDelta::seconds(600)));
    tx.commit().await.unwrap();
    svc
}

/// Runs batches of `limit` messages until the backfill is done or waits.
async fn run(svc: &TestService, limit: u32) -> Vec<BackfillStep> {
    let mut steps = Vec::new();
    loop {
        let step = svc.backfill_batch(limit).await.unwrap();
        steps.push(step);
        if !matches!(step, BackfillStep::Moved(_)) || steps.len() > 50 {
            return steps;
        }
    }
}

async fn queued(svc: &TestService) -> Vec<AuditRecord> {
    let mut tx = svc.store.begin().await.unwrap();
    let rows = tx.audit_outbox(0, 1000).await.unwrap();
    tx.rollback().await.unwrap();
    rows.into_iter().map(|row| row.record).collect()
}

/// The kinds queued, without the records that tell members of the new recording state.
async fn kinds(svc: &TestService) -> Vec<RecordKind> {
    let mut kinds: Vec<_> = queued(svc)
        .await
        .iter()
        .map(|record| record.body.kind())
        .collect();
    kinds.retain(|kind| *kind != RecordKind::RecordingChanged);
    kinds
}

fn payload(record: &AuditRecord) -> &Payload {
    match &record.body {
        Body::Plain(payload) => payload,
        Body::Sealed(_) => panic!("a sealed record"),
    }
}

/// The messages that the backfill recorded, as `(body, record)`.
async fn backfilled(svc: &TestService) -> Vec<(Option<String>, AuditRecord)> {
    let records = queued(svc).await;
    records
        .into_iter()
        .filter_map(|record| match payload(&record) {
            Payload::MessageBackfilled(message) => Some((message.body.clone(), record.clone())),
            _ => None,
        })
        .collect()
}

async fn state_exists(svc: &TestService) -> bool {
    let mut tx = svc.store.begin().await.unwrap();
    let state = tx.backfill_state().await.unwrap();
    tx.rollback().await.unwrap();
    state.is_some()
}

#[tokio::test]
async fn each_live_message_of_a_recorded_conversation_is_recorded_once_as_stored() {
    let (svc, _) = service();
    let (alice, bob) = (person(&svc).await, person(&svc).await);
    let chat = chat(&svc, &alice, &bob).await;
    let first = say(&svc, &alice, chat, "first").await;
    let second = say(&svc, &bob, chat, "second").await;
    let before = Utc::now();
    let svc = audited(svc, backfilling()).await;
    say(&svc, &alice, chat, "live").await;

    let steps = run(&svc, 200).await;

    assert_eq!(steps, [BackfillStep::Moved(2), BackfillStep::Done]);
    let sent = RecordKind::MessageSent;
    let started = RecordKind::BackfillStarted;
    let ended = RecordKind::BackfillFinished;
    let (conversation, message) = (
        RecordKind::ConversationBackfilled,
        RecordKind::MessageBackfilled,
    );
    assert_eq!(
        kinds(&svc).await,
        [sent, started, conversation, message, message, ended]
    );
    let messages = backfilled(&svc).await;
    let actors: Vec<_> = messages.iter().map(|(_, record)| record.actor.id).collect();
    assert_eq!(actors, [alice.user.0, bob.user.0]);
    for ((body, record), (text, receipt)) in messages
        .iter()
        .zip([("first", &first), ("second", &second)])
    {
        assert_eq!(body.as_deref(), Some(text));
        assert!(
            record.occurred_at.0 >= before,
            "timestamped at backfill time"
        );
        assert_eq!(record.conversation_id, Some(chat.0));
        let Payload::MessageBackfilled(sent) = payload(record) else {
            unreachable!();
        };
        let stored = sent.stored_sent_at.unwrap();
        assert_eq!(stored.to_string(), Timestamp(receipt.server_ts).to_string());
        assert_ne!(stored, record.occurred_at);
        assert!(!sent.edited);
    }
    let records = queued(&svc).await;
    let Payload::BackfillFinished(finished) = payload(records.last().unwrap()) else {
        panic!("no finish record");
    };
    assert_eq!((finished.conversations, finished.messages), (1, 2));
    let listed = records
        .iter()
        .find(|r| r.body.kind() == conversation)
        .unwrap();
    assert_eq!(listed.members_at_time.as_ref().map(Vec::len), Some(2));

    assert_eq!(run(&svc, 200).await, [BackfillStep::Done]);
    assert_eq!(queued(&svc).await.len(), records.len(), "once ever");
}

#[tokio::test]
async fn without_the_setting_or_with_audit_off_nothing_is_stored_or_recorded() {
    let (svc, _) = service();
    let (alice, bob) = (person(&svc).await, person(&svc).await);
    let chat = chat(&svc, &alice, &bob).await;
    say(&svc, &alice, chat, "old").await;
    let off = AuditConfig {
        backfill: false,
        ..backfilling()
    };
    let svc = audited(svc, off).await;
    assert_eq!(run(&svc, 200).await, [BackfillStep::Done]);
    assert!(!state_exists(&svc).await);

    let disabled = AuditConfig {
        enabled: false,
        ..backfilling()
    };
    let svc = audited(svc, disabled).await;
    assert_eq!(run(&svc, 200).await, [BackfillStep::Done]);
    assert!(!state_exists(&svc).await);
    assert!(queued(&svc).await.is_empty());
}

#[tokio::test]
async fn deleted_messages_and_messages_recorded_live_are_skipped() {
    let (svc, _) = service();
    let (alice, bob) = (person(&svc).await, person(&svc).await);
    let chat = chat(&svc, &alice, &bob).await;
    say(&svc, &alice, chat, "old").await;
    let gone = say(&svc, &bob, chat, "gone").await;
    let target = MessageRef::Id(gone.message_id);
    let delete = DeleteMessage {
        sender: bob.user,
        device: bob.device,
        conversation: chat,
        client_msg_id: ClientMsgId::new(),
        target,
    };
    svc.delete_message(delete).await.unwrap();
    let svc = audited(svc, backfilling()).await;
    say(&svc, &alice, chat, "live").await;

    run(&svc, 200).await;

    let bodies: Vec<_> = backfilled(&svc).await.into_iter().map(|(b, _)| b).collect();
    assert_eq!(bodies, [Some("old".to_string())]);
}

#[tokio::test]
async fn a_conversation_where_everyone_opted_out_is_skipped() {
    let (svc, _) = service();
    let (alice, bob, carol) = (person(&svc).await, person(&svc).await, person(&svc).await);
    let private = chat(&svc, &alice, &bob).await;
    let open = chat(&svc, &alice, &carol).await;
    say(&svc, &alice, private, "private").await;
    say(&svc, &alice, open, "open").await;
    let mut config = backfilling();
    config.opt_out.people = OptOutRule::Allowed;
    let svc = audited(svc, config).await;
    say(&svc, &alice, private, "live").await;
    say(&svc, &alice, open, "live").await;
    for who in [&alice, &bob] {
        svc.set_audit_opt_out(who.user, Some(true)).await.unwrap();
    }

    run(&svc, 200).await;

    // Carol did not opt out, so the chat with her stays recorded.
    let bodies: Vec<_> = backfilled(&svc).await.into_iter().map(|(b, _)| b).collect();
    assert_eq!(bodies, [Some("open".to_string())]);
}

#[tokio::test]
async fn scope_agents_skips_conversations_without_an_agent() {
    let (svc, _) = service();
    let (alice, bob) = (person(&svc).await, person(&svc).await);
    let chat = chat(&svc, &alice, &bob).await;
    say(&svc, &alice, chat, "people only").await;
    let config = AuditConfig {
        scope: Scope::Agents,
        ..backfilling()
    };
    let svc = audited(svc, config).await;

    run(&svc, 200).await;

    assert_eq!(
        kinds(&svc).await,
        [RecordKind::BackfillStarted, RecordKind::BackfillFinished]
    );
}

#[tokio::test]
async fn metadata_content_leaves_out_bodies_and_titles() {
    let (svc, _) = service();
    let (alice, bob) = (person(&svc).await, person(&svc).await);
    befriend(&svc, alice.user, bob.user).await;
    let group = svc
        .create_group(alice.user, "Secret plans", &[bob.user])
        .await
        .unwrap();
    say(&svc, &alice, group, "secret").await;
    let config = AuditConfig {
        content: Content::Metadata,
        ..backfilling()
    };
    let svc = audited(svc, config).await;
    say(&svc, &alice, group, "ping").await;

    run(&svc, 200).await;

    let records = queued(&svc).await;
    let texts = serde_json::to_string(&records).unwrap();
    assert!(
        !texts.contains("secret") && !texts.contains("Secret plans"),
        "{texts}"
    );
    assert_eq!(backfilled(&svc).await.len(), 1);
}

#[tokio::test]
async fn an_edit_after_the_backfill_records_the_body_it_replaces() {
    let (svc, _) = service();
    let (alice, bob) = (person(&svc).await, person(&svc).await);
    let chat = chat(&svc, &alice, &bob).await;
    let old = say(&svc, &alice, chat, "typo").await;
    let edit = EditText {
        sender: alice.user,
        device: alice.device,
        conversation: chat,
        client_msg_id: ClientMsgId::new(),
        target: MessageRef::Id(old.message_id),
        body: b"fixed".to_vec(),
        client_ts: None,
    };
    svc.edit_text(edit.clone()).await.unwrap();
    let svc = audited(svc, backfilling()).await;
    say(&svc, &alice, chat, "live").await;
    run(&svc, 200).await;
    let (body, record) = backfilled(&svc).await.remove(0);
    let Payload::MessageBackfilled(message) = payload(&record) else {
        unreachable!();
    };
    assert_eq!((body.as_deref(), message.edited), (Some("fixed"), true));

    let again = EditText {
        client_msg_id: ClientMsgId::new(),
        body: b"final".to_vec(),
        ..edit
    };
    svc.edit_text(again).await.unwrap();

    let edits: Vec<_> = queued(&svc)
        .await
        .into_iter()
        .filter_map(|record| match payload(&record) {
            Payload::MessageEdited(edit) => Some(edit.previous_body.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(edits, [Some("fixed".to_string())]);
}

#[tokio::test]
async fn a_busy_outbox_makes_the_backfill_wait_without_refusing_anything() {
    let (svc, _) = service();
    let (alice, bob) = (person(&svc).await, person(&svc).await);
    let chat = chat(&svc, &alice, &bob).await;
    say(&svc, &alice, chat, "old").await;
    let mut config = backfilling();
    config.buffer.max_records = BACKFILL_MIN_BOUND;
    let svc = audited(svc, config).await;
    for _ in 0..31 {
        say(&svc, &alice, chat, "live").await;
    }

    assert_eq!(run(&svc, 200).await, [BackfillStep::Waiting]);

    assert!(!state_exists(&svc).await);
    let tx = svc.store.begin().await.unwrap();
    assert_eq!(tx.audit_refused(), 0);
    tx.rollback().await.unwrap();
    assert!(backfilled(&svc).await.is_empty());
}

#[tokio::test]
async fn a_backfill_that_stopped_goes_on_after_its_cursor_without_repeats() {
    let (svc, _) = service();
    let (alice, bob) = (person(&svc).await, person(&svc).await);
    let first = chat(&svc, &alice, &bob).await;
    let carol = person(&svc).await;
    let second = chat(&svc, &alice, &carol).await;
    for (chat, bodies) in [(first, ["a", "b", "c"]), (second, ["d", "e", "f"])] {
        for body in bodies {
            say(&svc, &alice, chat, body).await;
        }
    }
    let svc = audited(svc, backfilling()).await;
    say(&svc, &alice, first, "live").await;
    say(&svc, &alice, second, "live").await;

    assert_eq!(svc.backfill_batch(2).await.unwrap(), BackfillStep::Moved(2));
    let rest = run(&svc, 2).await;

    assert_eq!(rest.last(), Some(&BackfillStep::Done));
    let records = queued(&svc).await;
    let mut ids: Vec<_> = records.iter().map(|record| record.id).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), records.len(), "no record twice");
    let mut bodies: Vec<_> = backfilled(&svc)
        .await
        .into_iter()
        .map(|(b, _)| b.unwrap())
        .collect();
    bodies.sort();
    assert_eq!(bodies, ["a", "b", "c", "d", "e", "f"]);
    let conversations = records
        .iter()
        .filter(|record| record.body.kind() == RecordKind::ConversationBackfilled)
        .count();
    assert_eq!(conversations, 2, "each conversation is listed once");
}

#[tokio::test]
async fn a_bound_below_the_minimum_is_refused_at_once_and_stores_nothing() {
    let (svc, _) = service();
    let (alice, bob) = (person(&svc).await, person(&svc).await);
    let chat = chat(&svc, &alice, &bob).await;
    say(&svc, &alice, chat, "old").await;
    let mut config = backfilling();
    config.buffer.max_records = BACKFILL_MIN_BOUND - 1;
    let svc = audited(svc, config).await;
    say(&svc, &alice, chat, "live").await;

    assert_eq!(run(&svc, 200).await, [BackfillStep::TooSmall]);

    assert!(!state_exists(&svc).await);
}

#[tokio::test]
async fn a_conversation_that_was_never_announced_is_skipped_and_not_started() {
    let (svc, _) = service();
    let (alice, bob) = (person(&svc).await, person(&svc).await);
    let chat = chat(&svc, &alice, &bob).await;
    say(&svc, &alice, chat, "old").await;
    let svc = audited(svc, backfilling()).await;

    assert_eq!(run(&svc, 200).await, [BackfillStep::Done]);

    assert_eq!(
        kinds(&svc).await,
        [RecordKind::BackfillStarted, RecordKind::BackfillFinished]
    );
    assert!(
        queued(&svc)
            .await
            .iter()
            .all(|record| { record.body.kind() != RecordKind::RecordingChanged }),
        "the backfill never tells members"
    );
    let mut tx = svc.store.begin().await.unwrap();
    assert_eq!(tx.audit_recording(chat).await.unwrap(), None);
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn a_conversation_that_became_recorded_after_the_start_is_skipped() {
    let (svc, _) = service();
    let (alice, bob, carol) = (person(&svc).await, person(&svc).await, person(&svc).await);
    let early = chat(&svc, &alice, &bob).await;
    let late = chat(&svc, &alice, &carol).await;
    for body in ["a", "b"] {
        say(&svc, &alice, early, body).await;
    }
    say(&svc, &alice, late, "old late").await;
    let svc = audited(svc, backfilling()).await;
    say(&svc, &alice, early, "live").await;

    assert_eq!(svc.backfill_batch(1).await.unwrap(), BackfillStep::Moved(1));
    say(&svc, &alice, late, "live").await;
    run(&svc, 1).await;

    let mut bodies: Vec<_> = backfilled(&svc)
        .await
        .into_iter()
        .map(|(b, _)| b.unwrap())
        .collect();
    bodies.sort();
    assert_eq!(bodies, ["a", "b"]);
}

#[tokio::test]
async fn a_message_sent_while_the_conversation_was_not_recorded_is_not_backfilled() {
    let (svc, _) = service();
    let (alice, bob) = (person(&svc).await, person(&svc).await);
    let chat = chat(&svc, &alice, &bob).await;
    say(&svc, &alice, chat, "history").await;
    let mut config = backfilling();
    config.opt_out.people = OptOutRule::Allowed;
    let svc = audited(svc, config).await;
    say(&svc, &alice, chat, "live").await;
    for who in [&alice, &bob] {
        svc.set_audit_opt_out(who.user, Some(true)).await.unwrap();
    }
    say(&svc, &alice, chat, "unrecorded").await;
    svc.set_audit_opt_out(alice.user, Some(false))
        .await
        .unwrap();

    run(&svc, 200).await;

    let bodies: Vec<_> = backfilled(&svc).await.into_iter().map(|(b, _)| b).collect();
    assert_eq!(bodies, [Some("history".to_string())]);
}

#[tokio::test]
async fn a_conversation_unrecorded_from_the_start_keeps_its_unrecorded_messages_out() {
    let (svc, _) = service();
    let (alice, bob) = (person(&svc).await, person(&svc).await);
    let chat = chat(&svc, &alice, &bob).await;
    say(&svc, &alice, chat, "history").await;
    // The last message before a first decision that is not a send is left out too.
    say(&svc, &alice, chat, "last before").await;
    let mut config = backfilling();
    config.opt_out.people = OptOutRule::Allowed;
    let svc = audited(svc, config).await;
    for who in [&alice, &bob] {
        svc.set_audit_opt_out(who.user, Some(true)).await.unwrap();
    }
    say(&svc, &alice, chat, "unrecorded").await;
    svc.set_audit_opt_out(alice.user, Some(false))
        .await
        .unwrap();

    run(&svc, 200).await;

    let bodies: Vec<_> = backfilled(&svc).await.into_iter().map(|(b, _)| b).collect();
    assert_eq!(bodies, [Some("history".to_string())]);
}

#[test]
fn a_cursor_past_a_conversation_follows_all_its_messages_and_follows_the_start() {
    let chat = ConversationId::new();

    let past = BackfillCursor::past(chat);

    assert_eq!((past.conversation, past.seq), (chat, i64::MAX));
    assert_ne!(past, BackfillCursor::START);
    assert_eq!(BackfillCursor::START.seq, 0);
}
