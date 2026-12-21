//! The ids that tie a send to the agent turn that made it, for the audit trail.

use push_audit::record::Correlation;
use uuid::Uuid;

/// What a client claims about the turn behind a message. Only the `message.sent` record
/// holds it: the entry never stores it, so no recipient receives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendCorrelation {
    pub correlation_id: Uuid,
    pub turn_id: Option<Uuid>,
    /// The message that prompted the turn.
    pub trigger_message_id: Option<Uuid>,
}

impl From<SendCorrelation> for Correlation {
    fn from(ids: SendCorrelation) -> Self {
        Correlation {
            correlation_id: ids.correlation_id,
            turn_id: ids.turn_id,
            trigger_message_id: ids.trigger_message_id,
        }
    }
}
