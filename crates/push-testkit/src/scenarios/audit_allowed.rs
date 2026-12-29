//! The audit trail's policy references: each decision names the policy in force when it
//! was made, defaults included.

use push_audit::Hash;
use push_audit::record::AuditRecord;
use push_audit::record::Payload;
use push_domain::{AgentPolicy, DomainError, OutgoingPolicy, OutgoingPolicyChange};
use uuid::Uuid;

use super::audit::{audited, payload, records};
use super::audit_system::{of_kind, system_only};
use crate::{Backend, Case, case_list};

/// The version that a policy record gives `name` set to `value`.
fn version(name: &str, value: &str) -> String {
    Hash::of(&[name.as_bytes(), b"=", value.as_bytes()]).to_string()
}

fn waiting<T: std::fmt::Debug>(result: Result<T, DomainError>) -> Uuid {
    match result {
        Err(DomainError::WaitingForOwner { action_id }) => action_id,
        other => panic!("expected to wait for the owner, got {other:?}"),
    }
}

/// The policy versions of the contact records an agent's policy decided.
fn policy_decisions(records: &[AuditRecord]) -> Vec<Option<String>> {
    of_kind(records, "contact.changed")
        .into_iter()
        .filter(|record| match payload(record) {
            Payload::ContactChanged(changed) => changed.decided_by.is_some(),
            _ => false,
        })
        .map(|record| record.policy_version.clone())
        .collect()
}

async fn a_policy_decision_names_the_policy_in_force<B: Backend>(backend: &B) {
    let world = audited(backend, system_only()).await;
    let owner = world.person().await;
    let agent = world.agent(&owner).await;
    let (first, second) = (world.person().await, world.person().await);
    let svc = &world.svc;
    svc.set_agent_policy(owner.user, agent.user, AgentPolicy::AutoAny)
        .await
        .unwrap();
    svc.contact_request(first.user, agent.user).await.unwrap();
    svc.set_agent_policy(owner.user, agent.user, AgentPolicy::RefuseAll)
        .await
        .unwrap();
    let refused = svc.contact_request(second.user, agent.user).await;
    assert_eq!(refused, Err(DomainError::ContactUnavailable));

    assert_eq!(
        policy_decisions(&records(&world).await),
        [
            Some(version("connection", "auto_any")),
            Some(version("connection", "refuse_all")),
        ]
    );
}

async fn a_held_action_names_the_policy_that_held_it<B: Backend>(backend: &B) {
    let world = audited(backend, system_only()).await;
    let owner = world.person().await;
    let agent = world.agent(&owner).await;
    let person = world.person().await;
    let svc = &world.svc;
    let held = waiting(svc.contact_request(agent.user, person.user).await);
    let change = OutgoingPolicyChange {
        requests: Some(OutgoingPolicy::Allowed),
        ..OutgoingPolicyChange::default()
    };
    svc.set_outgoing_policy(owner.user, agent.user, change)
        .await
        .unwrap();
    svc.approve_outgoing(owner.user, agent.user, held)
        .await
        .unwrap();

    let records = records(&world).await;
    let decided = of_kind(&records, "held_action.decided");
    assert_eq!(
        decided[0].policy_version,
        Some(version("outgoing", "requests:ask/chats:ask/groups:off")),
        "the default policy held it, not the one in force at the approval"
    );
}

async fn concurrent_setters_record_one_change<B: Backend>(backend: &B) {
    let world = audited(backend, system_only()).await;
    let owner = world.person().await;
    let agent = world.agent(&owner).await;
    let set = || {
        world
            .svc
            .set_agent_policy(owner.user, agent.user, AgentPolicy::AutoAny)
    };
    let (first, second) = tokio::join!(set(), set());
    first.unwrap();
    second.unwrap();

    assert_eq!(of_kind(&records(&world).await, "policy.changed").len(), 1);
}

pub(crate) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        a_policy_decision_names_the_policy_in_force,
        a_held_action_names_the_policy_that_held_it,
        concurrent_setters_record_one_change,
    ]
}
