//! The audit trail's membership records: the rule decides them from the members before
//! and after each change, with the opt-outs that count at that moment.

use push_audit::record::system::MembershipChange;
use push_audit::record::{AuditRecord, Payload};
use push_audit::{AuditConfig, EventFamily, Scope};
use push_domain::Store;

use super::audit::{audited, opt_out, payload, people_may_opt_out, records};
use super::audit_changes::reconfigured;
use super::audit_system::{of_kind, system_only};
use crate::{Backend, Case, World, case_list};

fn memberships(records: &[AuditRecord]) -> Vec<(uuid::Uuid, MembershipChange)> {
    of_kind(records, "membership.changed")
        .into_iter()
        .map(|record| match payload(record) {
            Payload::MembershipChanged(changed) => (record.actor.id, changed.change),
            other => panic!("not a membership record: {other:?}"),
        })
        .collect()
}

async fn the_last_agent_leaving_a_group_never_recorded_is_recorded<B: Backend>(backend: &B) {
    let world = World::new(backend).await;
    let (owner, person) = (world.person().await, world.person().await);
    let agent = world.agent(&owner).await;
    world.befriend(&owner, &person).await;
    let group = world
        .svc
        .create_group(owner.user, "Before audit", &[agent.user, person.user])
        .await
        .unwrap();
    let config = AuditConfig {
        scope: Scope::Agents,
        ..system_only()
    };
    let world = reconfigured(world, config);
    world.svc.leave_group(agent.user, group).await.unwrap();

    let records = records(&world).await;
    assert_eq!(
        memberships(&records),
        [(agent.user.0, MembershipChange::Left)],
        "the group was recorded before the agent left"
    );
    let mut listed: Vec<_> = records[0]
        .members_at_time
        .as_ref()
        .unwrap()
        .iter()
        .map(|member| member.id)
        .collect();
    listed.sort();
    let mut expected = vec![owner.user.0, person.user.0];
    expected.sort();
    assert_eq!(listed, expected);
}

async fn a_change_after_everyone_opted_out_is_not_recorded<B: Backend>(backend: &B) {
    let config = AuditConfig {
        include: vec![EventFamily::Messages, EventFamily::System],
        ..people_may_opt_out()
    };
    let world = audited(backend, config).await;
    let (alice, bob, carol) = (
        world.person().await,
        world.person().await,
        world.person().await,
    );
    let group = world.group(&alice, &[&bob, &carol]).await;
    world.send(&alice, group, "recorded").await;
    for person in [&alice, &bob, &carol] {
        opt_out(&world, person).await;
    }
    let before = records(&world).await;
    world.svc.leave_group(carol.user, group).await.unwrap();

    assert_eq!(records(&world).await, before, "nobody is audited any more");
}

async fn the_change_that_starts_recording_is_recorded<B: Backend>(backend: &B) {
    let config = AuditConfig {
        scope: Scope::Agents,
        ..system_only()
    };
    let world = audited(backend, config).await;
    let (owner, person) = (world.person().await, world.person().await);
    let agent = world.agent(&owner).await;
    let group = world.group(&owner, &[&person]).await;
    world
        .svc
        .add_members(owner.user, group, &[agent.user])
        .await
        .unwrap();

    assert_eq!(
        memberships(&records(&world).await),
        [(owner.user.0, MembershipChange::Added)]
    );
    assert!(recorded(&world, group).await);
}

async fn recorded<S: Store>(world: &World<S>, group: push_domain::ConversationId) -> bool {
    use push_domain::Tx;
    use push_domain::audit::AuditTx;
    let mut tx = world.store.begin().await.unwrap();
    let state = tx.audit_recording(group).await.unwrap();
    tx.rollback().await.unwrap();
    state.is_some_and(|state| state.recorded)
}

pub(crate) fn cases<B: Backend>() -> Vec<Case<B>> {
    case_list![
        the_last_agent_leaving_a_group_never_recorded_is_recorded,
        a_change_after_everyone_opted_out_is_not_recorded,
        the_change_that_starts_recording_is_recorded,
    ]
}
