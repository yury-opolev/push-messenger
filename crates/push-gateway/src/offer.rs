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
    /// Files are offered and the client advertised them too; otherwise its files reach it
    /// as text.
    pub(crate) files_active: bool,
    /// The client shows audit disclosure; otherwise audit entries go through the fallback.
    pub(crate) audit_active: bool,
    /// Reactions are served and the client advertised them; otherwise nothing of them
    /// reaches it.
    pub(crate) reactions_active: bool,
    /// The same for unseen reactions, which need reactions too.
    pub(crate) reactions_seen_active: bool,
    /// Calls are active, and both sides serve video in them.
    pub(crate) video_active: bool,
    /// Both sides know the errors of a refused contact request.
    pub(crate) contact_refusals_active: bool,
    /// Both sides know the event of changed computers.
    pub(crate) computers_active: bool,
    /// The user's audit status for `Ready`, while message-svc records for the audit trail.
    pub(crate) audit: Option<AuditSelf>,
    /// The file size limit and the user's storage left, for Ready when files are offered.
    pub(crate) file_limits: (u64, Option<u64>),
    /// One device of the user may be connected at a time.
    pub(crate) one_device: bool,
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
    let files_active = served(attachments_enabled, Capability::Attachments)
        && active(true, Capability::FileAttachments)
        && attachments_active;
    active(true, Capability::AuditDisclosure);
    // Only agents send actions, and a client from before reactions gets the frames it always
    // got, so Ready lists these only for a client that advertised them.
    let mut asked = |capability: Capability| {
        let both = served(true, capability) && advertised.contains(&i32::from(capability));
        capabilities.extend(both.then_some(capability));
        both
    };
    asked(Capability::AgentActions);
    let reactions_active = asked(Capability::Reactions);
    let reactions_seen_active = reactions_active && asked(Capability::ReactionsSeen);
    let video_active = calls_active && asked(Capability::VideoCalls);
    let contact_refusals_active = asked(Capability::ContactRefusals);
    let computers_active = asked(Capability::Computers);
    // Only the agent of a session is served this, and its program need not ask for it.
    let tells_ends = served(true, Capability::WorkFinished);
    capabilities.extend(tells_ends.then_some(Capability::WorkFinished));
    Offer {
        capabilities,
        calls_active,
        attachments_active,
        files_active,
        audit_active: advertised.contains(&i32::from(Capability::AuditDisclosure)),
        reactions_active,
        reactions_seen_active,
        video_active,
        contact_refusals_active,
        computers_active,
        one_device: response.one_device,
        audit: response.audit,
        file_limits: (
            response.attachment_max_file_bytes,
            response.attachment_quota_remaining,
        ),
    }
}

impl Offer {
    /// What the client shows; the rest goes through the fallbacks.
    pub(crate) fn shown(&self) -> Shown {
        Shown {
            attachments: self.attachments_active,
            files: self.files_active,
            audit: self.audit_active,
            reactions: self.reactions_active,
            reactions_seen: self.reactions_seen_active,
            video: self.video_active,
            contact_refusals: self.contact_refusals_active,
            computers: self.computers_active,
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
            if self.capabilities.contains(&Capability::FileAttachments) {
                (
                    ready.attachment_max_file_bytes,
                    ready.attachment_quota_remaining,
                ) = self.file_limits;
            }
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
            ..IdentifyResponse::default()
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
            ..IdentifyResponse::default()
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
    fn video_is_active_only_with_calls_and_when_both_sides_list_it() {
        let ids = [Capability::Calls, Capability::VideoCalls].map(i32::from);
        let [calls, video] = ids;
        let served = |capabilities: &[i32]| IdentifyResponse {
            capabilities: capabilities.to_vec(),
            ..IdentifyResponse::default()
        };
        let new = offer(true, false, &served(&ids), &ids);
        assert_eq!(
            new.capabilities,
            [Capability::Calls, Capability::VideoCalls]
        );
        assert!(new.shown().video);

        let without: [(bool, &[i32], &[i32]); 4] = [
            (true, &ids, &[calls]),
            (true, &[calls], &ids),
            (true, &ids, &[video]),
            (false, &ids, &ids),
        ];
        for (enabled, served_ids, advertised) in without {
            let old = offer(enabled, false, &served(served_ids), advertised);
            assert!(!old.capabilities.contains(&Capability::VideoCalls));
            assert!(!old.shown().video);
        }
    }

    #[test]
    fn file_limits_reach_ready_only_when_both_capabilities_are_offered() {
        let (images, files) = (
            i32::from(Capability::Attachments),
            i32::from(Capability::FileAttachments),
        );
        let limits = |capabilities: Vec<i32>| IdentifyResponse {
            capabilities,
            attachment_max_file_bytes: 25,
            attachment_quota_remaining: Some(7),
            ..IdentifyResponse::default()
        };
        let ready = |offer: &Offer| {
            let mut ready = Body::Ready(push_proto::v1::Ready::default());
            offer.complete(&mut ready, 10);
            let Body::Ready(ready) = ready else {
                panic!("still ready");
            };
            (
                ready.attachment_max_bytes,
                ready.attachment_max_file_bytes,
                ready.attachment_quota_remaining,
            )
        };
        let both = offer(false, true, &limits(vec![images, files]), &[images, files]);
        assert_eq!(
            both.capabilities,
            vec![Capability::Attachments, Capability::FileAttachments]
        );
        assert_eq!(ready(&both), (10, 25, Some(7)));
        let old_client = offer(false, true, &limits(vec![images, files]), &[images]);
        assert_eq!(ready(&old_client), (10, 25, Some(7)));
        let images_only = offer(false, true, &limits(vec![images]), &[images, files]);
        assert_eq!(images_only.capabilities, vec![Capability::Attachments]);
        assert_eq!(ready(&images_only), (10, 0, None));
        let files_only = offer(false, true, &limits(vec![files]), &[images, files]);
        assert!(files_only.capabilities.is_empty());
        assert_eq!(ready(&files_only), (0, 0, None));
        let gateway_off = offer(false, false, &limits(vec![images, files]), &[images, files]);
        assert_eq!(ready(&gateway_off), (0, 0, None));
    }

    #[test]
    fn files_are_shown_only_when_attachments_and_files_are_both_offered_and_advertised() {
        let (images, files) = (
            i32::from(Capability::Attachments),
            i32::from(Capability::FileAttachments),
        );
        let serving = IdentifyResponse {
            capabilities: vec![images, files],
            ..IdentifyResponse::default()
        };
        let shown = |response: &IdentifyResponse, advertised: &[i32]| {
            let shown = offer(false, true, response, advertised).shown();
            (shown.attachments, shown.files)
        };
        assert_eq!(shown(&serving, &[images, files]), (true, true));
        assert_eq!(shown(&serving, &[images]), (true, false));
        assert_eq!(shown(&serving, &[files]), (false, false));
        let images_only = IdentifyResponse {
            capabilities: vec![images],
            ..IdentifyResponse::default()
        };
        assert_eq!(shown(&images_only, &[images, files]), (true, false));
    }

    #[test]
    fn agent_actions_are_offered_only_when_served_and_advertised() {
        let actions = i32::from(Capability::AgentActions);
        let serving = IdentifyResponse {
            capabilities: vec![actions],
            ..IdentifyResponse::default()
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
    fn reactions_are_offered_and_shown_only_when_served_and_advertised() {
        let reactions = i32::from(Capability::Reactions);
        let serving = IdentifyResponse {
            capabilities: vec![reactions],
            ..IdentifyResponse::default()
        };
        let new = offer(false, false, &serving, &[reactions]);
        assert_eq!(new.capabilities, [Capability::Reactions]);
        assert!(new.shown().reactions);
        for old in [
            offer(false, false, &serving, &[]),
            offer(false, false, &IdentifyResponse::default(), &[reactions]),
        ] {
            assert!(old.capabilities.is_empty() && !old.shown().reactions);
        }
    }

    #[test]
    fn the_errors_of_refused_requests_are_offered_only_when_both_sides_know_them() {
        let refusals = i32::from(Capability::ContactRefusals);
        let serving = IdentifyResponse {
            capabilities: vec![refusals],
            ..IdentifyResponse::default()
        };
        let new = offer(false, false, &serving, &[refusals]);
        assert_eq!(new.capabilities, [Capability::ContactRefusals]);
        assert!(new.shown().contact_refusals);
        for old in [
            offer(false, false, &serving, &[]),
            offer(false, false, &IdentifyResponse::default(), &[refusals]),
        ] {
            assert!(old.capabilities.is_empty() && !old.shown().contact_refusals);
        }
    }

    #[test]
    fn changed_computers_are_told_only_to_a_client_that_asks() {
        let computers = i32::from(Capability::Computers);
        let serving = IdentifyResponse {
            capabilities: vec![computers],
            ..IdentifyResponse::default()
        };
        let event = Body::ComputersEvent(push_proto::v1::ComputersEvent::default());
        let new = offer(false, false, &serving, &[computers]);
        assert_eq!(new.capabilities, [Capability::Computers]);
        assert!(new.shown().takes(&event));
        let old = offer(false, false, &serving, &[]);
        assert!(old.capabilities.is_empty() && !old.shown().takes(&event));
    }

    /// message-svc offers it to the agent of a session only, and its bridge need not ask.
    #[test]
    fn a_session_learns_that_it_may_tell_an_end_of_work() {
        let serving = IdentifyResponse {
            capabilities: vec![Capability::WorkFinished.into()],
            ..IdentifyResponse::default()
        };
        let session = offer(false, false, &serving, &[]);
        assert_eq!(session.capabilities, [Capability::WorkFinished]);
        let other = offer(false, false, &IdentifyResponse::default(), &[]);
        assert!(other.capabilities.is_empty());
    }

    #[test]
    fn unseen_reactions_are_offered_only_together_with_reactions() {
        let both = [Capability::Reactions, Capability::ReactionsSeen];
        let ids = both.map(i32::from);
        let serving = IdentifyResponse {
            capabilities: ids.to_vec(),
            ..IdentifyResponse::default()
        };
        let new = offer(false, false, &serving, &ids);
        assert_eq!(new.capabilities, both);
        assert!(new.shown().reactions_seen);
        for advertised in [&ids[..1], &ids[1..], &[]] {
            let old = offer(false, false, &serving, advertised);
            assert!(!old.capabilities.contains(&Capability::ReactionsSeen));
            assert!(!old.shown().reactions_seen);
        }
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
            ..IdentifyResponse::default()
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
