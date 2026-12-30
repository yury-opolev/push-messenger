//! The conversation rule (A4): a conversation is recorded while at least one member is
//! audited. Joins, leaves and opt-outs therefore change only later records.

use push_audit::record::{Actor, ActorKind, Member as RecordMember};
use push_audit::{AuditConfig, OptOutRule, Scope};

use super::tx::AuditMember;
use uuid::Uuid;

use crate::ids::UserId;
use crate::model::{Member, Role};

/// Whether a change among these current members is recorded.
///
/// With `scope: agents`, a conversation needs an agent member. Then it is recorded unless
/// every member opted out, counting an opt-out only where the settings allow it.
pub(crate) fn is_recorded(config: &AuditConfig, members: &[AuditMember]) -> bool {
    in_scope(config, members) && members.iter().any(|member| !counts_opt_out(config, member))
}

/// Whether `scope` covers a conversation of these members.
pub(super) fn in_scope(config: &AuditConfig, members: &[AuditMember]) -> bool {
    config.scope == Scope::All || members.iter().any(is_agent)
}

fn is_agent(member: &AuditMember) -> bool {
    member.owner.is_some()
}

/// Whether the member's stored opt-out counts: opting out is allowed for its kind. A
/// member is audited unless it does.
pub(super) fn counts_opt_out(config: &AuditConfig, member: &AuditMember) -> bool {
    let rule = if is_agent(member) {
        config.opt_out.agents
    } else {
        config.opt_out.people
    };
    member.opted_out && rule == OptOutRule::Allowed
}

/// The member `user` as the actor of a record: an agent with its owner (and its computer, for
/// the agent of a session), or a person.
pub(crate) fn actor(members: &[AuditMember], user: UserId) -> Actor {
    let member = members.iter().find(|member| member.user == user);
    match member.and_then(|member| member.owner) {
        Some(owner) => Actor {
            computer_id: computer_of(members, user),
            ..Actor::agent(user.0, owner.0)
        },
        None => Actor::person(user.0),
    }
}

/// The computer of `user`, if it is the agent of a session.
pub(super) fn computer_of(members: &[AuditMember], user: UserId) -> Option<Uuid> {
    let member = members.iter().find(|member| member.user == user)?;
    member.computer.map(|computer| computer.0)
}

/// The current members with their kinds and roles. `states` holds them in the same order.
pub(crate) fn members_at_time(current: &[&Member], states: &[AuditMember]) -> Vec<RecordMember> {
    current
        .iter()
        .zip(states)
        .map(|(member, state)| RecordMember {
            id: member.user_id.0,
            kind: if is_agent(state) {
                ActorKind::Agent
            } else {
                ActorKind::Person
            },
            role: Some(role_name(member.role).to_string()),
        })
        .collect()
}

pub(super) fn role_name(role: Role) -> &'static str {
    match role {
        Role::Admin => "admin",
        Role::Member => "member",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person(opted_out: bool) -> AuditMember {
        AuditMember {
            user: UserId::new(),
            owner: None,
            computer: None,
            opted_out,
        }
    }

    fn agent(opted_out: bool) -> AuditMember {
        AuditMember {
            owner: Some(UserId::new()),
            ..person(opted_out)
        }
    }

    fn config(scope: Scope, people: OptOutRule, agents: OptOutRule) -> AuditConfig {
        let mut config = AuditConfig {
            enabled: true,
            scope,
            ..AuditConfig::default()
        };
        config.opt_out.people = people;
        config.opt_out.agents = agents;
        config
    }

    #[test]
    fn a_conversation_is_recorded_while_one_member_is_audited() {
        let allowed = config(Scope::All, OptOutRule::Allowed, OptOutRule::Allowed);
        assert!(is_recorded(&allowed, &[person(false), person(true)]));
        assert!(is_recorded(&allowed, &[person(true), agent(false)]));
        assert!(!is_recorded(&allowed, &[person(true), agent(true)]));
    }

    #[test]
    fn an_opt_out_counts_only_where_it_is_allowed() {
        let people_only = config(Scope::All, OptOutRule::Allowed, OptOutRule::Disallowed);
        assert!(!is_recorded(&people_only, &[person(true), person(true)]));
        assert!(is_recorded(&people_only, &[person(true), agent(true)]));
        let nobody = config(Scope::All, OptOutRule::Disallowed, OptOutRule::Disallowed);
        assert!(is_recorded(&nobody, &[person(true), person(true)]));
    }

    #[test]
    fn scope_agents_needs_an_agent_member() {
        let agents = config(
            Scope::Agents,
            OptOutRule::Disallowed,
            OptOutRule::Disallowed,
        );
        assert!(!is_recorded(&agents, &[person(false), person(false)]));
        assert!(is_recorded(&agents, &[person(false), agent(false)]));
        assert!(!is_recorded(&agents, &[]));
    }

    #[test]
    fn an_agent_acts_with_its_owner() {
        let (someone, bot) = (person(false), agent(false));
        let members = [someone, bot];
        assert_eq!(
            actor(&members, bot.user),
            Actor::agent(bot.user.0, bot.owner.unwrap().0)
        );
        assert_eq!(actor(&members, someone.user), Actor::person(someone.user.0));
    }
}
