//! Audit disclosure (A5, A6): what members are told about recording, their own opt-out,
//! and the `AuditRecording` entry of each change of a conversation's recording state.

use chrono::TimeDelta;
use push_audit::record::{ActorKind, Payload};
use push_audit::{AuditConfig, OptOutRule, Scope};
use push_domain::Redeem;
use push_domain::audit::{AuditDisclosure, AuditReason, AuditSelf, AuditTx};
use push_domain::{ConversationId, DomainError, EntryKind, Event, Store, SystemEvent, Tx, UserId};

use super::audit::{audited, enabled, every_record, payload, people_may_opt_out};
use super::audit_changes::reconfigured;
use super::audit_system::of_kind;
use crate::{Backend, Case, Person, World, case_list, entries_for, system_events};

const RETENTION: u32 = 30;

/// [`people_may_opt_out`], keeping records for [`RETENTION`] days.
pub(super) fn kept(mut config: AuditConfig) -> AuditConfig {
    config.retention.days = Some(i64::from(RETENTION));
    config
}

fn recorded(self_opted_out: bool) -> AuditDisclosure {
    AuditDisclosure {
        recorded: true,
        retention_days: RETENTION,
        reason: AuditReason::MemberAudited,
        self_opted_out,
    }
}

pub(super) fn entry(actor: UserId, recorded: bool, reason: AuditReason) -> Option<SystemEvent> {
    Some(SystemEvent::AuditRecording {
        actor,
        recorded,
        retention_days: RETENTION,
        reason,
    })
}

/// The `AuditRecording` entries of a conversation, as `person` syncs them.
pub(super) async fn recording_entries<S: Store>(
    world: &World<S>,
    person: &Person,
) -> Vec<SystemEvent> {
    let entries = world.svc.sync(person.device, 100).await.unwrap().entries;
    system_events(&entries)
        .into_iter()
        .flatten()
        .filter(|event| matches!(event, SystemEvent::AuditRecording { .. }))
        .collect()
}

/// The audit flags published since the last take, by user.
pub(super) fn flags<S>(world: &World<S>) -> Vec<(UserId, AuditDisclosure)> {
    world
        .notifier
        .take()
        .into_iter()
        .filter_map(|event| match event {
            Event::AuditFlags { user, audit, .. } => Some((user, audit)),
            _ => None,
        })
        .collect()
}

async fn disclosure<S: Store>(
    world: &World<S>,
    person: &Person,
    conversation: ConversationId,
) -> Option<AuditDisclosure> {
    let disclosed = world
        .svc
        .audit_disclosures(person.user, &[conversation])
        .await
        .unwrap();
    disclosed.get(&conversation).copied()
}

async fn every_member_sees_the_disclosure_opted_out_or_not<B: Backend>(backend: &B) {
    let world = audited(backend, kept(people_may_opt_out())).await;
    let (alice, bob, carol) = (
        world.person().await,
        world.person().await,
        world.person().await,
    );
    let group = world.group(&alice, &[&bob, &carol]).await;
    world
        .svc
        .set_audit_opt_out(bob.user, Some(true))
        .await
        .unwrap();

    for (person, opted_out) in [(&alice, false), (&bob, true), (&carol, false)] {
        assert_eq!(
            disclosure(&world, person, group).await,
            Some(recorded(opted_out))
        );
    }
    let stranger = world.person().await;
    assert_eq!(disclosure(&world, &stranger, group).await, None);
}

async fn a_new_chat_starts_with_its_recording_entry<B: Backend>(backend: &B) {
    let world = audited(backend, kept(enabled())).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;

    let woken = world.notifier.take();
    assert!(
        woken.contains(&entries_for(&[&alice, &bob])),
        "both sync the entry"
    );
    let entries = world.svc.sync(bob.device, 100).await.unwrap().entries;
    assert_eq!((entries[0].seq, entries[0].kind), (1, EntryKind::System));
    let started = entry(alice.user, true, AuditReason::MemberAudited);
    assert_eq!(system_events(&entries), [started]);
    assert_eq!(
        disclosure(&world, &alice, chat).await,
        Some(recorded(false))
    );
    let every = every_record(&world).await;
    let changed = of_kind(&every, "recording.changed");
    let Payload::RecordingChanged(change) = payload(changed[0]) else {
        panic!("not a recording record");
    };
    assert!(change.recorded && change.retention_days == RETENTION);
    assert_eq!(change.reason.as_str(), "member_audited");
    assert_eq!(changed[0].conversation_id, Some(chat.0));
    assert_eq!(changed[0].members_at_time.as_ref().map(Vec::len), Some(2));
}

async fn a_member_added_to_a_recorded_group_is_told<B: Backend>(backend: &B) {
    let world = audited(backend, kept(enabled())).await;
    let (alice, bob, carol) = (
        world.person().await,
        world.person().await,
        world.person().await,
    );
    let group = world.group(&alice, &[&bob]).await;
    let created = flags(&world);
    assert_eq!(created.len(), 2, "both founders hear the group is recorded");
    world.befriend(&alice, &carol).await;
    world.notifier.take();
    world
        .svc
        .add_members(alice.user, group, &[carol.user])
        .await
        .unwrap();

    assert_eq!(flags(&world), [(carol.user, recorded(false))]);
    let notice = entry(alice.user, true, AuditReason::MemberAudited).unwrap();
    assert_eq!(
        recording_entries(&world, &carol).await,
        [notice],
        "the add itself shows the notice, for clients without the flags too"
    );
}

async fn opting_out_is_recorded_and_everyone_opted_out_stops_recording<B: Backend>(backend: &B) {
    let world = audited(backend, kept(people_may_opt_out())).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    world.notifier.take();
    let status = world.svc.set_audit_opt_out(alice.user, Some(true)).await;
    let opted = AuditSelf {
        opt_out_available: true,
        opted_out: true,
        agent_actions: false,
        agent_arguments: false,
    };
    assert_eq!(status.unwrap(), opted);
    let only_alice = [(alice.user, recorded(true))];
    assert_eq!(
        flags(&world),
        only_alice,
        "bob is still audited: alice hears her own flag"
    );
    world
        .svc
        .set_audit_opt_out(alice.user, Some(true))
        .await
        .unwrap();
    world
        .svc
        .set_audit_opt_out(bob.user, Some(true))
        .await
        .unwrap();

    let stopped = AuditDisclosure {
        recorded: false,
        reason: AuditReason::AllOptedOut,
        ..recorded(true)
    };
    let mut told = flags(&world);
    told.sort_by_key(|(user, _)| *user);
    let mut expected = vec![(alice.user, stopped), (bob.user, stopped)];
    expected.sort_by_key(|(user, _)| *user);
    assert_eq!(told, expected);
    world
        .svc
        .set_audit_opt_out(bob.user, Some(false))
        .await
        .unwrap();
    assert_eq!(
        recording_entries(&world, &alice).await,
        [
            entry(alice.user, true, AuditReason::MemberAudited).unwrap(),
            entry(bob.user, false, AuditReason::AllOptedOut).unwrap(),
            entry(bob.user, true, AuditReason::MemberAudited).unwrap(),
        ]
    );
    let every = every_record(&world).await;
    let changes: Vec<(UserId, bool)> = of_kind(&every, "opt_out.changed")
        .into_iter()
        .map(|record| match payload(record) {
            Payload::OptOutChanged(change) => (UserId(change.subject), change.opted_out),
            other => panic!("not an opt-out record: {other:?}"),
        })
        .collect();
    let once_each = [(alice.user, true), (bob.user, true), (bob.user, false)];
    assert_eq!(changes, once_each, "a repeated choice changes nothing");
    assert_eq!(disclosure(&world, &alice, chat).await, Some(recorded(true)));
}

async fn opting_out_is_refused_where_it_is_disallowed<B: Backend>(backend: &B) {
    let world = audited(backend, kept(enabled())).await;
    let (owner, person) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&owner, &person).await;
    for choice in [true, false] {
        let refused = world.svc.set_audit_opt_out(person.user, Some(choice)).await;
        assert!(matches!(refused, Err(DomainError::NotAllowed)));
    }
    let status = world
        .svc
        .set_audit_opt_out(person.user, None)
        .await
        .unwrap();
    assert!(!status.opt_out_available && !status.opted_out);
    assert_eq!(
        world.svc.audit_self(person.user).await.unwrap(),
        Some(status)
    );

    let allowed = AuditConfig {
        opt_out: push_audit::OptOut {
            people: OptOutRule::Allowed,
            agents: OptOutRule::Allowed,
        },
        ..kept(enabled())
    };
    let world = reconfigured(world, allowed);
    let agent = world.agent(&owner).await;
    let refused = world.svc.set_audit_opt_out(agent.user, Some(true)).await;
    assert!(
        matches!(refused, Err(DomainError::NotAllowed)),
        "its owner decides"
    );
    let every = every_record(&world).await;
    assert!(
        of_kind(&every, "opt_out.changed").is_empty(),
        "nothing changed"
    );
    assert_eq!(
        disclosure(&world, &person, chat).await,
        Some(recorded(false))
    );
}

async fn turning_audit_on_adds_the_entry_once_at_the_next_send<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    world.send(&alice, chat, "before").await;
    let world = reconfigured(world, kept(enabled()));
    world.notifier.take();
    world.send(&bob, chat, "after").await;
    world.send(&alice, chat, "again").await;

    let entries = world.svc.sync(alice.device, 100).await.unwrap().entries;
    let started = entry(UserId(uuid::Uuid::nil()), true, AuditReason::MemberAudited);
    let events = system_events(&entries);
    assert_eq!(
        events,
        [None, None, started, None],
        "after the first send only"
    );
    let told: Vec<UserId> = flags(&world).into_iter().map(|(user, _)| user).collect();
    assert_eq!(told.len(), 2);
    let every = every_record(&world).await;
    let changed = of_kind(&every, "recording.changed");
    assert_eq!(
        changed[0].actor.kind,
        ActorKind::Service,
        "the settings changed"
    );
}

async fn scope_agents_tells_why_a_chat_of_people_is_not_recorded<B: Backend>(backend: &B) {
    let config = AuditConfig {
        scope: Scope::Agents,
        ..kept(enabled())
    };
    let world = audited(backend, config).await;
    let (owner, friend) = (world.person().await, world.person().await);
    let people = world.direct_chat(&owner, &friend).await;
    let agent = world.agent(&owner).await;

    let seen = disclosure(&world, &owner, people).await.unwrap();
    assert_eq!((seen.recorded, seen.reason), (false, AuditReason::NoAgent));
    assert_eq!(recording_entries(&world, &friend).await, []);
    let pairs = world
        .svc
        .audit_pair_disclosures(owner.user, &[agent.user, friend.user])
        .await
        .unwrap();
    assert_eq!(pairs[&agent.user], recorded(false));
    assert!(!pairs[&friend.user].recorded);
}

async fn audit_off_discloses_nothing_and_adds_no_entry<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    world.send(&alice, chat, "hello").await;
    let refused = world.svc.set_audit_opt_out(alice.user, Some(true)).await;

    assert!(matches!(refused, Err(DomainError::NotAvailable(_))));
    assert_eq!(world.svc.audit_self(alice.user).await.unwrap(), None);
    assert_eq!(disclosure(&world, &alice, chat).await, None);
    let peers = [bob.user];
    let pairs = world.svc.audit_pair_disclosures(alice.user, &peers).await;
    assert!(pairs.unwrap().is_empty());
    assert_eq!(recording_entries(&world, &bob).await, []);
    assert!(flags(&world).is_empty());
    assert!(
        every_record(&world).await.is_empty(),
        "the raw outbox is empty"
    );
}

/// The view flags of every member of a direct conversation, read in one go.
async fn member_views_hold_each_members_flags<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    world.svc.hide_conversation(bob.user, chat).await.unwrap();
    world.svc.user_deleted(alice.user).await.unwrap();

    let mut tx = world.store.begin().await.unwrap();
    let views = tx.audit_member_views(chat).await.unwrap();
    tx.rollback().await.unwrap();
    let view = |user| views.iter().find(|view| view.user == user).copied();
    let bobs = view(bob.user).unwrap();
    assert!(bobs.hidden && bobs.peer_deleted);
    let alices = view(alice.user).unwrap();
    assert!(!alices.hidden && !alices.peer_deleted);
    assert_eq!(views.len(), 2);
}

/// A redeem that confirms a notice which changed since is refused and changes nothing; one
/// that confirms the current notice, or confirms none, redeems.
async fn a_redeem_confirming_an_outdated_notice_changes_nothing<B: Backend>(backend: &B) {
    let world = audited(backend, kept(people_may_opt_out())).await;
    let (alice, carol, dave) = (
        world.person().await,
        world.person().await,
        world.person().await,
    );
    for person in [&alice, &carol] {
        world
            .svc
            .set_audit_opt_out(person.user, Some(true))
            .await
            .unwrap();
    }
    let code = world.svc.create_invite(alice.user, TimeDelta::days(1), 2);
    let code = code.await.unwrap().code;
    let seen = world
        .svc
        .audit_pair_disclosures(carol.user, &[alice.user])
        .await;
    assert!(
        !seen.unwrap()[&alice.user].recorded,
        "the preview says not recorded"
    );
    world
        .svc
        .set_audit_opt_out(alice.user, Some(false))
        .await
        .unwrap();

    let refused = world
        .svc
        .redeem_invite_seen(carol.user, &code, Some(false))
        .await;
    let Ok(Redeem::NoticeChanged(now)) = refused else {
        panic!("redeemed against an outdated notice: {refused:?}");
    };
    assert!(now.recorded && now.self_opted_out);
    assert!(
        world
            .svc
            .list_contacts(carol.user)
            .await
            .unwrap()
            .is_empty()
    );
    let redeemed = world
        .svc
        .redeem_invite_seen(carol.user, &code, Some(true))
        .await;
    assert_eq!(redeemed, Ok(Redeem::Contact(alice.user)));
    let old_client = world.svc.redeem_invite_seen(dave.user, &code, None).await;
    assert_eq!(
        old_client,
        Ok(Redeem::Contact(alice.user)),
        "both uses were left"
    );
}

pub(crate) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        every_member_sees_the_disclosure_opted_out_or_not,
        a_new_chat_starts_with_its_recording_entry,
        a_member_added_to_a_recorded_group_is_told,
        opting_out_is_recorded_and_everyone_opted_out_stops_recording,
        opting_out_is_refused_where_it_is_disallowed,
        turning_audit_on_adds_the_entry_once_at_the_next_send,
        scope_agents_tells_why_a_chat_of_people_is_not_recorded,
        audit_off_discloses_nothing_and_adds_no_entry,
        member_views_hold_each_members_flags,
        a_redeem_confirming_an_outdated_notice_changes_nothing,
    ]
}
