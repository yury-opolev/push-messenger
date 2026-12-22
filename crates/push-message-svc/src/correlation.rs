//! The correlation ids of a send or of an agent action, from the wire to the domain.

use push_domain::SendCorrelation;
use push_proto::v1::Send;
use tonic::Status;
use uuid::Uuid;

use crate::convert::{invalid, parse_id};

/// An id field that may be empty. A field of another length is `INVALID`.
pub(crate) fn optional_id(bytes: &[u8], field: &str) -> Result<Option<Uuid>, Status> {
    match bytes.is_empty() {
        true => Ok(None),
        false => parse_id(bytes, field, std::convert::identity).map(Some),
    }
}

/// The ids of a send, if it carries any. A turn or trigger without a correlation id is
/// `INVALID`.
pub(crate) fn from_send(send: &Send) -> Result<Option<SendCorrelation>, Status> {
    from_ids(
        &send.correlation_id,
        &send.turn_id,
        &send.trigger_message_id,
    )
}

/// The three ids as a correlation, or `None` when all are empty.
pub(crate) fn from_ids(
    correlation: &[u8],
    turn: &[u8],
    trigger: &[u8],
) -> Result<Option<SendCorrelation>, Status> {
    let turn_id = optional_id(turn, "turn_id")?;
    let trigger_message_id = optional_id(trigger, "trigger_message_id")?;
    let Some(correlation_id) = optional_id(correlation, "correlation_id")? else {
        return match turn_id.or(trigger_message_id) {
            None => Ok(None),
            Some(_) => Err(invalid(
                "turn_id and trigger_message_id need correlation_id",
            )),
        };
    };
    Ok(Some(SendCorrelation {
        correlation_id,
        turn_id,
        trigger_message_id,
    }))
}
