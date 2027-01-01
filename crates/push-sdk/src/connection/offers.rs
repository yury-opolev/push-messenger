//! What a connection advertises in `Identify` and takes from `Ready`.

use std::sync::atomic::Ordering;

use push_proto::v1::{self, Capability};

use super::Connection;
use crate::agent_actions;

/// What `Identify` advertises: each feature the app asked for. Audit disclosure is always
/// advertised: the store keeps an `audit_recording` entry as a system entry, so the gateway
/// must not turn it into a text. So are the errors of refused contact requests: the SDK knows
/// them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Advertise {
    pub calls: bool,
    pub attachments: bool,
    pub files: bool,
    pub agent_actions: bool,
    pub reactions: bool,
}

/// The features the app asked for in its [`crate::Config`], other than calls.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Features {
    pub attachments: bool,
    pub files: bool,
    pub agent_actions: bool,
    pub reactions: bool,
}

impl Features {
    pub(crate) fn of(config: &crate::Config) -> Self {
        Self {
            attachments: config.attachments,
            files: config.files,
            agent_actions: config.agent_actions,
            reactions: config.reactions,
        }
    }
}

/// What the serving connection takes of attachments, files and reactions: both sides list it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Offered {
    pub attachments: bool,
    pub files: bool,
    pub reactions: bool,
}

pub(super) fn capabilities(advertise: Advertise) -> Vec<i32> {
    let mut capabilities = vec![
        Capability::AuditDisclosure.into(),
        Capability::ContactRefusals.into(),
    ];
    let optional = [
        (advertise.calls, Capability::Calls),
        (advertise.attachments, Capability::Attachments),
        (advertise.files, Capability::FileAttachments),
        (advertise.agent_actions, Capability::AgentActions),
        (advertise.reactions, Capability::Reactions),
    ];
    capabilities.extend(
        optional
            .into_iter()
            .filter_map(|(wanted, capability)| wanted.then_some(i32::from(capability))),
    );
    capabilities
}

impl Connection {
    /// What the next `Identify` advertises; `calls` is read when the connection starts.
    pub(super) fn advertise(&self, calls: bool) -> Advertise {
        Advertise {
            calls,
            attachments: self.features.attachments,
            files: self.features.files,
            agent_actions: self.features.agent_actions,
            reactions: self.features.reactions,
        }
    }

    /// Keeps what `ready` offers: calls, attachments, files, the audit status and agent
    /// actions. Returns what the app both asked for and the server offers.
    pub(super) fn take_offers(&self, ready: &v1::Ready, advertised_calls: bool) -> Offered {
        let calls = advertised_calls && ready.capabilities.contains(&Capability::Calls.into());
        self.shared.set_calls_offered(Some(calls));
        let offers = |capability: Capability| ready.capabilities.contains(&capability.into());
        let attachments = offers(Capability::Attachments);
        let max_bytes = if attachments {
            ready.attachment_max_bytes
        } else {
            0
        };
        let limit = &self.shared.attachment_max_bytes;
        limit.store(max_bytes, Ordering::SeqCst);
        let files = self.features.files && offers(Capability::FileAttachments);
        self.shared.files.take(ready, files);
        self.shared.take_audit_status(ready.audit.as_ref());
        let offer = agent_actions::offered(self.features.agent_actions, ready);
        self.shared.agent_actions.set(offer);
        let reactions = self.features.reactions && offers(Capability::Reactions);
        self.shared.reactions.store(reactions, Ordering::SeqCst);
        let takes_ends = offers(Capability::WorkFinished);
        self.shared.takes_ends.store(takes_ends, Ordering::SeqCst);
        Offered {
            attachments: self.features.attachments && attachments,
            files,
            reactions,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_optional_feature_is_advertised_only_when_asked_for() {
        let none = Advertise {
            calls: false,
            attachments: false,
            files: false,
            agent_actions: false,
            reactions: false,
        };
        let all = Advertise {
            calls: true,
            attachments: true,
            files: true,
            agent_actions: true,
            reactions: true,
        };
        let audit = i32::from(Capability::AuditDisclosure);
        let refusals = i32::from(Capability::ContactRefusals);

        assert_eq!(capabilities(none), [audit, refusals]);
        assert_eq!(
            capabilities(all),
            [
                audit,
                refusals,
                Capability::Calls.into(),
                Capability::Attachments.into(),
                Capability::FileAttachments.into(),
                Capability::AgentActions.into(),
                Capability::Reactions.into()
            ]
        );
        let only_actions = Advertise {
            agent_actions: true,
            ..none
        };
        assert_eq!(
            capabilities(only_actions),
            [audit, refusals, Capability::AgentActions.into()]
        );
        let only_files = Advertise {
            files: true,
            ..none
        };
        assert_eq!(
            capabilities(only_files),
            [audit, refusals, Capability::FileAttachments.into()]
        );
    }
}
