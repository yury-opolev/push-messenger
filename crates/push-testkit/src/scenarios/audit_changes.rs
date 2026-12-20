//! The audit trail for changes to earlier messages: a message's record follows the rule as
//! it stood when the message was sent. Also lossless bodies and audit turned off.

use push_audit::AuditConfig;
use push_audit::record::{AuditRecord, Payload};
use push_domain::audit::AuditSettings;
use push_domain::{MessageRef, Store};

use super::audit::{
    audited, enabled, opt_out, payload, people_may_opt_out, records, sent_bodies, set_opt_out,
};
use crate::{Backend, Case, World, case_list, delete};

/// The kinds of the records, in order.
fn kinds(records: &[AuditRecord]) -> Vec<&'static str> {
    records
        .iter()
        .map(|record| record.body.kind().as_str())
        .collect()
}

async fn bodies_with_nul_characters_are_recorded_as_they_are<B: Backend>(backend: &B) {
    let world = audited(backend, enabled()).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    let sent = world.send(&alice, chat, "a\0b").await;
    world.edit(&alice, chat, &sent, "c\0d").await;
    let target = MessageRef::Id(sent.message_id);
    world
        .svc
        .delete_message(delete(&alice, chat, target))
        .await
        .unwrap();

    let records = records(&world).await;
    assert_eq!(sent_bodies(&records), [Some("a\0b".into())]);
    let Payload::MessageEdited(edit) = payload(&records[1]) else {
        panic!("not an edit record");
    };
    let bodies = (edit.previous_body.as_deref(), edit.body.as_deref());
    assert_eq!(bodies, (Some("a\0b"), Some("c\0d")));
    let Payload::MessageDeleted(deleted) = payload(&records[2]) else {
        panic!("not a delete record");
    };
    assert_eq!(deleted.erased_body.as_deref(), Some("c\0d"));
}

async fn a_message_sent_unrecorded_stays_unrecorded_when_changed<B: Backend>(backend: &B) {
    let world = audited(backend, people_may_opt_out()).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    opt_out(&world, &alice).await;
    opt_out(&world, &bob).await;
    let private = world.send(&alice, chat, "private").await;
    set_opt_out(&world, &bob, false).await;
    world.edit(&alice, chat, &private, "still private").await;
    let target = MessageRef::Id(private.message_id);
    world
        .svc
        .delete_message(delete(&alice, chat, target))
        .await
        .unwrap();
    world.send(&alice, chat, "recorded").await;

    let records = records(&world).await;
    assert_eq!(kinds(&records), ["message.sent"]);
    assert_eq!(sent_bodies(&records), [Some("recorded".into())]);
}

async fn a_recorded_message_keeps_its_changes_recorded_after_everyone_opts_out<B: Backend>(
    backend: &B,
) {
    let world = audited(backend, people_may_opt_out()).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    let recorded = world.send(&alice, chat, "recorded").await;
    opt_out(&world, &alice).await;
    opt_out(&world, &bob).await;
    world.send(&alice, chat, "private").await;
    world
        .edit(&alice, chat, &recorded, "recorded, edited")
        .await;
    let target = MessageRef::Id(recorded.message_id);
    world
        .svc
        .delete_message(delete(&alice, chat, target))
        .await
        .unwrap();

    let records = records(&world).await;
    let expected = ["message.sent", "message.edited", "message.deleted"];
    assert_eq!(kinds(&records), expected);
    assert_eq!(sent_bodies(&records), [Some("recorded".into())]);
}

async fn messages_sent_before_audit_was_on_are_not_recorded_when_changed<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    let earlier = world.send(&alice, chat, "before audit").await;
    let world = World {
        svc: world.svc.with_audit(AuditSettings::new(enabled())),
        ..world
    };
    world.edit(&alice, chat, &earlier, "edited later").await;
    let target = MessageRef::Id(earlier.message_id);
    world
        .svc
        .delete_message(delete(&alice, chat, target))
        .await
        .unwrap();

    assert!(records(&world).await.is_empty());
}

/// Sends, edits and deletes a message. Returns the receipts and the published events, with
/// every id replaced by a name, so two worlds can be compared.
async fn chat_script<S: Store + Clone>(world: &World<S>) -> String {
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    let sent = world.send(&alice, chat, "hello").await;
    let edit = world.edit(&alice, chat, &sent, "edited").await;
    let target = MessageRef::Id(sent.message_id);
    let deleted = world
        .svc
        .delete_message(delete(&alice, chat, target))
        .await
        .unwrap();
    let receipts: Vec<_> = [&sent, &edit, &deleted]
        .iter()
        .map(|receipt| (receipt.seq, receipt.server_ts))
        .collect();
    let mut text = format!("{receipts:?} {:?}", world.notifier.take());
    let names = [
        ("alice", alice.user.0),
        ("alice-device", alice.device.0),
        ("bob", bob.user.0),
        ("bob-device", bob.device.0),
        ("chat", chat.0),
        ("sent", sent.message_id.0),
        ("edit", edit.message_id.0),
        ("delete", deleted.message_id.0),
    ];
    for (name, id) in names {
        text = text.replace(&id.to_string(), name);
    }
    text
}

async fn audit_turned_off_behaves_as_a_service_without_audit<B: Backend>(backend: &B) {
    let plain = World::new(backend).await;
    let off = World::new(backend).await;
    let off = World {
        svc: off
            .svc
            .with_audit(AuditSettings::new(AuditConfig::default())),
        ..off
    };

    assert_eq!(chat_script(&off).await, chat_script(&plain).await);
    assert!(records(&off).await.is_empty());
}

pub(crate) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        bodies_with_nul_characters_are_recorded_as_they_are,
        a_message_sent_unrecorded_stays_unrecorded_when_changed,
        a_recorded_message_keeps_its_changes_recorded_after_everyone_opts_out,
        messages_sent_before_audit_was_on_are_not_recorded_when_changed,
        audit_turned_off_behaves_as_a_service_without_audit,
    ]
}
