//! The system records of the memory store, through the service: groups, policies, held
//! actions and contacts.

use push_audit::record::system::{ContactChange, Decider, MembershipChange, PolicyName};
use push_audit::record::{AuditRecord, Body, Payload, RecordKind};
use push_audit::{AuditConfig, Content, EventFamily, OptOutRule};

use super::allowed::{connection_version, policy_version};
use super::{AuditSettings, AuditTx, OptOutChange, ViewChange};
use crate::error::DomainError;
use crate::ids::UserId;
use crate::model::{AgentPolicy, OutgoingPolicy, OutgoingPolicyChange, Role};
use crate::store::{Store, Tx};
use crate::testing::{TestService, befriend, service, user};

fn audited(config: AuditConfig) -> TestService {
    service().0.with_audit(AuditSettings::new(config))
}

fn system_only() -> AuditConfig {
    AuditConfig {
        enabled: true,
        include: vec![EventFamily::System],
        ..AuditConfig::default()
    }
}

async fn records(svc: &TestService) -> Vec<AuditRecord> {
    let mut tx = svc.store.begin().await.unwrap();
    let rows = tx.audit_outbox(0, 1000).await.unwrap();
    tx.rollback().await.unwrap();
    rows.into_iter().map(|row| row.record).collect()
}

fn payloads(records: &[AuditRecord]) -> Vec<&Payload> {
    records
        .iter()
        .map(|record| match &record.body {
            Body::Plain(payload) => payload,
            Body::Sealed(_) => panic!("a sealed record"),
        })
        .collect()
}

async fn agent_of(svc: &TestService, owner: UserId) -> UserId {
    let agent = user(svc).await;
    svc.enroll_agent(owner, agent).await.unwrap();
    agent
}

async fn opt_out(svc: &TestService, user: UserId) {
    let mut tx = svc.store.begin().await.unwrap();
    let change = OptOutChange {
        user,
        opted_out: true,
        changed_by: user,
        at: svc.now(),
    };
    tx.set_audit_opt_out(change).await.unwrap();
    tx.commit().await.unwrap();
}

fn membership_changes(records: &[AuditRecord]) -> Vec<(MembershipChange, Option<String>)> {
    payloads(records)
        .into_iter()
        .filter_map(|payload| match payload {
            Payload::MembershipChanged(changed) => Some((changed.change, changed.role.clone())),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn every_group_change_has_its_record() {
    let config = AuditConfig {
        content: Content::Metadata,
        attachments: push_audit::AttachmentMode::Metadata,
        ..system_only()
    };
    let svc = audited(config);
    let (alice, bob, carol) = (user(&svc).await, user(&svc).await, user(&svc).await);
    befriend(&svc, alice, bob).await;
    befriend(&svc, alice, carol).await;
    let group = svc.create_group(alice, "Team", &[bob]).await.unwrap();
    svc.add_members(alice, group, &[carol]).await.unwrap();
    svc.rename_group(alice, group, "Renamed").await.unwrap();
    svc.set_role(alice, group, bob, Role::Admin).await.unwrap();
    svc.set_role(alice, group, bob, Role::Member).await.unwrap();
    svc.remove_member(alice, group, bob).await.unwrap();
    svc.leave_group(alice, group).await.unwrap();

    let records = records(&svc).await;
    let admin = Some("admin".to_string());
    assert_eq!(
        membership_changes(&records),
        [
            (MembershipChange::Added, None),
            (MembershipChange::RoleChanged, admin.clone()),
            (MembershipChange::RoleChanged, Some("member".into())),
            (MembershipChange::Removed, None),
            (MembershipChange::Left, None),
            (MembershipChange::RoleChanged, admin),
        ]
    );
    let titled = payloads(&records).into_iter().any(|payload| match payload {
        Payload::ConversationCreated(created) => created.title.is_some(),
        Payload::ConversationRenamed(renamed) => renamed.title.is_some(),
        _ => false,
    });
    assert!(!titled, "metadata leaves titles out");
}

#[tokio::test]
async fn a_left_out_membership_change_lists_the_members_next() {
    let config = AuditConfig {
        include: vec![EventFamily::Messages],
        ..system_only()
    };
    let svc = audited(config);
    let (alice, bob, carol) = (user(&svc).await, user(&svc).await, user(&svc).await);
    befriend(&svc, alice, bob).await;
    befriend(&svc, alice, carol).await;
    let group = svc.create_group(alice, "Team", &[bob]).await.unwrap();
    svc.add_members(alice, group, &[carol]).await.unwrap();
    svc.rename_group(alice, group, "Renamed").await.unwrap();

    let records = records(&svc).await;
    let kinds: Vec<_> = records.iter().map(|record| record.body.kind()).collect();
    assert_eq!(kinds, [RecordKind::RecordingChanged], "system is left out");
    let mut tx = svc.store.begin().await.unwrap();
    let state = tx.audit_recording(group).await.unwrap().unwrap();
    tx.rollback().await.unwrap();
    assert!(state.recorded && state.snapshot_due);
}

#[tokio::test]
async fn every_connection_policy_has_its_name() {
    let svc = audited(system_only());
    let owner = user(&svc).await;
    let agent = agent_of(&svc, owner).await;
    let policies = [
        AgentPolicy::Ask,
        AgentPolicy::AutoOwn,
        AgentPolicy::AutoOwnerContacts,
        AgentPolicy::AutoAny,
        AgentPolicy::RefuseAll,
        AgentPolicy::Ask,
    ];
    for policy in policies {
        svc.set_agent_policy(owner, agent, policy).await.unwrap();
    }

    let values: Vec<String> = payloads(&records(&svc).await)
        .into_iter()
        .filter_map(|payload| match payload {
            Payload::PolicyChanged(changed) => Some(changed.policy_version.clone()),
            _ => None,
        })
        .collect();
    let expected: Vec<String> = policies[1..]
        .iter()
        .map(|policy| connection_version(*policy))
        .collect();
    assert_eq!(
        values, expected,
        "the default in force is not recorded again"
    );
}

#[tokio::test]
async fn a_held_call_names_the_call_policy() {
    let svc = audited(system_only());
    let (owner, friend) = (user(&svc).await, user(&svc).await);
    let agent = agent_of(&svc, owner).await;
    svc.contact_request(friend, agent).await.unwrap();
    let approve = crate::agents::OwnerAction::Approve;
    svc.resolve_request(owner, agent, friend, approve)
        .await
        .unwrap();
    let calls = OutgoingPolicyChange {
        calls: Some(OutgoingPolicy::Ask),
        ..OutgoingPolicyChange::default()
    };
    svc.set_outgoing_policy(owner, agent, calls).await.unwrap();
    let Err(DomainError::WaitingForOwner { action_id }) = svc.call_permission(agent, friend).await
    else {
        panic!("the call waits for the owner");
    };
    svc.decline_outgoing(owner, agent, action_id).await.unwrap();

    let records = records(&svc).await;
    let decided = records
        .iter()
        .find(|record| record.body.kind().as_str() == "held_action.decided")
        .unwrap();
    assert_eq!(
        decided.policy_version,
        Some(policy_version(PolicyName::Calls, "ask"))
    );
    let owner_decided = payloads(&records).into_iter().any(|payload| {
        matches!(payload, Payload::ContactChanged(changed)
            if changed.change == ContactChange::Accepted
                && changed.decided_by == Some(Decider::Owner))
    });
    assert!(owner_decided);
}

#[tokio::test]
async fn nothing_between_parties_who_all_opted_out_is_recorded() {
    let mut config = system_only();
    config.opt_out.people = OptOutRule::Allowed;
    config.opt_out.agents = OptOutRule::Allowed;
    let svc = audited(config);
    let (owner, person) = (user(&svc).await, user(&svc).await);
    let agent = agent_of(&svc, owner).await;
    let held = svc.contact_request(agent, person).await;
    let Err(DomainError::WaitingForOwner { action_id }) = held else {
        panic!("the request waits for the owner");
    };
    for user in [owner, agent, person] {
        opt_out(&svc, user).await;
    }
    let before = records(&svc).await.len();
    svc.set_agent_policy(owner, agent, AgentPolicy::AutoAny)
        .await
        .unwrap();
    let inbound = crate::model::InboundPolicy::Contacts;
    svc.set_inbound_policy(owner, agent, inbound).await.unwrap();
    svc.approve_outgoing(owner, agent, action_id).await.unwrap();
    svc.contact_block(person, owner).await.unwrap();

    assert_eq!(records(&svc).await.len(), before);
}

#[tokio::test]
async fn a_deleted_agents_contacts_end_automatically() {
    let svc = audited(system_only());
    let owner = user(&svc).await;
    let agent = agent_of(&svc, owner).await;
    let before = records(&svc).await.len();
    svc.user_deleted(agent).await.unwrap();

    let records = records(&svc).await;
    let removed: Vec<_> = payloads(&records[before..])
        .into_iter()
        .filter_map(|payload| match payload {
            Payload::ContactChanged(changed) => Some((changed.change, changed.automatic)),
            _ => None,
        })
        .collect();
    assert_eq!(removed, [(ContactChange::Removed, true)]);
}

#[tokio::test]
async fn audit_off_records_no_contact_or_policy() {
    let (svc, _) = service();
    let (owner, person) = (user(&svc).await, user(&svc).await);
    let agent = agent_of(&svc, owner).await;
    svc.set_agent_policy(owner, agent, AgentPolicy::AutoAny)
        .await
        .unwrap();
    svc.contact_request(person, agent).await.unwrap();
    svc.user_deleted(agent).await.unwrap();

    assert!(records(&svc).await.is_empty());
}

#[tokio::test]
async fn a_start_records_its_settings_only_when_they_changed() {
    let svc = audited(system_only());

    svc.register_audit_on().await.unwrap();
    svc.register_audit_on().await.unwrap();

    let records = records(&svc).await;
    let applied: Vec<_> = payloads(&records)
        .into_iter()
        .filter_map(|payload| match payload {
            Payload::ConfigApplied(applied) => Some(applied.previous_version.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(applied, [None]);
    assert_eq!(
        records[0].config_version,
        AuditSettings::new(system_only()).version()
    );
}

#[tokio::test]
async fn an_unlocked_view_change_lists_the_members_of_a_conversation_never_recorded() {
    let mut config = system_only();
    config.opt_out.people = OptOutRule::Allowed;
    let svc = audited(config);
    let (alice, bob) = (user(&svc).await, user(&svc).await);
    opt_out(&svc, alice).await;
    opt_out(&svc, bob).await;
    befriend(&svc, alice, bob).await;
    let chat = svc.open_direct(alice, bob).await.unwrap();
    let mut tx = svc.store.begin().await.unwrap();
    let back_in = OptOutChange {
        user: alice,
        opted_out: false,
        changed_by: alice,
        at: svc.now(),
    };
    tx.set_audit_opt_out(back_in).await.unwrap();
    // Not recorded when stored, recorded by the rule now: the list is due.
    let change = ViewChange::automatic(alice, chat, true);
    super::hidden(&mut tx, svc.moment(), change).await.unwrap();
    tx.commit().await.unwrap();

    let records = records(&svc).await;
    let hidden: Vec<_> = records
        .iter()
        .filter(|record| record.body.kind() == RecordKind::ConversationHidden)
        .collect();
    assert_eq!(hidden.len(), 1);
    assert_eq!(hidden[0].members_at_time.as_ref().map(Vec::len), Some(2));
}
