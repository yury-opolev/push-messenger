//! Audit disclosure (docs/audit-trail.md): whether a conversation is recorded for the audit
//! trail, and the user's own status. The server sets these only while audit is on.

use push_domain::UserId;
use push_proto::v1;

/// Why a conversation is recorded or not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AuditReason {
    /// The server gave no reason.
    Unspecified,
    /// Recorded: at least one member is audited. An opt-out applies only where every
    /// member opted out.
    MemberAudited,
    /// Not recorded: every member opted out.
    AllOptedOut,
    /// Not recorded: only conversations with an agent member are recorded.
    NoAgent,
    /// Not recorded: audit was turned off.
    AuditOff,
}

impl AuditReason {
    fn from_wire(reason: v1::AuditReason) -> Self {
        Self::from_code(i64::from(i32::from(reason)))
    }

    /// The wire's number, as the store keeps it.
    fn code(self) -> i64 {
        match self {
            Self::Unspecified => 0,
            Self::MemberAudited => 1,
            Self::AllOptedOut => 2,
            Self::NoAgent => 3,
            Self::AuditOff => 4,
        }
    }

    /// Any other number is [`AuditReason::Unspecified`].
    fn from_code(code: i64) -> Self {
        match code {
            1 => Self::MemberAudited,
            2 => Self::AllOptedOut,
            3 => Self::NoAgent,
            4 => Self::AuditOff,
            _ => Self::Unspecified,
        }
    }
}

/// Whether a conversation is recorded for the audit trail. Every member sees it, opted
/// out or not: show a banner while `recorded` is set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AuditDisclosure {
    pub recorded: bool,
    /// How long records are kept.
    pub retention_days: u32,
    pub reason: AuditReason,
    /// The user opted out. While `recorded` is set, their opt-out does not apply here.
    pub self_opted_out: bool,
}

/// The store keeps a notice as one number: bit 0 `recorded`, bit 1 `self_opted_out`,
/// bits 2 to 7 the reason, and the retention days above them.
const REASON_SHIFT: u32 = 2;
const DAYS_SHIFT: u32 = 8;

impl AuditDisclosure {
    pub(crate) fn from_wire(audit: Option<&v1::AuditDisclosure>) -> Option<Self> {
        audit.map(|audit| Self {
            recorded: audit.recorded,
            retention_days: audit.retention_days,
            reason: AuditReason::from_wire(audit.reason()),
            self_opted_out: audit.self_opted_out,
        })
    }

    pub(crate) fn code(self) -> i64 {
        let days = i64::from(self.retention_days) << DAYS_SHIFT;
        let reason = self.reason.code() << REASON_SHIFT;
        days | reason | i64::from(self.self_opted_out) << 1 | i64::from(self.recorded)
    }

    pub(crate) fn from_code(code: Option<i64>) -> Option<Self> {
        code.map(|code| Self {
            recorded: code & 1 != 0,
            retention_days: u32::try_from(code >> DAYS_SHIFT).unwrap_or(0),
            reason: AuditReason::from_code(code >> REASON_SHIFT & 0x3f),
            self_opted_out: code & 2 != 0,
        })
    }
}

/// The user's own audit status, for settings and profile screens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AuditSelf {
    /// The server records conversations for the audit trail.
    pub enabled: bool,
    /// The user may opt out. Without it, show no opt-out control.
    pub opt_out_available: bool,
    /// The user opted out. It counts only while opting out is available.
    pub opted_out: bool,
}

impl AuditSelf {
    pub(crate) fn from_wire(status: Option<&v1::AuditSelf>) -> Option<Self> {
        status.map(|status| Self {
            enabled: status.enabled,
            opt_out_available: status.opt_out_available,
            opted_out: status.opted_out,
        })
    }

    /// The store keeps it as one number: bit 0 `enabled`, bit 1 `opt_out_available`,
    /// bit 2 `opted_out`.
    pub(crate) fn code(self) -> i64 {
        i64::from(self.opted_out) << 2
            | i64::from(self.opt_out_available) << 1
            | i64::from(self.enabled)
    }

    pub(crate) fn from_code(code: i64) -> Self {
        Self {
            enabled: code & 1 != 0,
            opt_out_available: code & 2 != 0,
            opted_out: code & 4 != 0,
        }
    }
}

/// An invite's creator and the audit notice of the direct conversation with them: what
/// `preview_invite` shows before a redeem, and what `redeem_invite_with` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InviteNotice {
    pub user_id: UserId,
    /// Set while audit is on: show it before redeeming.
    pub audit: Option<AuditDisclosure>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notice_round_trips_through_its_stored_number() {
        let reasons = [
            AuditReason::Unspecified,
            AuditReason::MemberAudited,
            AuditReason::AllOptedOut,
            AuditReason::NoAgent,
            AuditReason::AuditOff,
        ];
        for (index, reason) in reasons.into_iter().enumerate() {
            let notice = AuditDisclosure {
                recorded: index % 2 == 0,
                retention_days: u32::MAX - u32::try_from(index).unwrap(),
                reason,
                self_opted_out: index % 3 == 0,
            };
            assert_eq!(
                AuditDisclosure::from_code(Some(notice.code())),
                Some(notice)
            );
        }
        assert_eq!(AuditDisclosure::from_code(None), None);
        assert_eq!(AuditReason::from_code(63), AuditReason::Unspecified);
    }

    #[test]
    fn a_status_round_trips_through_its_stored_number() {
        for code in 0..8 {
            assert_eq!(AuditSelf::from_code(code).code(), code);
        }
    }

    #[test]
    fn wire_values_keep_every_field() {
        let wire = v1::AuditDisclosure {
            recorded: true,
            retention_days: 730,
            reason: v1::AuditReason::NoAgent.into(),
            self_opted_out: true,
        };
        let notice = AuditDisclosure::from_wire(Some(&wire)).unwrap();
        assert_eq!(
            notice,
            AuditDisclosure {
                recorded: true,
                retention_days: 730,
                reason: AuditReason::NoAgent,
                self_opted_out: true,
            }
        );
        let status = v1::AuditSelf {
            enabled: true,
            opt_out_available: false,
            opted_out: true,
            agent_arguments: false,
        };
        let status = AuditSelf::from_wire(Some(&status)).unwrap();
        assert!(status.enabled && !status.opt_out_available && status.opted_out);
        assert_eq!(AuditSelf::from_wire(None), None);
    }
}
