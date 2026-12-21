//! Disclosure, opt-outs and recording-state changes of the memory store, through the
//! service.

use push_audit::record::RecordKind;
use push_audit::{AuditConfig, OptOutRule};

use super::{AuditDisclosure, AuditReason, AuditSelf, AuditSettings, AuditTx, OffCheck, Swept};
use crate::error::DomainError;
use crate::ids::{ConversationId, UserId};
use crate::model::EntryKind;
use crate::notify::{Event, RecordingNotifier};
use crate::store::{Store, Tx};
use crate::system::SystemEvent;
use crate::testing::{TestService, befriend, service, user};

fn config(people: OptOutRule) -> AuditConfig {
    let mut config = AuditConfig {
        enabled: true,
        ..AuditConfig::default()
    };
    config.opt_out.people = people;
    config.retention.days = Some(10);
    config
}

fn audited(people: OptOutRule) -> (TestService, std::sync::Arc<RecordingNotifier>) {
    let (svc, notifier) = service();
    (svc.with_audit(AuditSettings::new(config(people))), notifier)
}

async fn kinds(svc: &TestService) -> Vec<RecordKind> {
    let mut tx = svc.store.begin().await.unwrap();
    let rows = tx.audit_outbox(0, 1000).await.unwrap();
    tx.rollback().await.unwrap();
    rows.iter().map(|row| row.record.body.kind()).collect()
}

async fn chat(svc: &TestService) -> (UserId, UserId, ConversationId) {
    let (alice, bob) = (user(svc).await, user(svc).await);
    befriend(svc, alice, bob).await;
    let chat = svc.open_direct(alice, bob).await.unwrap();
    (alice, bob, chat)
}

/// The recording entries of a conversation, oldest first.
async fn recordings(svc: &TestService, conversation: ConversationId) -> Vec<(UserId, bool)> {
    let mut tx = svc.store.begin().await.unwrap();
    let entries = tx.entries_after(conversation, 0, 100, 0, 100).await;
    let entries = entries.unwrap();
    tx.rollback().await.unwrap();
    entries
        .iter()
        .filter(|entry| entry.kind == EntryKind::System)
        .filter_map(|entry| SystemEvent::decode(entry.body.as_deref()?))
        .filter_map(|event| match event {
            SystemEvent::AuditRecording {
                actor, recorded, ..
            } => Some((actor, recorded)),
            _ => None,
        })
        .collect()
}

fn told(notifier: &RecordingNotifier) -> Vec<(UserId, bool)> {
    flags_in(notifier.take())
}

/// The audit flags among `events`, by user.
fn flags_in(events: Vec<Event>) -> Vec<(UserId, bool)> {
    events
        .into_iter()
        .filter_map(|event| match event {
            Event::AuditFlags { user, audit, .. } => Some((user, audit.recorded)),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn an_opt_out_is_stored_recorded_and_tells_members_when_recording_stops() {
    let (svc, notifier) = audited(OptOutRule::Allowed);
    let (alice, bob, chat) = chat(&svc).await;
    assert_eq!(recordings(&svc, chat).await, [(alice, true)]);
    let opted = svc.set_audit_opt_out(alice, Some(true)).await.unwrap();
    assert_eq!(
        opted,
        AuditSelf {
            opt_out_available: true,
            opted_out: true,
            agent_actions: false,
            agent_arguments: false,
        }
    );
    notifier.take();
    svc.set_audit_opt_out(alice, Some(true)).await.unwrap();
    svc.set_audit_opt_out(bob, Some(true)).await.unwrap();

    let mut heard = told(&notifier);
    heard.sort();
    let mut expected = vec![(alice, false), (bob, false)];
    expected.sort();
    assert_eq!(heard, expected);
    assert_eq!(recordings(&svc, chat).await, [(alice, true), (bob, false)]);
    let opt_outs = kinds(&svc).await;
    let count = |kind| opt_outs.iter().filter(|one| **one == kind).count();
    assert_eq!(count(RecordKind::OptOutChanged), 2);
    assert_eq!(count(RecordKind::RecordingChanged), 2);
    assert_eq!(svc.set_audit_opt_out(bob, None).await.unwrap(), opted);
}

#[tokio::test]
async fn opting_out_is_refused_when_disallowed_or_off() {
    let (svc, _) = audited(OptOutRule::Disallowed);
    let alice = user(&svc).await;
    let refused = svc.set_audit_opt_out(alice, Some(true)).await;
    assert!(matches!(refused, Err(DomainError::NotAllowed)));
    let status = svc.audit_self(alice).await.unwrap().unwrap();
    assert!(!status.opt_out_available);
    assert!(kinds(&svc).await.is_empty());

    let (off, _) = service();
    let bob = user(&off).await;
    let refused = off.set_audit_opt_out(bob, None).await;
    assert!(matches!(refused, Err(DomainError::NotAvailable(_))));
    assert_eq!(off.audit_self(bob).await.unwrap(), None);
}

#[tokio::test]
async fn every_member_reads_the_same_disclosure_with_their_own_opt_out() {
    let (svc, _) = audited(OptOutRule::Allowed);
    let (alice, bob, chat) = chat(&svc).await;
    svc.set_audit_opt_out(bob, Some(true)).await.unwrap();
    let stranger = user(&svc).await;

    for (viewer, self_opted_out) in [(alice, false), (bob, true)] {
        let seen = svc.audit_disclosures(viewer, &[chat]).await.unwrap();
        let expected = AuditDisclosure {
            recorded: true,
            retention_days: 10,
            reason: AuditReason::MemberAudited,
            self_opted_out,
        };
        assert_eq!(seen.get(&chat), Some(&expected));
    }
    let unseen = svc.audit_disclosures(stranger, &[chat]).await.unwrap();
    assert!(unseen.is_empty());
    let pairs = svc.audit_pair_disclosures(bob, &[stranger]).await.unwrap();
    assert!(pairs[&stranger].recorded && pairs[&stranger].self_opted_out);
}

#[tokio::test]
async fn a_hide_that_finds_recording_started_tells_the_members() {
    let (svc, notifier) = service();
    let (alice, bob, chat) = chat(&svc).await;
    let svc = svc.with_audit(AuditSettings::new(config(OptOutRule::Allowed)));
    notifier.take();
    svc.hide_conversation(bob, chat).await.unwrap();

    let events = notifier.take();
    let mut members = vec![alice, bob];
    members.sort();
    let wake = Event::EntriesAvailable { users: members };
    assert!(events.contains(&wake), "the entry wakes both members");
    let mut heard = flags_in(events);
    heard.sort();
    let mut expected = vec![(alice, true), (bob, true)];
    expected.sort();
    assert_eq!(heard, expected);
    assert_eq!(recordings(&svc, chat).await, [(bob, true)]);
    svc.unhide_conversation(bob, chat).await.unwrap();
    assert_eq!(recordings(&svc, chat).await.len(), 1, "once");
}

#[tokio::test]
async fn a_send_that_shows_a_hidden_chat_again_tells_the_members_once() {
    let (svc, notifier) = service();
    let (alice, bob, chat) = chat(&svc).await;
    svc.hide_conversation(bob, chat).await.unwrap();
    let svc = svc.with_audit(AuditSettings::new(config(OptOutRule::Allowed)));
    notifier.take();
    let device = crate::ids::DeviceId::new();
    svc.register_device(device, alice).await.unwrap();
    let text = crate::send::SendText {
        sender: alice,
        device,
        conversation: chat,
        client_msg_id: crate::ids::ClientMsgId::new(),
        body: b"hello".to_vec(),
        client_ts: None,
    };
    svc.send_text(text).await.unwrap();

    assert_eq!(told(&notifier).len(), 2);
    let nobody = UserId(uuid::Uuid::nil());
    assert_eq!(recordings(&svc, chat).await, [(nobody, true)]);
}

#[tokio::test]
async fn leaving_until_everyone_left_is_opted_out_stops_recording() {
    let (svc, notifier) = audited(OptOutRule::Allowed);
    let (alice, bob, carol) = (user(&svc).await, user(&svc).await, user(&svc).await);
    befriend(&svc, alice, bob).await;
    befriend(&svc, alice, carol).await;
    let group = svc
        .create_group(alice, "Team", &[bob, carol])
        .await
        .unwrap();
    svc.set_audit_opt_out(alice, Some(true)).await.unwrap();
    svc.set_audit_opt_out(bob, Some(true)).await.unwrap();
    notifier.take();
    svc.leave_group(carol, group).await.unwrap();

    let mut heard = told(&notifier);
    heard.sort();
    let mut expected = vec![(alice, false), (bob, false)];
    expected.sort();
    assert_eq!(heard, expected);
    assert_eq!(
        recordings(&svc, group).await,
        [(alice, true), (carol, false)]
    );
    assert!(kinds(&svc).await.contains(&RecordKind::RecordingChanged));
}

#[tokio::test]
async fn turning_audit_off_tells_recorded_conversations_once() {
    let (svc, notifier) = audited(OptOutRule::Allowed);
    svc.register_audit_on().await.unwrap();
    assert_eq!(
        svc.check_audit_off(None).await.unwrap(),
        OffCheck::Never,
        "on"
    );
    let (alice, bob, chat) = chat(&svc).await;
    let (carol, dave) = (user(&svc).await, user(&svc).await);
    befriend(&svc, carol, dave).await;
    let group = svc.create_group(carol, "Gone", &[dave]).await.unwrap();
    svc.leave_group(dave, group).await.unwrap();
    svc.leave_group(carol, group).await.unwrap();
    let mut tx = svc.store.begin().await.unwrap();
    let recorded = super::RecordingState {
        recorded: true,
        snapshot_due: false,
    };
    tx.set_audit_recording(group, recorded, svc.now())
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let off = svc.with_audit(AuditSettings::new(AuditConfig::default()));
    let sweep = sweep_of(&off).await;
    notifier.take();
    assert_eq!(off.reconcile_audit_off(sweep).await.unwrap(), Swept::Done);
    let mut heard = told(&notifier);
    heard.sort();
    let mut expected = vec![(alice, false), (bob, false)];
    expected.sort();
    assert_eq!(heard, expected, "the closed group tells nobody");
    let nobody = UserId(uuid::Uuid::nil());
    assert_eq!(
        recordings(&off, chat).await,
        [(alice, true), (nobody, false)]
    );
    let clear = off.check_audit_off(Some(sweep.generation())).await.unwrap();
    assert_eq!(clear, OffCheck::Clear(sweep.generation()), "swept once");
    let on = off.with_audit(AuditSettings::new(config(OptOutRule::Allowed)));
    on.register_audit_on().await.unwrap();
    let off = on.with_audit(AuditSettings::new(AuditConfig::default()));
    let skipped = off.check_audit_off(Some(sweep.generation())).await.unwrap();
    assert_eq!(
        skipped,
        OffCheck::AuditOn,
        "a newer run with audit on is the latest"
    );
}

#[tokio::test]
async fn a_sweep_stops_once_audit_is_on_again_and_waits_for_recorded_ones() {
    let (svc, _) = audited(OptOutRule::Allowed);
    for _ in 0..3 {
        chat(&svc).await;
    }
    let settings = AuditSettings::new(config(OptOutRule::Allowed));
    let off = svc.with_audit(AuditSettings::new(AuditConfig::default()));
    let sweep = sweep_of(&off).await;
    assert_eq!(off.stop_recorded(sweep, 1).await.unwrap().told, 1);
    assert_eq!(off.finish_audit_sweep(sweep).await.unwrap(), Swept::Again);

    let on = off.with_audit(settings);
    on.register_audit_on().await.unwrap();
    let fenced = on.stop_recorded(sweep, 10).await.unwrap();
    assert_eq!((fenced.told, fenced.fenced), (0, true));
    assert_eq!(on.finish_audit_sweep(sweep).await.unwrap(), Swept::Fenced);
    assert_eq!(on.reconcile_audit_off(sweep).await.unwrap(), Swept::Fenced);
}

/// The sweep that a run with audit off claims at its first check.
async fn sweep_of(off: &TestService) -> super::AuditSweep {
    match off.check_audit_off(None).await.unwrap() {
        OffCheck::Sweep(sweep) => sweep,
        other => panic!("no sweep: {other:?}"),
    }
}
