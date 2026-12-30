//! What members are told about recording (A6): whether a conversation is recorded and why,
//! and a user's own audit status. Every member gets the same answer, opted out or not.

use push_audit::{AuditConfig, Content, EventFamily, OptOutRule};
use serde::{Deserialize, Serialize};

use super::rule;
use super::tx::AuditMember;
use crate::ids::UserId;

/// Why a conversation is recorded or not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditReason {
    /// Recorded: at least one member is audited.
    MemberAudited,
    /// Not recorded: every member opted out.
    AllOptedOut,
    /// Not recorded: with `scope: agents`, only conversations with an agent are recorded.
    NoAgent,
    /// Not recorded: audit was turned off.
    AuditOff,
}

impl AuditReason {
    /// The reason as the trail records it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MemberAudited => "member_audited",
            Self::AllOptedOut => "all_opted_out",
            Self::NoAgent => "no_agent",
            Self::AuditOff => "audit_off",
        }
    }
}

/// Whether a conversation is recorded, as one member sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuditDisclosure {
    pub recorded: bool,
    pub retention_days: u32,
    pub reason: AuditReason,
    /// The viewer's own opt-out counts. It still does not apply while `recorded` is set.
    pub self_opted_out: bool,
}

/// A user's own audit status while audit is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuditSelf {
    /// The user may opt out themselves. An agent's owner decides for the agent.
    pub opt_out_available: bool,
    /// The user's opt-out counts.
    pub opted_out: bool,
    /// The user is an agent and the settings record agent actions.
    pub agent_actions: bool,
    /// The server also keeps the arguments of those actions (content: full).
    pub agent_arguments: bool,
}

/// The disclosure of a conversation of these current members, as `viewer` sees it.
pub(crate) fn disclose(
    config: &AuditConfig,
    members: &[AuditMember],
    viewer: UserId,
) -> AuditDisclosure {
    let recorded = rule::is_recorded(config, members);
    let viewer = members.iter().find(|member| member.user == viewer);
    AuditDisclosure {
        recorded,
        retention_days: retention_days(config),
        reason: reason(config, members, recorded),
        self_opted_out: viewer.is_some_and(|member| rule::counts_opt_out(config, member)),
    }
}

/// Why the rule records a conversation of these members or not.
pub(super) fn reason(config: &AuditConfig, members: &[AuditMember], recorded: bool) -> AuditReason {
    if recorded {
        AuditReason::MemberAudited
    } else if rule::in_scope(config, members) {
        AuditReason::AllOptedOut
    } else {
        AuditReason::NoAgent
    }
}

/// The days records are kept. Checked settings always name them while audit is on.
pub(crate) fn retention_days(config: &AuditConfig) -> u32 {
    let days = config.retention.days.unwrap_or(0);
    u32::try_from(days.max(0)).unwrap_or(u32::MAX)
}

/// The own status of a user whose audit state is `member`.
pub(crate) fn self_status(config: &AuditConfig, member: &AuditMember) -> AuditSelf {
    let agent_actions =
        member.owner.is_some() && config.include.contains(&EventFamily::AgentActions);
    AuditSelf {
        opt_out_available: may_opt_out(config, member),
        opted_out: rule::counts_opt_out(config, member),
        agent_actions,
        agent_arguments: agent_actions && config.content == Content::Full,
    }
}

/// Whether the member may opt out themselves: a person, where people may opt out.
pub(crate) fn may_opt_out(config: &AuditConfig, member: &AuditMember) -> bool {
    member.owner.is_none() && config.opt_out.people == OptOutRule::Allowed
}

#[cfg(test)]
mod tests {
    use push_audit::Scope;

    use super::*;

    fn member(owner: Option<UserId>, opted_out: bool) -> AuditMember {
        AuditMember {
            user: UserId::new(),
            owner,
            computer: None,
            opted_out,
        }
    }

    fn config(scope: Scope, people: OptOutRule) -> AuditConfig {
        let mut config = AuditConfig {
            enabled: true,
            scope,
            ..AuditConfig::default()
        };
        config.opt_out.people = people;
        config.retention.days = Some(400);
        config
    }

    #[test]
    fn an_opted_out_member_of_a_recorded_conversation_is_told_why() {
        let config = config(Scope::All, OptOutRule::Allowed);
        let (opted, audited) = (member(None, true), member(None, false));
        let seen = disclose(&config, &[opted, audited], opted.user);
        assert_eq!(
            seen,
            AuditDisclosure {
                recorded: true,
                retention_days: 400,
                reason: AuditReason::MemberAudited,
                self_opted_out: true,
            }
        );
        assert!(!disclose(&config, &[opted, audited], audited.user).self_opted_out);
    }

    #[test]
    fn the_reason_tells_an_opt_out_from_a_missing_agent() {
        let allowed = config(Scope::All, OptOutRule::Allowed);
        let both = [member(None, true), member(None, true)];
        let seen = disclose(&allowed, &both, both[0].user);
        assert_eq!(
            (seen.recorded, seen.reason),
            (false, AuditReason::AllOptedOut)
        );
        let agents = config(Scope::Agents, OptOutRule::Allowed);
        let people = [member(None, false), member(None, false)];
        assert_eq!(
            disclose(&agents, &people, people[0].user).reason,
            AuditReason::NoAgent
        );
    }

    #[test]
    fn a_stored_opt_out_counts_only_where_it_is_allowed() {
        let disallowed = config(Scope::All, OptOutRule::Disallowed);
        let person = member(None, true);
        assert_eq!(
            self_status(&disallowed, &person),
            AuditSelf {
                opt_out_available: false,
                opted_out: false,
                agent_actions: false,
                agent_arguments: false,
            }
        );
        let allowed = config(Scope::All, OptOutRule::Allowed);
        assert!(self_status(&allowed, &person).opted_out);
        let agent = member(Some(UserId::new()), false);
        assert!(!self_status(&allowed, &agent).opt_out_available);
    }

    #[test]
    fn only_an_agent_is_told_that_its_actions_and_arguments_are_recorded() {
        let agent = member(Some(UserId::new()), false);
        let person = member(None, false);
        let metadata = AuditConfig {
            content: Content::Metadata,
            ..config(Scope::All, OptOutRule::Allowed)
        };
        let full = AuditConfig {
            content: Content::Full,
            ..metadata.clone()
        };
        let without = AuditConfig {
            include: vec![EventFamily::Messages],
            ..full.clone()
        };

        let status = |config, member| {
            let status = self_status(config, member);
            (status.agent_actions, status.agent_arguments)
        };

        assert_eq!(status(&full, &agent), (true, true));
        assert_eq!(status(&metadata, &agent), (true, false));
        assert_eq!(status(&without, &agent), (false, false));
        assert_eq!(status(&full, &person), (false, false));
    }

    #[test]
    fn retention_without_days_is_zero_and_reasons_have_names() {
        assert_eq!(retention_days(&AuditConfig::default()), 0);
        let names = [
            AuditReason::MemberAudited,
            AuditReason::AllOptedOut,
            AuditReason::NoAgent,
            AuditReason::AuditOff,
        ]
        .map(AuditReason::as_str);
        let expected = ["member_audited", "all_opted_out", "no_agent", "audit_off"];
        assert_eq!(names, expected);
    }
}
