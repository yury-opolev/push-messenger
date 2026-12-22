//! What a connection advertises in `Identify` and takes from `Ready`.

use std::sync::atomic::Ordering;

use push_proto::v1::{self, Capability};

use super::Connection;
use crate::agent_actions;

/// What `Identify` advertises: each feature the app asked for. Audit disclosure is always
/// advertised: the store keeps an `audit_recording` entry as a system entry, so the gateway
/// must not turn it into a text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Advertise {
    pub calls: bool,
    pub attachments: bool,
    pub agent_actions: bool,
}

pub(super) fn capabilities(advertise: Advertise) -> Vec<i32> {
    let mut capabilities = vec![Capability::AuditDisclosure.into()];
    let optional = [
        (advertise.calls, Capability::Calls),
        (advertise.attachments, Capability::Attachments),
        (advertise.agent_actions, Capability::AgentActions),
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
            attachments: self.advertise_attachments,
            agent_actions: self.advertise_agent_actions,
        }
    }

    /// Keeps what `ready` offers: calls, attachments, the audit status and agent actions.
    /// Returns whether attachments are offered.
    pub(super) fn take_offers(&self, ready: &v1::Ready, advertised_calls: bool) -> bool {
        let calls = advertised_calls && ready.capabilities.contains(&Capability::Calls.into());
        self.shared.set_calls_offered(Some(calls));
        let attachments = ready.capabilities.contains(&Capability::Attachments.into());
        let max_bytes = if attachments {
            ready.attachment_max_bytes
        } else {
            0
        };
        let limit = &self.shared.attachment_max_bytes;
        limit.store(max_bytes, Ordering::SeqCst);
        self.shared.take_audit_status(ready.audit.as_ref());
        let offer = agent_actions::offered(self.advertise_agent_actions, ready);
        self.shared.agent_actions.set(offer);
        attachments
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
            agent_actions: false,
        };
        let all = Advertise {
            calls: true,
            attachments: true,
            agent_actions: true,
        };
        let audit = i32::from(Capability::AuditDisclosure);

        assert_eq!(capabilities(none), [audit]);
        assert_eq!(
            capabilities(all),
            [
                audit,
                Capability::Calls.into(),
                Capability::Attachments.into(),
                Capability::AgentActions.into()
            ]
        );
        let only_actions = Advertise {
            agent_actions: true,
            ..none
        };
        assert_eq!(
            capabilities(only_actions),
            [audit, Capability::AgentActions.into()]
        );
    }
}
