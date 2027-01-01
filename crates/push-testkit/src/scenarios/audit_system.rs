//! The audit trail's system family: conversations, membership, hiding and contacts.

use push_audit::record::system::{
    ContactChange, ContactChanged, ConversationCreated, ConversationKind, Decider,
    MembershipChange, MembershipChanged,
};
use push_audit::record::{AuditRecord, Payload};
use push_audit::{AuditConfig, Content, EventFamily, Scope};
use push_domain::{AgentPolicy, DomainError, Role, Store, Tx, UserId};

use super::audit::{audited, enabled, payload, records};
use super::audit_changes::kinds;
use crate::{Backend, Case, Person, World, case_list};

/// Audit on for the system family only.
pub(super) fn system_only() -> AuditConfig {
    AuditConfig {
        include: vec![EventFamily::System],
        ..enabled()
    }
}

/// The records of the given kind, in order.
pub(super) fn of_kind<'records>(
    records: &'records [AuditRecord],
    kind: &str,
) -> Vec<&'records AuditRecord> {
    records
        .iter()
        .filter(|record| record.body.kind().as_str() == kind)
        .collect()
}

fn membership(record: &AuditRecord) -> &MembershipChanged {
    match payload(record) {
        Payload::MembershipChanged(changed) => changed,
        other => panic!("not a membership record: {other:?}"),
    }
}

/// The member ids a record lists, sorted.
fn listed(record: &AuditRecord) -> Vec<uuid::Uuid> {
    let mut ids: Vec<_> = record
        .members_at_time
        .as_ref()
        .expect("the record lists the members")
        .iter()
        .map(|member| member.id)
        .collect();
    ids.sort();
    ids
}

fn ids(people: &[&Person]) -> Vec<uuid::Uuid> {
    let mut ids: Vec<_> = people.iter().map(|person| person.user.0).collect();
    ids.sort();
    ids
}

async fn group_changes_are_recorded_with_the_members_after_each<B: Backend>(backend: &B) {
    let world = audited(backend, system_only()).await;
    let (alice, bob, carol) = (
        world.person().await,
        world.person().await,
        world.person().await,
    );
    let group = world.group(&alice, &[&bob]).await;
    world.befriend(&alice, &carol).await;
    let svc = &world.svc;
    svc.add_members(alice.user, group, &[carol.user])
        .await
        .unwrap();
    svc.rename_group(alice.user, group, "Renamed")
        .await
        .unwrap();
    svc.set_role(alice.user, group, bob.user, Role::Admin)
        .await
        .unwrap();
    svc.remove_member(alice.user, group, bob.user)
        .await
        .unwrap();
    svc.leave_group(alice.user, group).await.unwrap();

    let records: Vec<AuditRecord> = records(&world)
        .await
        .into_iter()
        .filter(|record| record.conversation_id == Some(group.0))
        .collect();
    assert_eq!(
        kinds(&records),
        [
            "conversation.created",
            "membership.changed",
            "conversation.renamed",
            "membership.changed",
            "membership.changed",
            "membership.changed",
            "membership.changed",
        ]
    );
    let Payload::ConversationCreated(created) = payload(&records[0]) else {
        panic!("not a creation record");
    };
    assert_eq!(
        *created,
        ConversationCreated {
            conversation_kind: ConversationKind::Group,
            title: Some("Group".into()),
        }
    );
    assert_eq!(listed(&records[0]), ids(&[&alice, &bob]));
    assert_eq!(records[2].members_at_time, None, "a rename lists nobody");
    let added = membership(&records[1]);
    assert_eq!(
        (added.change, &added.members),
        (MembershipChange::Added, &vec![carol.user.0])
    );
    assert_eq!(listed(&records[1]), ids(&[&alice, &bob, &carol]));
    assert_eq!(membership(&records[3]).role.as_deref(), Some("admin"));
    let removed = membership(&records[4]);
    assert_eq!(removed.change, MembershipChange::Removed);
    assert_eq!(listed(&records[4]), ids(&[&alice, &carol]));
    assert_eq!(records[4].actor.id, alice.user.0);
    let left = membership(&records[5]);
    assert_eq!(
        (left.change, records[5].actor.id),
        (MembershipChange::Left, alice.user.0)
    );
    let promoted = membership(&records[6]);
    assert_eq!(
        (promoted.change, &promoted.members),
        (MembershipChange::RoleChanged, &vec![carol.user.0])
    );
    for record in &records[5..] {
        assert_eq!(listed(record), ids(&[&carol]), "after the change");
    }
}

async fn a_direct_chat_and_its_hiding_are_recorded<B: Backend>(backend: &B) {
    let world = audited(backend, system_only()).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    world.svc.hide_conversation(bob.user, chat).await.unwrap();
    world.svc.hide_conversation(bob.user, chat).await.unwrap();
    world.svc.unhide_conversation(bob.user, chat).await.unwrap();

    let records = records(&world).await;
    let created = of_kind(&records, "conversation.created");
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].actor.id, alice.user.0);
    assert_eq!(listed(created[0]), ids(&[&alice, &bob]));
    let hidden: Vec<(uuid::Uuid, bool)> = of_kind(&records, "conversation.hidden")
        .iter()
        .map(|record| match payload(record) {
            Payload::ConversationHidden(hidden) => (record.actor.id, hidden.hidden),
            other => panic!("not a hide record: {other:?}"),
        })
        .collect();
    assert_eq!(
        hidden,
        [(bob.user.0, true), (bob.user.0, false)],
        "hiding twice changes nothing the second time"
    );
}

/// Who took each recorded contact step, and the step.
pub(super) fn contact_steps(records: &[AuditRecord]) -> Vec<(UserId, ContactChanged)> {
    of_kind(records, "contact.changed")
        .into_iter()
        .map(|record| match payload(record) {
            Payload::ContactChanged(changed) => (UserId(record.actor.id), changed.clone()),
            other => panic!("not a contact record: {other:?}"),
        })
        .collect()
}

pub(super) fn step(
    change: ContactChange,
    peer: &Person,
    decided_by: Option<Decider>,
) -> ContactChanged {
    ContactChanged {
        peer: peer.user.0,
        change,
        decided_by,
        automatic: false,
        invite_id: None,
    }
}

async fn contact_requests_and_decisions_are_recorded<B: Backend>(backend: &B) {
    let world = audited(backend, system_only()).await;
    let (alice, bob, carol) = (
        world.person().await,
        world.person().await,
        world.person().await,
    );
    let svc = &world.svc;
    world.befriend(&alice, &bob).await;
    svc.contact_request(alice.user, bob.user).await.unwrap();
    svc.contact_request(carol.user, alice.user).await.unwrap();
    svc.contact_decline(alice.user, carol.user).await.unwrap();
    svc.contact_block(alice.user, carol.user).await.unwrap();
    svc.contact_unblock(alice.user, carol.user).await.unwrap();
    let invite = svc
        .create_invite(carol.user, chrono::TimeDelta::hours(1), 1)
        .await
        .unwrap();
    svc.redeem_invite(alice.user, &invite.code).await.unwrap();

    use ContactChange::{Accepted, Blocked, Declined, Requested, Unblocked};
    let mut steps = contact_steps(&records(&world).await);
    assert!(
        steps[6].1.invite_id.take().is_some(),
        "the invite was the consent"
    );
    assert_eq!(
        steps,
        [
            (alice.user, step(Requested, &bob, None)),
            (bob.user, step(Accepted, &alice, None)),
            (carol.user, step(Requested, &alice, None)),
            (alice.user, step(Declined, &carol, None)),
            (alice.user, step(Blocked, &carol, None)),
            (alice.user, step(Unblocked, &carol, None)),
            (alice.user, step(Accepted, &carol, None)),
        ],
        "a request between contacts changes nothing"
    );
}

async fn each_refused_request_to_a_blocker_is_recorded<B: Backend>(backend: &B) {
    let world = audited(backend, system_only()).await;
    let (alice, carol) = (world.person().await, world.person().await);
    let svc = &world.svc;
    svc.contact_block(alice.user, carol.user).await.unwrap();
    for _ in 0..2 {
        let refused = svc.contact_request(carol.user, alice.user).await;
        assert_eq!(refused, Err(DomainError::ContactUnavailable));
    }

    let requested: Vec<_> = contact_steps(&records(&world).await)
        .into_iter()
        .filter(|(_, step)| step.change == ContactChange::Requested)
        .collect();
    assert_eq!(requested.len(), 2, "each attempt was refused");
}

async fn a_block_that_the_owner_takes_over_is_recorded_once<B: Backend>(backend: &B) {
    let world = audited(backend, system_only()).await;
    let owner = world.person().await;
    let agent = world.agent(&owner).await;
    let peer = world.person().await;
    let svc = &world.svc;
    svc.contact_block(agent.user, peer.user).await.unwrap();
    let block = push_domain::OwnerAction::Block;
    for _ in 0..2 {
        svc.resolve_request(owner.user, agent.user, peer.user, block)
            .await
            .unwrap();
    }
    let lifted = svc.contact_unblock(agent.user, peer.user).await;
    assert_eq!(lifted, Err(DomainError::OwnerDecides));
    let blocked = |decided_by| step(ContactChange::Blocked, &peer, decided_by);
    assert_eq!(
        contact_steps(&records(&world).await),
        [
            (agent.user, blocked(None)),
            (agent.user, blocked(Some(Decider::Owner))),
        ]
    );
}

async fn an_agents_policy_and_its_owner_decide_its_requests<B: Backend>(backend: &B) {
    let world = audited(backend, system_only()).await;
    let owner = world.person().await;
    let agent = world.agent(&owner).await;
    let (asker, stranger, blocked) = (
        world.person().await,
        world.person().await,
        world.person().await,
    );
    let svc = &world.svc;
    svc.contact_request(asker.user, agent.user).await.unwrap();
    let approve = push_domain::OwnerAction::Approve;
    svc.resolve_request(owner.user, agent.user, asker.user, approve)
        .await
        .unwrap();
    svc.set_agent_policy(owner.user, agent.user, AgentPolicy::AutoAny)
        .await
        .unwrap();
    svc.contact_request(stranger.user, agent.user)
        .await
        .unwrap();
    svc.set_agent_policy(owner.user, agent.user, AgentPolicy::RefuseAll)
        .await
        .unwrap();
    let refused = svc.contact_request(blocked.user, agent.user).await;
    assert_eq!(refused, Err(DomainError::ContactUnavailable));
    svc.remove_agent_contact(owner.user, agent.user, stranger.user)
        .await
        .unwrap();

    use ContactChange::{Accepted, Declined, Removed, Requested};
    let steps = contact_steps(&records(&world).await);
    let (by_owner, by_policy) = (Some(Decider::Owner), Some(Decider::Policy));
    assert_eq!(
        steps,
        [
            (asker.user, step(Requested, &agent, None)),
            (agent.user, step(Accepted, &asker, by_owner)),
            (stranger.user, step(Requested, &agent, None)),
            (agent.user, step(Accepted, &stranger, by_policy)),
            (blocked.user, step(Requested, &agent, None)),
            (agent.user, step(Declined, &blocked, by_policy)),
            (agent.user, step(Removed, &stranger, by_owner)),
        ]
    );
}

async fn metadata_settings_leave_titles_out<B: Backend>(backend: &B) {
    let config = AuditConfig {
        content: Content::Metadata,
        attachments: push_audit::AttachmentMode::Metadata,
        ..system_only()
    };
    let world = audited(backend, config).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let group = world.group(&alice, &[&bob]).await;
    world
        .svc
        .rename_group(alice.user, group, "Private plans")
        .await
        .unwrap();

    let records = records(&world).await;
    let titled: Vec<bool> = records
        .iter()
        .filter_map(|record| match payload(record) {
            Payload::ConversationCreated(created) => Some(created.title.is_some()),
            Payload::ConversationRenamed(renamed) => Some(renamed.title.is_some()),
            _ => None,
        })
        .collect();
    assert_eq!(titled, [false, false]);
}

async fn the_rule_decides_system_records_too<B: Backend>(backend: &B) {
    let config = AuditConfig {
        scope: Scope::Agents,
        ..system_only()
    };
    let world = audited(backend, config).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let people = world.group(&alice, &[&bob]).await;
    let agent = world.agent(&alice).await;
    let with_agent = world
        .svc
        .create_group(alice.user, "Agents", &[agent.user])
        .await
        .unwrap();

    let records = records(&world).await;
    let created: Vec<_> = of_kind(&records, "conversation.created")
        .iter()
        .map(|record| record.conversation_id)
        .collect();
    assert_eq!(created, [Some(with_agent.0)]);
    assert!(
        records
            .iter()
            .all(|record| record.conversation_id != Some(people.0)),
        "a group of people is not recorded with scope agents"
    );
    assert_eq!(contact_steps(&records).len(), 0, "people only");
}

async fn a_membership_change_left_out_lists_the_members_on_the_next_record<B: Backend>(
    backend: &B,
) {
    let world = audited(backend, enabled()).await;
    let (alice, bob, carol) = (
        world.person().await,
        world.person().await,
        world.person().await,
    );
    let group = world.group(&alice, &[&bob]).await;
    world.send(&alice, group, "first").await;
    world.befriend(&alice, &carol).await;
    world
        .svc
        .add_members(alice.user, group, &[carol.user])
        .await
        .unwrap();
    world.send(&bob, group, "second").await;
    world.send(&bob, group, "third").await;

    let records = records(&world).await;
    assert_eq!(kinds(&records), ["message.sent"; 3]);
    assert_eq!(listed(&records[1]), ids(&[&alice, &bob, &carol]));
    assert_eq!(records[2].members_at_time, None);
}

async fn audit_turned_off_records_no_system_change<B: Backend>(backend: &B) {
    let world = audited(backend, AuditConfig::default()).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let group = world.group(&alice, &[&bob]).await;
    let chat = world.svc.open_direct(alice.user, bob.user).await.unwrap();
    world.svc.hide_conversation(bob.user, chat).await.unwrap();
    world.svc.leave_group(bob.user, group).await.unwrap();
    let agent = world.agent(&alice).await;
    world.svc.user_deleted(agent.user).await.unwrap();

    assert!(records(&world).await.is_empty());
    assert_eq!(recorded_conversations(&world, &[group, chat]).await, 0);
}

/// How many of the conversations have a recording state.
async fn recorded_conversations<S: Store>(
    world: &World<S>,
    conversations: &[push_domain::ConversationId],
) -> usize {
    use push_domain::audit::AuditTx;
    let mut tx = world.store.begin().await.unwrap();
    let mut count = 0;
    for conversation in conversations {
        count += usize::from(tx.audit_recording(*conversation).await.unwrap().is_some());
    }
    tx.rollback().await.unwrap();
    count
}

pub(crate) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        group_changes_are_recorded_with_the_members_after_each,
        a_direct_chat_and_its_hiding_are_recorded,
        contact_requests_and_decisions_are_recorded,
        each_refused_request_to_a_blocker_is_recorded,
        a_block_that_the_owner_takes_over_is_recorded_once,
        an_agents_policy_and_its_owner_decide_its_requests,
        metadata_settings_leave_titles_out,
        the_rule_decides_system_records_too,
        a_membership_change_left_out_lists_the_members_on_the_next_record,
        audit_turned_off_records_no_system_change,
    ]
}
