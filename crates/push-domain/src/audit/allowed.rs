//! Records of an agent's policies and of its owner's decisions on held actions.
//!
//! Together with contact decisions, they answer who allowed an agent's action.

use push_audit::Hash;
use push_audit::Label;
use push_audit::record::system::{Decision, HeldActionDecided, PolicyChanged, PolicyName};
use push_audit::record::{Payload, RecordKind};

use super::system::{Moment, parties};
use super::{AuditSettings, Draft, rule};
use crate::error::{DomainError, DomainResult};
use crate::ids::UserId;
use crate::model::{AgentPolicy, AgentSettings, OutgoingAction, OutgoingKind, OutgoingState};
use crate::store::Tx;

/// Queues a new connection policy that `owner` sets for `agent`. Setting the policy in
/// force again is not recorded. Call it before the new policy is stored. It takes the
/// agent's user lock, so concurrent setters compare and write one after the other.
pub(crate) async fn connection_policy<T: Tx>(
    tx: &mut T,
    at: Moment<'_>,
    (owner, agent): (UserId, UserId),
    policy: AgentPolicy,
) -> DomainResult<()> {
    let Some(settings) = at.recording(RecordKind::PolicyChanged) else {
        return Ok(());
    };
    tx.lock_users(&[agent]).await?;
    if tx.agent_policy(agent).await?.unwrap_or_default() == policy {
        return Ok(());
    }
    let value = connection_name(policy).to_string();
    let change = PolicyChange {
        owner,
        agent,
        policy: PolicyName::Connection,
        value,
    };
    queue_policy(tx, at, settings, change).await
}

/// Queues each of the agent's policies that differs between `before` and `after`.
pub(crate) async fn policies<T: Tx>(
    tx: &mut T,
    at: Moment<'_>,
    (owner, agent): (UserId, UserId),
    (before, after): (AgentSettings, AgentSettings),
) -> DomainResult<()> {
    let Some(settings) = at.recording(RecordKind::PolicyChanged) else {
        return Ok(());
    };
    for policy in [
        PolicyName::Inbound,
        PolicyName::Outgoing,
        PolicyName::Calls,
        PolicyName::Files,
    ] {
        let value = settings_value(&after, policy);
        if settings_value(&before, policy) == value {
            continue;
        }
        let change = PolicyChange {
            owner,
            agent,
            policy,
            value,
        };
        queue_policy(tx, at, settings, change).await?;
    }
    Ok(())
}

/// Remembers the policy that held `action`, a new waiting action, for the record of the
/// owner's decision. The caller holds the agent's user lock, as the gate does.
pub(crate) async fn action_held<T: Tx>(
    tx: &mut T,
    at: Moment<'_>,
    action: &OutgoingAction,
    new: bool,
) -> DomainResult<()> {
    if at.recording(RecordKind::HeldActionDecided).is_none() || !new {
        return Ok(());
    }
    let policy = match action.kind {
        OutgoingKind::Call => PolicyName::Calls,
        _ => PolicyName::Outgoing,
    };
    let settings = tx.agent_settings(action.agent).await?;
    let version = policy_version(policy, &settings_value(&settings, policy));
    tx.put_audit_held_action(action.action_id, &version).await
}

/// Queues `owner`'s decision on `action`, a held action of their agent that is no longer
/// waiting. An approved action that the rules then refused was still approved. The
/// record names the policy that held the action, when the trail remembered it.
pub(crate) async fn held_action<T: Tx>(
    tx: &mut T,
    at: Moment<'_>,
    owner: UserId,
    action: &OutgoingAction,
) -> DomainResult<()> {
    let Some(settings) = at.recording(RecordKind::HeldActionDecided) else {
        return Ok(());
    };
    let Some(states) = parties(tx, settings, &[action.agent, owner]).await? else {
        return Ok(());
    };
    let decision = match action.state {
        OutgoingState::Declined => Decision::Declined,
        _ => Decision::Approved,
    };
    let payload = Payload::HeldActionDecided(HeldActionDecided {
        action_id: action.action_id,
        decision,
        approver: owner.0,
    });
    let actor = rule::actor(&states, action.agent);
    let mut record = Draft::new(actor, at.now, payload).build(settings);
    record.policy_version = tx.audit_held_action(action.action_id).await?;
    super::enqueue(tx, settings, &record).await
}

/// The version of a policy: the SHA-256 of its name and value. Records made under the
/// same policy carry the same version.
pub(super) fn policy_version(policy: PolicyName, value: &str) -> String {
    let name = policy_name(policy);
    Hash::of(&[name.as_bytes(), b"=", value.as_bytes()]).to_string()
}

/// The version of an agent's connection policy.
pub(super) fn connection_version(policy: AgentPolicy) -> String {
    policy_version(PolicyName::Connection, connection_name(policy))
}

/// A policy of `agent` that its owner changed, with its new value.
struct PolicyChange {
    owner: UserId,
    agent: UserId,
    policy: PolicyName,
    value: String,
}

/// Queues a policy change by the owner. Its version is the SHA-256 of the policy's name
/// and value, so records made under the same policy carry the same version.
async fn queue_policy<T: Tx>(
    tx: &mut T,
    at: Moment<'_>,
    settings: &AuditSettings,
    change: PolicyChange,
) -> DomainResult<()> {
    let Some(states) = parties(tx, settings, &[change.owner, change.agent]).await? else {
        return Ok(());
    };
    let value = Label::parse(&change.value)
        .map_err(|_| DomainError::Store("a policy value is not a label".into()))?;
    let version = policy_version(change.policy, value.as_str());
    let payload = Payload::PolicyChanged(PolicyChanged {
        subject: change.agent.0,
        policy: change.policy,
        value: value.to_string(),
        policy_version: version.clone(),
    });
    let mut record =
        Draft::new(rule::actor(&states, change.owner), at.now, payload).build(settings);
    record.policy_version = Some(version);
    super::enqueue(tx, settings, &record).await
}

/// The value of one of an agent's policies, as a label. The outgoing policy covers
/// requests, chats and groups.
fn settings_value(settings: &AgentSettings, policy: PolicyName) -> String {
    match policy {
        PolicyName::Inbound => settings.inbound.as_str().to_string(),
        PolicyName::Calls => settings.calls.as_str().to_string(),
        PolicyName::Files => settings.files.as_str().to_string(),
        PolicyName::Outgoing | PolicyName::Connection => format!(
            "requests:{}/chats:{}/groups:{}",
            settings.requests.as_str(),
            settings.chats.as_str(),
            settings.groups.as_str()
        ),
    }
}

fn connection_name(policy: AgentPolicy) -> &'static str {
    match policy {
        AgentPolicy::Ask => "ask",
        AgentPolicy::AutoOwn => "auto_own",
        AgentPolicy::AutoOwnerContacts => "auto_owner_contacts",
        AgentPolicy::AutoAny => "auto_any",
        AgentPolicy::RefuseAll => "refuse_all",
    }
}

fn policy_name(policy: PolicyName) -> &'static str {
    match policy {
        PolicyName::Connection => "connection",
        PolicyName::Inbound => "inbound",
        PolicyName::Outgoing => "outgoing",
        PolicyName::Calls => "calls",
        PolicyName::Files => "files",
    }
}
