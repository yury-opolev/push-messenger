//! The audit trail's records of who allowed what, of identity and of calls: policies,
//! held actions, enrolments, deleted accounts and call metadata.

use push_audit::record::chat::{CallDirection, CallEnded};
use push_audit::record::system::{
    AccountDeleted, AgentEnrolled, Decision, HeldActionDecided, PolicyChanged, PolicyName,
};
use push_audit::record::{ActorKind, AuditRecord, Payload, Timestamp};
use push_audit::{AuditConfig, EventFamily, Label, OptOutRule, Scope};
use push_domain::calls::{CallHistoryRow, EndReason, ended_rows};
use push_domain::{
    AgentOwnerTx, AgentPolicy, DomainError, InboundPolicy, OutgoingPolicy, OutgoingPolicyChange,
    Store, Tx,
};
use uuid::Uuid;

use super::audit::{audited, enabled, opt_out, payload, people_may_opt_out, records};
use super::audit_changes::reconfigured;
use super::audit_system::{of_kind, system_only};
use crate::{Backend, Case, Person, World, case_list};

fn policies(records: &[AuditRecord]) -> Vec<(&PolicyChanged, Option<&String>)> {
    of_kind(records, "policy.changed")
        .into_iter()
        .map(|record| match payload(record) {
            Payload::PolicyChanged(changed) => (changed, record.policy_version.as_ref()),
            other => panic!("not a policy record: {other:?}"),
        })
        .collect()
}

async fn an_owners_policy_changes_are_recorded_with_their_versions<B: Backend>(backend: &B) {
    let world = audited(backend, system_only()).await;
    let owner = world.person().await;
    let agent = world.agent(&owner).await;
    let svc = &world.svc;
    for policy in [AgentPolicy::AutoAny, AgentPolicy::AutoAny, AgentPolicy::Ask] {
        svc.set_agent_policy(owner.user, agent.user, policy)
            .await
            .unwrap();
    }
    svc.set_inbound_policy(owner.user, agent.user, InboundPolicy::Contacts)
        .await
        .unwrap();
    let change = OutgoingPolicyChange {
        requests: Some(OutgoingPolicy::Allowed),
        calls: Some(OutgoingPolicy::Ask),
        ..OutgoingPolicyChange::default()
    };
    svc.set_outgoing_policy(owner.user, agent.user, change)
        .await
        .unwrap();
    svc.set_outgoing_policy(owner.user, agent.user, change)
        .await
        .unwrap();

    let records = records(&world).await;
    let changes = policies(&records);
    let values: Vec<(PolicyName, &str)> = changes
        .iter()
        .map(|(changed, _)| (changed.policy, changed.value.as_str()))
        .collect();
    assert_eq!(
        values,
        [
            (PolicyName::Connection, "auto_any"),
            (PolicyName::Connection, "ask"),
            (PolicyName::Inbound, "contacts"),
            (
                PolicyName::Outgoing,
                "requests:allowed/chats:ask/groups:off"
            ),
            (PolicyName::Calls, "ask"),
        ],
        "setting the policy in force again is not recorded"
    );
    for (changed, version) in &changes {
        assert_eq!(changed.subject, agent.user.0);
        assert_eq!(*version, Some(&changed.policy_version));
    }
    assert_ne!(changes[0].0.policy_version, changes[1].0.policy_version);
    for record in of_kind(&records, "policy.changed") {
        assert_eq!(
            (record.actor.id, record.actor.kind),
            (owner.user.0, ActorKind::Person)
        );
    }
}

/// The id of the action that `result` waits for.
fn waiting<T: std::fmt::Debug>(result: Result<T, DomainError>) -> Uuid {
    match result {
        Err(DomainError::WaitingForOwner { action_id }) => action_id,
        other => panic!("expected to wait for the owner, got {other:?}"),
    }
}

async fn held_actions_record_who_decided<B: Backend>(backend: &B) {
    let world = audited(backend, system_only()).await;
    let owner = world.person().await;
    let agent = world.agent(&owner).await;
    let (first, second) = (world.person().await, world.person().await);
    let svc = &world.svc;
    let approved = waiting(svc.contact_request(agent.user, first.user).await);
    let declined = waiting(svc.contact_request(agent.user, second.user).await);
    svc.approve_outgoing(owner.user, agent.user, approved)
        .await
        .unwrap();
    svc.decline_outgoing(owner.user, agent.user, declined)
        .await
        .unwrap();

    let records = records(&world).await;
    let decided: Vec<(&AuditRecord, &HeldActionDecided)> = of_kind(&records, "held_action.decided")
        .into_iter()
        .map(|record| match payload(record) {
            Payload::HeldActionDecided(decided) => (record, decided),
            other => panic!("not a decision record: {other:?}"),
        })
        .collect();
    let expected = |action_id, decision| HeldActionDecided {
        action_id,
        decision,
        approver: owner.user.0,
    };
    assert_eq!(*decided[0].1, expected(approved, Decision::Approved));
    assert_eq!(*decided[1].1, expected(declined, Decision::Declined));
    let actor = &decided[0].0.actor;
    assert_eq!(
        (actor.id, actor.kind, actor.owner_id),
        (agent.user.0, ActorKind::Agent, Some(owner.user.0))
    );
    assert_eq!(
        of_kind(&records, "contact.changed").len(),
        1,
        "only the approved request was sent"
    );
}

async fn an_enrolment_names_the_agent_and_its_owner<B: Backend>(backend: &B) {
    let world = audited(backend, system_only()).await;
    let owner = world.person().await;
    let agent = world.agent(&owner).await;
    world
        .svc
        .enroll_agent(owner.user, agent.user)
        .await
        .unwrap();

    let records = records(&world).await;
    let enrolled = of_kind(&records, "agent.enrolled");
    assert_eq!(
        enrolled.len(),
        1,
        "a replayed enrolment is not recorded again"
    );
    assert_eq!(
        *payload(enrolled[0]),
        Payload::AgentEnrolled(AgentEnrolled {
            agent: agent.user.0,
            owner: owner.user.0,
            key_thumbprint: None,
            computer_id: None,
        })
    );
    assert_eq!(enrolled[0].actor.id, owner.user.0);
}

async fn the_records_of_a_session_agent_name_its_computer<B: Backend>(backend: &B) {
    let config = AuditConfig {
        include: vec![EventFamily::Messages, EventFamily::System],
        ..enabled()
    };
    let world = audited(backend, config).await;
    let owner = world.person().await;
    let agent = world.session_agent(&owner).await;
    let mut tx = world.store.begin().await.unwrap();
    let computer = tx.session_computer(agent.user).await.unwrap().unwrap();
    tx.rollback().await.unwrap();
    let chat = world.svc.open_direct(agent.user, owner.user).await.unwrap();
    world.send(&agent, chat, "Done.").await;
    world.send(&owner, chat, "Go on.").await;

    let records = records(&world).await;
    let Payload::AgentEnrolled(enrolled) = payload(of_kind(&records, "agent.enrolled")[0]) else {
        panic!("not an enrolment");
    };
    assert_eq!(enrolled.computer_id, Some(computer.0));
    let sent = of_kind(&records, "message.sent");
    let computers: Vec<_> = sent.iter().map(|record| record.actor.computer_id).collect();
    assert_eq!(computers, [Some(computer.0), None]);
}

fn deleted(records: &[AuditRecord]) -> Vec<&AccountDeleted> {
    of_kind(records, "account.deleted")
        .into_iter()
        .map(|record| match payload(record) {
            Payload::AccountDeleted(deleted) => {
                assert_eq!(record.actor.kind, ActorKind::Service);
                deleted
            }
            other => panic!("not a deletion record: {other:?}"),
        })
        .collect()
}

async fn account_deletion_keeps_queued_records_and_names_the_account<B: Backend>(backend: &B) {
    let config = AuditConfig {
        include: vec![EventFamily::Messages, EventFamily::System],
        ..enabled()
    };
    let world = audited(backend, config).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let chat = world.direct_chat(&alice, &bob).await;
    world.send(&alice, chat, "kept").await;
    let agent = world.agent(&bob).await;
    let before = records(&world).await;
    world.svc.user_deleted(alice.user).await.unwrap();
    world.svc.user_deleted(alice.user).await.unwrap();
    world.svc.user_deleted(agent.user).await.unwrap();

    let after = records(&world).await;
    assert_eq!(after[..before.len()], before[..], "queued records stay");
    let person = AccountDeleted {
        account: alice.user.0,
        account_kind: ActorKind::Person,
        owner: None,
    };
    let bot = AccountDeleted {
        account: agent.user.0,
        account_kind: ActorKind::Agent,
        owner: Some(bob.user.0),
    };
    assert_eq!(deleted(&after), [&person, &bot], "a replay is not recorded");
}

async fn every_deletion_is_marked_while_audit_is_on<B: Backend>(backend: &B) {
    let mut config = AuditConfig {
        scope: Scope::Agents,
        include: vec![EventFamily::Messages],
        ..enabled()
    };
    config.opt_out.agents = OptOutRule::Allowed;
    let world = audited(backend, config).await;
    let (owner, person) = (world.person().await, world.person().await);
    let agent = world.agent(&owner).await;
    opt_out(&world, &agent).await;
    world.svc.user_deleted(person.user).await.unwrap();
    world.svc.user_deleted(agent.user).await.unwrap();

    let records = records(&world).await;
    let accounts: Vec<_> = deleted(&records)
        .iter()
        .map(|deleted| (deleted.account, deleted.account_kind))
        .collect();
    assert_eq!(
        accounts,
        [
            (person.user.0, ActorKind::Person),
            (agent.user.0, ActorKind::Agent)
        ],
        "a deletion is a retention marker, whatever the scope, opt-outs and include say"
    );
}

async fn a_deletion_replayed_after_audit_turned_on_is_marked<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let person = world.person().await;
    world.svc.user_deleted(person.user).await.unwrap();
    let world = reconfigured(world, system_only());
    world.svc.user_deleted(person.user).await.unwrap();
    world.svc.user_deleted(person.user).await.unwrap();

    assert_eq!(deleted(&records(&world).await).len(), 1);
}

async fn a_replayed_deletion_keeps_the_time_chat_learned_of_it<B: Backend>(backend: &B) {
    let world = audited(backend, system_only()).await;
    let person = world.person().await;
    let world = reconfigured(world, AuditConfig::default());
    let deleted_at = world.svc.now();
    world.svc.user_deleted(person.user).await.unwrap();
    world.clock.advance(chrono::TimeDelta::days(1));
    let world = reconfigured(world, system_only());
    world.svc.user_deleted(person.user).await.unwrap();

    let records = records(&world).await;
    let marker = of_kind(&records, "account.deleted");
    assert_eq!(marker.len(), 1);
    assert_eq!(marker[0].occurred_at, Timestamp(deleted_at));
}

fn call_rows(caller: &Person, callee: &Person, outcome: EndReason) -> Vec<CallHistoryRow> {
    ended_rows(
        Uuid::now_v7(),
        caller.user,
        callee.user,
        1_000,
        (outcome == EndReason::Completed).then_some(2_000),
        62_500,
        outcome,
        false,
    )
}

fn calls(records: &[AuditRecord]) -> Vec<(&AuditRecord, &CallEnded)> {
    records
        .iter()
        .filter_map(|record| match payload(record) {
            Payload::CallEnded(call) => Some((record, call)),
            _ => None,
        })
        .collect()
}

async fn a_call_is_recorded_once_as_metadata<B: Backend>(backend: &B) {
    let config = AuditConfig {
        include: vec![EventFamily::Calls],
        ..enabled()
    };
    let world = audited(backend, config).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let answered = call_rows(&alice, &bob, EndReason::Completed);
    world.svc.record_call(&answered).await.unwrap();
    world.svc.record_call(&answered).await.unwrap();
    let unreachable = call_rows(&bob, &alice, EndReason::Unreachable);
    world.svc.record_call(&unreachable).await.unwrap();

    let records = records(&world).await;
    let calls = calls(&records);
    assert_eq!(
        calls.len(),
        2,
        "one record for each call, written again or not"
    );
    let (record, call) = calls[0];
    assert_eq!(record.actor.id, alice.user.0);
    assert_eq!(record.occurred_at, Timestamp(answered[0].ended_at));
    let expected = CallEnded {
        call_id: answered[0].call_id,
        peer: bob.user.0,
        direction: CallDirection::Outgoing,
        started_at: Timestamp(answered[0].started_at),
        answered_at: answered[0].answered_at.map(Timestamp),
        ended_at: Timestamp(answered[0].ended_at),
        duration_s: 60,
        outcome: Label::parse("completed").unwrap(),
        started_by_agent: false,
    };
    assert_eq!(*call, expected);
    assert_eq!(calls[1].1.outcome.as_str(), "unreachable");
    assert_eq!(calls[1].0.actor.id, bob.user.0);
}

async fn a_caller_row_twice_in_one_batch_is_recorded_once<B: Backend>(backend: &B) {
    let config = AuditConfig {
        include: vec![EventFamily::Calls],
        ..enabled()
    };
    let world = audited(backend, config).await;
    let (alice, bob) = (world.person().await, world.person().await);
    let mut rows = call_rows(&alice, &bob, EndReason::Completed);
    rows.push(rows[0].clone());
    world.svc.record_call(&rows).await.unwrap();

    assert_eq!(calls(&records(&world).await).len(), 1);
}

async fn changes_between_parties_who_all_opted_out_are_not_recorded<B: Backend>(backend: &B) {
    let mut config = people_may_opt_out();
    config.opt_out.agents = OptOutRule::Allowed;
    config.include = vec![EventFamily::System, EventFamily::Calls];
    let world = audited(backend, config).await;
    let (owner, friend) = (world.person().await, world.person().await);
    let agent = world.agent(&owner).await;
    let chat = world.direct_chat(&owner, &friend).await;
    let id = waiting(world.svc.contact_request(agent.user, friend.user).await);
    for person in [&owner, &friend, &agent] {
        opt_out(&world, person).await;
    }
    let before = records(&world).await.len();
    let svc = &world.svc;
    svc.set_agent_policy(owner.user, agent.user, AgentPolicy::AutoAny)
        .await
        .unwrap();
    svc.decline_outgoing(owner.user, agent.user, id)
        .await
        .unwrap();
    svc.hide_conversation(friend.user, chat).await.unwrap();
    svc.record_call(&call_rows(&owner, &friend, EndReason::Missed))
        .await
        .unwrap();

    assert_eq!(records(&world).await.len(), before);
}

async fn audit_turned_off_records_no_call_or_policy<B: Backend>(backend: &B) {
    let world = audited(backend, AuditConfig::default()).await;
    let (alice, bob) = (world.person().await, world.person().await);
    world
        .svc
        .record_call(&call_rows(&alice, &bob, EndReason::Completed))
        .await
        .unwrap();
    let agent = world.agent(&alice).await;
    world
        .svc
        .set_agent_policy(alice.user, agent.user, AgentPolicy::AutoAny)
        .await
        .unwrap();
    let change = OutgoingPolicyChange {
        calls: Some(OutgoingPolicy::Allowed),
        ..OutgoingPolicyChange::default()
    };
    world
        .svc
        .set_outgoing_policy(alice.user, agent.user, change)
        .await
        .unwrap();

    assert!(records(&world).await.is_empty());
}

pub(crate) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        an_owners_policy_changes_are_recorded_with_their_versions,
        held_actions_record_who_decided,
        an_enrolment_names_the_agent_and_its_owner,
        the_records_of_a_session_agent_name_its_computer,
        account_deletion_keeps_queued_records_and_names_the_account,
        every_deletion_is_marked_while_audit_is_on,
        a_deletion_replayed_after_audit_turned_on_is_marked,
        a_replayed_deletion_keeps_the_time_chat_learned_of_it,
        a_call_is_recorded_once_as_metadata,
        a_caller_row_twice_in_one_batch_is_recorded_once,
        changes_between_parties_who_all_opted_out_are_not_recorded,
        audit_turned_off_records_no_call_or_policy,
    ]
}
