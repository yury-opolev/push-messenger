//! What the server offers a connection, from message-svc's answer to Identify and the
//! gateway's own settings, and which of it the client takes.

use push_proto::internal::v1::IdentifyResponse;
use push_proto::v1::frame::Body;
use push_proto::v1::{AuditSelf, Capability};

use crate::fallback::Shown;

/// What the server offers a connection, and which offers the client takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Offer {
    /// `Ready.capabilities`.
    pub(crate) capabilities: Vec<Capability>,
    /// Calls are offered and the client advertised them.
    pub(crate) calls_active: bool,
    /// Attachments are offered and the client advertised them; otherwise every `Deliver`
    /// goes through the fallback ([`crate::fallback`]).
    pub(crate) attachments_active: bool,
    /// The client shows audit disclosure; otherwise audit entries go through the fallback.
    pub(crate) audit_active: bool,
    /// The user's audit status for `Ready`, while message-svc records for the audit trail.
    pub(crate) audit: Option<AuditSelf>,
}

/// What the server offers a connection: each feature the gateway has enabled
/// (`calls_enabled`, `attachments_enabled`) and message-svc offered; and which of them
/// are active, the client having `advertised` them too.
pub(crate) fn offer(
    calls_enabled: bool,
    attachments_enabled: bool,
    response: &IdentifyResponse,
    advertised: &[i32],
) -> Offer {
    let served = |enabled: bool, capability: Capability| {
        enabled && response.capabilities.contains(&i32::from(capability))
    };
    let mut capabilities = Vec::new();
    let mut active = |enabled: bool, capability: Capability| {
        if !served(enabled, capability) {
            return false;
        }
        capabilities.push(capability);
        advertised.contains(&i32::from(capability))
    };
    let calls_active = active(calls_enabled, Capability::Calls);
    let attachments_active = active(attachments_enabled, Capability::Attachments);
    active(true, Capability::AuditDisclosure);
    // Only agents send actions, so Ready lists the feature for a client that advertised it.
    if served(true, Capability::AgentActions)
        && advertised.contains(&i32::from(Capability::AgentActions))
    {
        capabilities.push(Capability::AgentActions);
    }
    Offer {
        capabilities,
        calls_active,
        attachments_active,
        audit_active: advertised.contains(&i32::from(Capability::AuditDisclosure)),
        audit: response.audit,
    }
}

impl Offer {
    /// What the client shows; the rest goes through the fallbacks.
    pub(crate) fn shown(&self) -> Shown {
        Shown {
            attachments: self.attachments_active,
            audit: self.audit_active,
        }
    }

    /// Completes `ready` with what the offer adds: the attachment size limit when
    /// attachments are offered, and the user's audit status.
    pub(crate) fn complete(&self, ready: &mut Body, attachment_max_bytes: u64) {
        let Body::Ready(ready) = ready else {
            return;
        };
        if self.capabilities.contains(&Capability::Attachments) {
            ready.attachment_max_bytes = attachment_max_bytes;
        }
        ready.audit = self.audit;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_are_offered_only_when_both_services_serve_them_and_active_when_advertised() {
        let calls = i32::from(Capability::Calls);
        let serving = IdentifyResponse {
            capabilities: vec![calls],
            audit: None,
        };
        let old = IdentifyResponse::default();
        let offered = |enabled, response: &IdentifyResponse, advertised: &[i32]| {
            let offer = offer(enabled, false, response, advertised);
            (offer.capabilities, offer.calls_active)
        };
        assert_eq!(
            offered(true, &serving, &[calls]),
            (vec![Capability::Calls], true)
        );
        assert_eq!(
            offered(true, &serving, &[]),
            (vec![Capability::Calls], false)
        );
        assert_eq!(offered(false, &serving, &[calls]), (Vec::new(), false));
        assert_eq!(offered(true, &old, &[calls]), (Vec::new(), false));
    }

    #[test]
    fn attachments_are_offered_when_both_services_serve_them_and_active_when_advertised() {
        let (calls, images) = (
            i32::from(Capability::Calls),
            i32::from(Capability::Attachments),
        );
        let serving = IdentifyResponse {
            capabilities: vec![calls, images],
            audit: None,
        };
        let both = offer(true, true, &serving, &[calls, images]);
        assert_eq!(
            both.capabilities,
            vec![Capability::Calls, Capability::Attachments]
        );
        assert!(both.calls_active && both.attachments_active);
        let old_client = offer(false, true, &serving, &[]);
        assert_eq!(old_client.capabilities, vec![Capability::Attachments]);
        assert!(!old_client.attachments_active);
        let gateway_off = offer(false, false, &serving, &[images]);
        assert!(gateway_off.capabilities.is_empty() && !gateway_off.attachments_active);
        let svc_off = offer(true, true, &IdentifyResponse::default(), &[images]);
        assert!(svc_off.capabilities.is_empty() && !svc_off.attachments_active);
    }

    #[test]
    fn agent_actions_are_offered_only_when_served_and_advertised() {
        let actions = i32::from(Capability::AgentActions);
        let serving = IdentifyResponse {
            capabilities: vec![actions],
            audit: None,
        };
        let offered = |response: &IdentifyResponse, advertised: &[i32]| {
            offer(false, false, response, advertised).capabilities
        };
        assert_eq!(
            offered(&serving, &[actions]),
            vec![Capability::AgentActions]
        );
        assert!(offered(&serving, &[]).is_empty());
        assert!(offered(&IdentifyResponse::default(), &[actions]).is_empty());
    }

    #[test]
    fn audit_is_offered_while_message_svc_records_and_shown_when_advertised() {
        let audit = AuditSelf {
            enabled: true,
            opt_out_available: true,
            opted_out: false,
            agent_arguments: false,
        };
        let recording = IdentifyResponse {
            capabilities: vec![i32::from(Capability::AuditDisclosure)],
            audit: Some(audit),
        };
        let new_client = offer(
            false,
            false,
            &recording,
            &[i32::from(Capability::AuditDisclosure)],
        );
        assert_eq!(new_client.capabilities, vec![Capability::AuditDisclosure]);
        assert!(new_client.shown().audit);
        let old_client = offer(false, false, &recording, &[]);
        assert!(!old_client.shown().audit);
        let mut ready = Body::Ready(push_proto::v1::Ready::default());
        old_client.complete(&mut ready, 99);
        let Body::Ready(ready) = ready else {
            panic!("still ready");
        };
        assert_eq!((ready.audit, ready.attachment_max_bytes), (Some(audit), 0));
        let off = offer(false, false, &IdentifyResponse::default(), &[]);
        let mut ready = Body::Ready(push_proto::v1::Ready::default());
        off.complete(&mut ready, 99);
        assert_eq!(ready, Body::Ready(push_proto::v1::Ready::default()));
    }
}
