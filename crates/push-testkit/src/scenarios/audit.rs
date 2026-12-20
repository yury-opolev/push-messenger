//! The audit trail's recording rule (A4) for messages, edits and deletes.

use push_audit::record::chat::{AttachmentProof, CardAnswer, ContentType, MessageSent};
use push_audit::record::{Actor, ActorKind, AuditRecord, Body, Payload, RecordKind};
use push_audit::{AuditConfig, Content, EventFamily, Hash, OptOutRule, Scope};
use push_domain::audit::{AuditSettings, AuditTx, OptOutChange, RecordingState};
use push_domain::{
    ContentType as PushContentType, ConversationId, EntryKind, MessageRef, Store, Tx,
};

use super::attachments::{images, upload};
use super::rich::{APPROVAL, answer};
use crate::{Backend, Case, Person, World, bodies, case_list, delete, message};

/// Audit on for the chat families, with every other setting at its default. The system
/// and call families have scenarios of their own.
pub(super) fn enabled() -> AuditConfig {
    use EventFamily::{Attachments, Deletes, Edits, Messages};
    AuditConfig {
        enabled: true,
        include: vec![Messages, Edits, Deletes, Attachments],
        ..AuditConfig::default()
    }
}

/// Audit on, with people allowed to opt out.
pub(super) fn people_may_opt_out() -> AuditConfig {
    let mut config = enabled();
    config.opt_out.people = OptOutRule::Allowed;
    config
}

/// A world whose service records as `config` says.
pub(super) async fn audited<B: Backend>(backend: &B, config: AuditConfig) -> World<B::Store> {
    let world = World::with_attachments(backend).await;
    World {
        svc: world.svc.with_audit(AuditSettings::new(config)),
        ..world
    }
}

/// Every queued record of a chat change, read straight from the store: without the
/// records of the trail itself, such as a change of a conversation's recording state.
pub(super) async fn records<S: Store>(world: &World<S>) -> Vec<AuditRecord> {
    let trail = [RecordKind::RecordingChanged, RecordKind::OptOutChanged];
    let mut records = every_record(world).await;
    records.retain(|record| !trail.contains(&record.body.kind()));
    records
}

/// Every queued record, read straight from the store.
pub(super) async fn every_record<S: Store>(world: &World<S>) -> Vec<AuditRecord> {
    let mut tx = world.store.begin().await.unwrap();
    let rows = tx.audit_outbox(0, 1000).await.unwrap();
    tx.rollback().await.unwrap();
    rows.into_iter().map(|row| row.record).collect()
}

/// Stores the person's opt-out directly, without the recompute that the API runs.
pub(super) async fn opt_out<S: Store>(world: &World<S>, person: &Person) {
    set_opt_out(world, person, true).await;
}

/// Stores whether the person opted out, directly in the store.
pub(super) async fn set_opt_out<S: Store>(world: &World<S>, person: &Person, opted_out: bool) {
    let mut tx = world.store.begin().await.unwrap();
    let change = OptOutChange {
        user: person.user,
        opted_out,
        changed_by: person.user,
        at: world.svc.now(),
    };
    tx.set_audit_opt_out(change).await.unwrap();
    tx.commit().await.unwrap();
}

pub(super) fn payload(record: &AuditRecord) -> &Payload {
    match &record.body {
        Body::Plain(payload) => payload,
        Body::Sealed(_) => panic!("a sealed record"),
    }
}

/// The bodies of the message records, in order.
pub(super) fn sent_bodies(records: &[AuditRecord]) -> Vec<Option<String>> {
    records
        .iter()
        .filter_map(|record| match payload(record) {
            Payload::MessageSent(sent) => Some(sent.body.clone()),
            _ => None,
        })
        .collect()
}

async fn a_direct_message_is_recorded_with_its_sender_and_members<B: Backend>(backend: &B) {
    let config = enabled();
    let version = config.version().to_string();
    let world = audited(backend, config).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    let hello = world.send(&alice, chat, "hello").await;
    world.send(&bob, chat, "hi").await;

    let records = records(&world).await;
    assert_eq!(
        sent_bodies(&records),
        [Some("hello".into()), Some("hi".into())]
    );
    let first = &records[0];
    assert_eq!(first.actor.id, alice.user.0);
    assert_eq!(first.actor.kind, ActorKind::Person);
    assert_eq!(first.actor.device_id, Some(alice.device.0));
    assert_eq!(first.conversation_id, Some(chat.0));
    assert_eq!(first.occurred_at.0, hello.server_ts);
    assert_eq!(first.config_version, version);
    let Payload::MessageSent(sent) = payload(first) else {
        panic!("not a message record");
    };
    assert_eq!(sent.message_id, hello.message_id.0);
    assert_eq!(sent.client_msg_id, Some(hello.client_msg_id.0));
    assert_eq!(sent.content_type, ContentType::Text);
    let mut members: Vec<_> = first
        .members_at_time
        .as_ref()
        .unwrap()
        .iter()
        .map(|member| member.id)
        .collect();
    members.sort();
    let mut expected = vec![alice.user.0, bob.user.0];
    expected.sort();
    assert_eq!(members, expected, "the first record lists the members");
    assert_eq!(records[1].members_at_time, None);
}

async fn every_group_message_is_recorded_whoever_sends<B: Backend>(backend: &B) {
    let world = audited(backend, people_may_opt_out()).await;
    let (alice, bob, carol) = (
        world.person().await,
        world.person().await,
        world.person().await,
    );
    let group = world.group(&alice, &[&bob, &carol]).await;
    opt_out(&world, &bob).await;
    opt_out(&world, &carol).await;
    for (person, body) in [(&alice, "a"), (&bob, "b"), (&carol, "c")] {
        world.send(person, group, body).await;
    }

    let records = records(&world).await;
    assert_eq!(
        sent_bodies(&records),
        [Some("a".into()), Some("b".into()), Some("c".into())]
    );
    assert_eq!(records[1].actor, actor_with_device(&bob));
}

fn actor_with_device(person: &Person) -> Actor {
    Actor {
        device_id: Some(person.device.0),
        ..Actor::person(person.user.0)
    }
}

async fn scope_agents_records_only_conversations_with_an_agent<B: Backend>(backend: &B) {
    let config = AuditConfig {
        scope: Scope::Agents,
        ..enabled()
    };
    let world = audited(backend, config).await;
    let (owner, friend) = (world.person().await, world.person().await);
    let people = world.direct_chat(&owner, &friend).await;
    world.send(&owner, people, "between people").await;
    let agent = world.agent(&owner).await;
    let with_agent = world.svc.open_direct(owner.user, agent.user).await.unwrap();
    world.send(&agent, with_agent, "from the agent").await;

    let records = records(&world).await;
    assert_eq!(sent_bodies(&records), [Some("from the agent".into())]);
    let actor = &records[0].actor;
    assert_eq!(
        (actor.kind, actor.owner_id),
        (ActorKind::Agent, Some(owner.user.0))
    );
    let kinds: Vec<ActorKind> = records[0]
        .members_at_time
        .as_ref()
        .unwrap()
        .iter()
        .map(|member| member.kind)
        .collect();
    assert!(kinds.contains(&ActorKind::Agent) && kinds.contains(&ActorKind::Person));
}

async fn a_conversation_is_not_recorded_once_every_member_opted_out<B: Backend>(backend: &B) {
    let world = audited(backend, people_may_opt_out()).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    opt_out(&world, &alice).await;
    world.send(&alice, chat, "one opted out").await;
    opt_out(&world, &bob).await;
    world.send(&alice, chat, "both opted out").await;

    assert_eq!(
        sent_bodies(&records(&world).await),
        [Some("one opted out".into())]
    );
}

async fn opt_outs_count_only_where_the_settings_allow_them<B: Backend>(backend: &B) {
    let world = audited(backend, enabled()).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    opt_out(&world, &alice).await;
    opt_out(&world, &bob).await;
    world.send(&alice, chat, "still recorded").await;

    assert_eq!(
        sent_bodies(&records(&world).await),
        [Some("still recorded".into())]
    );
}

async fn joins_and_leaves_change_only_later_messages<B: Backend>(backend: &B) {
    let world = audited(backend, people_may_opt_out()).await;
    let (alice, bob, carol) = (
        world.person().await,
        world.person().await,
        world.person().await,
    );
    let group = world.group(&alice, &[&bob]).await;
    opt_out(&world, &alice).await;
    opt_out(&world, &bob).await;
    world.send(&alice, group, "before").await;
    world.befriend(&alice, &carol).await;
    world
        .svc
        .add_members(alice.user, group, &[carol.user])
        .await
        .unwrap();
    world.send(&alice, group, "with carol").await;
    world.svc.leave_group(carol.user, group).await.unwrap();
    world.send(&alice, group, "after").await;
    world
        .svc
        .add_members(alice.user, group, &[carol.user])
        .await
        .unwrap();
    world.send(&bob, group, "back").await;

    let records = records(&world).await;
    assert_eq!(
        sent_bodies(&records),
        [Some("with carol".into()), Some("back".into())]
    );
    for record in &records {
        let members = record.members_at_time.as_ref().unwrap();
        assert!(members.iter().any(|member| member.id == carol.user.0));
    }
}

async fn an_edit_keeps_the_previous_body_that_chat_erases<B: Backend>(backend: &B) {
    let world = audited(backend, enabled()).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    let message = world.send(&alice, chat, "v1").await;
    world.edit(&alice, chat, &message, "v2").await;
    let last = world.edit(&alice, chat, &message, "v3").await;

    let edits: Vec<(Option<String>, Option<String>)> = records(&world)
        .await
        .iter()
        .filter_map(|record| match payload(record) {
            Payload::MessageEdited(edit) => {
                assert_eq!(edit.message_id, message.message_id.0);
                Some((edit.previous_body.clone(), edit.body.clone()))
            }
            _ => None,
        })
        .collect();
    let pair = |previous: &str, body: &str| (Some(previous.into()), Some(body.into()));
    assert_eq!(edits, [pair("v1", "v2"), pair("v2", "v3")]);
    let entries = world.svc.sync(bob.device, 100).await.unwrap().entries;
    assert_eq!(
        entries[0].kind,
        EntryKind::System,
        "the chat starts recorded"
    );
    assert_eq!(entries[2].body, None, "chat erased the first edit");
    assert_eq!(bodies(&entries[3..]), ["v3"]);
    assert_eq!(
        world.entry(chat, last.message_id).await.body.as_deref(),
        Some(&b"v3"[..])
    );
}

async fn a_delete_keeps_what_chat_erases<B: Backend>(backend: &B) {
    let world = audited(backend, enabled()).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    let image = upload(&world, &alice).await;
    let sent = world
        .svc
        .send_message(images(&alice, chat, "secret", &[image]))
        .await
        .unwrap();
    world.edit(&alice, chat, &sent, "secret, edited").await;
    let target = MessageRef::Id(sent.message_id);
    world
        .svc
        .delete_message(delete(&alice, chat, target))
        .await
        .unwrap();

    let records = records(&world).await;
    let Payload::MessageDeleted(deleted) = payload(records.last().unwrap()) else {
        panic!("not a delete record");
    };
    assert_eq!(deleted.erased_body.as_deref(), Some("secret, edited"));
    let erased = &deleted.erased_attachments;
    assert_eq!(erased.len(), 1);
    assert_eq!((erased[0].attachment_id, erased[0].size), (image.0, 4));
    assert_eq!(erased[0].proof, AttachmentProof::Hash(Hash([9; 32])));
    let Payload::MessageSent(message) = payload(&records[0]) else {
        panic!("not a message record");
    };
    assert_eq!(message.attachments, *erased);
    let entry = world.entry(chat, sent.message_id).await;
    assert_eq!(entry.body, None, "chat erased the body");
    assert!(no_attachments_left(&world, &sent.message_id).await);
}

/// Whether chat still holds no attachment of the message.
async fn no_attachments_left<S: Store>(world: &World<S>, message: &push_domain::MessageId) -> bool {
    let mut tx = world.store.begin().await.unwrap();
    let left = tx.attachments_of(&[*message]).await.unwrap();
    tx.rollback().await.unwrap();
    left.is_empty()
}

async fn metadata_settings_keep_no_bodies_or_hashes<B: Backend>(backend: &B) {
    let config = AuditConfig {
        content: Content::Metadata,
        attachments: push_audit::AttachmentMode::Metadata,
        ..enabled()
    };
    let world = audited(backend, config).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    let image = upload(&world, &alice).await;
    let sent = world
        .svc
        .send_message(images(&alice, chat, "private", &[image]))
        .await
        .unwrap();
    world.edit(&alice, chat, &sent, "still private").await;

    let records = records(&world).await;
    assert_eq!(sent_bodies(&records), [None]);
    let Payload::MessageSent(message) = payload(&records[0]) else {
        panic!("not a message record");
    };
    assert_eq!(message.attachments[0].proof, AttachmentProof::Metadata);
    let Payload::MessageEdited(edit) = payload(&records[1]) else {
        panic!("not an edit record");
    };
    assert_eq!(
        (edit.previous_body.as_deref(), edit.body.as_deref()),
        (None, None)
    );
}

async fn cards_and_answers_keep_their_type_and_choice<B: Backend>(backend: &B) {
    let config = AuditConfig {
        content: Content::Metadata,
        ..enabled()
    };
    let world = audited(backend, config).await;
    world.svc.seed_builtin_templates().await.unwrap();
    let person = world.person().await;
    let agent = world.agent(&person).await;
    let chat = world
        .svc
        .open_direct(person.user, agent.user)
        .await
        .unwrap();
    let card = world
        .svc
        .send_message(message(&agent, chat, PushContentType::Rich, APPROVAL))
        .await
        .unwrap();
    let body = answer(&card, &["approve"]);
    let reply = message(&person, chat, PushContentType::Answer, &body);
    world.svc.send_message(reply).await.unwrap();

    let records = records(&world).await;
    let sent: Vec<&MessageSent> = records
        .iter()
        .filter_map(|record| match payload(record) {
            Payload::MessageSent(sent) => Some(sent),
            _ => None,
        })
        .collect();
    assert_eq!(sent[0].content_type, ContentType::Rich);
    assert_eq!(sent[0].answer, None);
    assert_eq!(sent[1].content_type, ContentType::Answer);
    let choice = CardAnswer {
        card_message_id: card.message_id.0,
        option_ids: vec!["approve".into()],
    };
    assert_eq!(sent[1].answer, Some(choice), "the choice is metadata");
    assert_eq!(sent[1].body, None);
}

async fn include_selects_the_recorded_families<B: Backend>(backend: &B) {
    let config = AuditConfig {
        include: vec![EventFamily::Deletes],
        ..enabled()
    };
    let world = audited(backend, config).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    let image = upload(&world, &alice).await;
    let sent = world
        .svc
        .send_message(images(&alice, chat, "caption", &[image]))
        .await
        .unwrap();
    world.edit(&alice, chat, &sent, "edited").await;
    let target = MessageRef::Id(sent.message_id);
    world
        .svc
        .delete_message(delete(&alice, chat, target))
        .await
        .unwrap();

    let records = records(&world).await;
    assert_eq!(records.len(), 1);
    let Payload::MessageDeleted(deleted) = payload(&records[0]) else {
        panic!("not a delete record");
    };
    assert!(
        deleted.erased_attachments.is_empty(),
        "attachments are not included"
    );
    assert_eq!(
        deleted.erased_body.as_deref(),
        Some("edited"),
        "audit was on in full mode when the edit was written"
    );
    let members = records[0].members_at_time.as_ref();
    assert_eq!(
        members.map(Vec::len),
        Some(2),
        "the first record queued lists the members"
    );
}

async fn edits_only_keep_the_previous_body<B: Backend>(backend: &B) {
    let config = AuditConfig {
        include: vec![EventFamily::Edits],
        ..enabled()
    };
    let world = audited(backend, config).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    let sent = world.send(&alice, chat, "original").await;
    world.edit(&alice, chat, &sent, "first edit").await;
    world.edit(&alice, chat, &sent, "second edit").await;

    let previous: Vec<Option<String>> = records(&world)
        .await
        .iter()
        .map(|record| match payload(record) {
            Payload::MessageEdited(edit) => edit.previous_body.clone(),
            _ => panic!("only edits are included"),
        })
        .collect();
    assert_eq!(
        previous,
        [Some("original".into()), Some("first edit".into())]
    );
}
async fn audit_turned_off_records_nothing<B: Backend>(backend: &B) {
    let world = audited(backend, AuditConfig::default()).await;
    assert!(!world.svc.audit_enabled());
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    let sent = world.send(&alice, chat, "hello").await;
    world.edit(&alice, chat, &sent, "edited").await;
    let target = MessageRef::Id(sent.message_id);
    world
        .svc
        .delete_message(delete(&alice, chat, target))
        .await
        .unwrap();

    assert!(records(&world).await.is_empty());
    assert_eq!(recording(&world, chat).await, None);
}

async fn recording<S: Store>(world: &World<S>, chat: ConversationId) -> Option<RecordingState> {
    let mut tx = world.store.begin().await.unwrap();
    let recorded = tx.audit_recording(chat).await.unwrap();
    tx.rollback().await.unwrap();
    recorded
}

pub(crate) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        a_direct_message_is_recorded_with_its_sender_and_members,
        every_group_message_is_recorded_whoever_sends,
        scope_agents_records_only_conversations_with_an_agent,
        a_conversation_is_not_recorded_once_every_member_opted_out,
        opt_outs_count_only_where_the_settings_allow_them,
        joins_and_leaves_change_only_later_messages,
        an_edit_keeps_the_previous_body_that_chat_erases,
        a_delete_keeps_what_chat_erases,
        metadata_settings_keep_no_bodies_or_hashes,
        cards_and_answers_keep_their_type_and_choice,
        include_selects_the_recorded_families,
        edits_only_keep_the_previous_body,
        audit_turned_off_records_nothing,
    ]
}
