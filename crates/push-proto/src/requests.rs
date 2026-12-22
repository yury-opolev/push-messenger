//! Shorthands for request bodies.

use prost::Message;

use crate::codec::MAX_AGENT_BATCH_BYTES;
use crate::internal::v1::UploadStart;
use crate::v1::{RecordAgentActions, RedeemInvite};

impl UploadStart {
    /// The start of an image upload by a device, as the gateway verified it from the bearer
    /// token issued at `issued_at`.
    pub fn image(
        user_id: Vec<u8>,
        device_id: Vec<u8>,
        issued_at: i64,
        declared_type: impl Into<String>,
        content_length: Option<u64>,
    ) -> Self {
        Self {
            user_id,
            device_id,
            issued_at,
            declared_type: declared_type.into(),
            content_length,
            ..Self::default()
        }
    }
}

impl RedeemInvite {
    /// A redeem of `code` that confirms no audit notice, as clients from before the notice
    /// send it.
    pub fn of(code: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            confirmed_recorded: None,
        }
    }
}

impl RecordAgentActions {
    /// Whether the batch fits in one frame, with room for the request's other fields. A bigger
    /// batch would close the connection, so split it.
    pub fn fits_in_frame(&self) -> bool {
        self.encoded_len() <= MAX_AGENT_BATCH_BYTES
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::{MAX_FRAME_BYTES, encode_frame};
    use crate::v1::frame::Body;
    use crate::v1::{AgentAction, AgentToolCall, Request, agent_action, request};

    fn batch_of(actions: usize, argument_bytes: usize) -> RecordAgentActions {
        let call = AgentToolCall {
            arguments_json: "a".repeat(argument_bytes),
            ..AgentToolCall::default()
        };
        let action = AgentAction {
            event: Some(agent_action::Event::ToolCall(call)),
            ..AgentAction::default()
        };
        RecordAgentActions {
            actions: vec![action; actions],
            ..RecordAgentActions::default()
        }
    }

    #[test]
    fn a_batch_that_fits_is_a_frame_the_gateway_takes_and_a_bigger_one_is_not() {
        let fits = batch_of(24, 4096);
        let frame = Body::Request(Request {
            request_id: u64::MAX,
            body: Some(request::Body::RecordAgentActions(fits.clone())),
        });

        assert!(fits.fits_in_frame());
        assert!(encode_frame(frame).len() <= MAX_FRAME_BYTES);
        assert!(!batch_of(100, 4096).fits_in_frame(), "100 actions of 4 KiB");
    }

    #[test]
    fn a_plain_redeem_confirms_nothing() {
        let redeem = RedeemInvite::of("ABCDEFGHJK");
        assert_eq!(
            (redeem.code.as_str(), redeem.confirmed_recorded),
            ("ABCDEFGHJK", None)
        );
    }

    #[test]
    fn an_image_upload_starts_without_a_file_kind_or_digest() {
        let start = UploadStart::image(vec![1; 16], vec![2; 16], 9, "image/png", Some(5));
        assert_eq!(start.declared_type, "image/png");
        assert_eq!((start.content_length, start.issued_at), (Some(5), 9));
        assert_eq!(start.kind(), crate::v1::AttachmentKind::Unspecified);
        assert!(start.content_sha256.is_empty() && start.file_name.is_empty());
    }
}
