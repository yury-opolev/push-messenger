//! Who reaches an agent's backend, with messages and with files.

/// Who reaches an agent's backend (spec 2026-11-09 proactive agents, D8); enforced by
/// the bridge, stored by message-svc.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InboundPolicy {
    /// The owner only.
    OwnerOnly,
    /// The owner and the owner's other agents.
    OwnerAgents,
    /// Every accepted contact.
    Contacts,
}

impl InboundPolicy {
    /// The stored code, 1 to 3 in the order above.
    pub fn code(self) -> i16 {
        match self {
            Self::OwnerOnly => 1,
            Self::OwnerAgents => 2,
            Self::Contacts => 3,
        }
    }

    /// The policy of a stored code.
    pub fn from_code(code: i16) -> Option<Self> {
        Some(match code {
            1 => Self::OwnerOnly,
            2 => Self::OwnerAgents,
            3 => Self::Contacts,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::OwnerOnly => "owner_only",
            Self::OwnerAgents => "owner_agents",
            Self::Contacts => "contacts",
        }
    }
}
