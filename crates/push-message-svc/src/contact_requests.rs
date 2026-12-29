//! Refused contact requests and pauses (docs/contact-requests.md): the settings, the errors for
//! a client that does not know them, the security log, and the `ContactPauses` API, through
//! which an operator ends a pause.

use std::sync::Arc;

use chrono::TimeDelta;
use push_domain::{Clock, ContactRequestLimits, DomainError, Event, Messaging, Notifier, Store};
use push_proto::internal::v1::{
    EndContactPauseReply, EndContactPauseRequest, contact_pauses_server,
};
use push_proto::v1::{Error, ErrorCode};
use tonic::{Code, Request, Response, Status};

use crate::config::{ConfigError, number_in};
use crate::convert::{domain_error, micros, parse_id};

/// Five refused requests in a day pause the sender for two days.
pub(crate) const DEFAULT_LIMITS: ContactRequestLimits = ContactRequestLimits {
    refused_max: 5,
    period: TimeDelta::hours(24),
    pause: TimeDelta::hours(48),
};

/// `PUSH_CONTACT_REFUSED_MAX` (0 to 1000; 0 is no pause), `PUSH_CONTACT_REFUSED_PERIOD_HOURS`
/// (1 to 720) and `PUSH_CONTACT_PAUSE_HOURS` (1 to 8760).
pub(crate) fn limits_from(
    lookup: &impl Fn(&str) -> Option<String>,
) -> Result<ContactRequestLimits, ConfigError> {
    let hours =
        |name, default, most: i64| number_in(lookup, name, default, 1..=most).map(TimeDelta::hours);
    Ok(ContactRequestLimits {
        refused_max: number_in(lookup, "PUSH_CONTACT_REFUSED_MAX", 5, 0..=1_000)?,
        period: hours("PUSH_CONTACT_REFUSED_PERIOD_HOURS", 24, 720)?,
        pause: hours("PUSH_CONTACT_PAUSE_HOURS", 48, 8_760)?,
    })
}

/// The codes of a refused contact request.
pub(crate) fn codes(error: &DomainError) -> (Code, ErrorCode) {
    match error {
        DomainError::ContactRequestsPaused { .. } => {
            (Code::ResourceExhausted, ErrorCode::ContactRequestsPaused)
        }
        _ => (Code::FailedPrecondition, ErrorCode::ContactUnavailable),
    }
}

/// `error` for a client that did not list `CAPABILITY_CONTACT_REFUSALS`: a code it knows. It is
/// still not retryable, so the client does not repeat the request by itself.
pub(crate) fn for_older_client(error: Error) -> Error {
    let code = match error.code() {
        ErrorCode::ContactUnavailable => ErrorCode::NotAllowed,
        ErrorCode::ContactRequestsPaused => ErrorCode::RateLimited,
        _ => return error,
    };
    Error {
        code: code.into(),
        paused_until: None,
        ..error
    }
}

/// Writes the start of a pause to the security log.
pub(crate) fn log_pause(event: &Event) {
    if let Event::ContactRequestsPaused {
        user,
        until,
        refused,
    } = event
    {
        tracing::warn!(
            target: "security", event = "contacts.requests_paused",
            user_id = %user.0, paused_until = %until.to_rfc3339(), refused,
            "contact requests of a user are paused: too many were refused or declined"
        );
    }
}

/// Serves `ContactPauses` over the messaging service.
pub struct ContactPausesApi<S, C, N> {
    messaging: Arc<Messaging<S, C, N>>,
}

impl<S, C, N> ContactPausesApi<S, C, N> {
    pub fn new(messaging: Arc<Messaging<S, C, N>>) -> Self {
        Self { messaging }
    }
}

#[tonic::async_trait]
impl<S, C, N> contact_pauses_server::ContactPauses for ContactPausesApi<S, C, N>
where
    S: Store + 'static,
    C: Clock + 'static,
    N: Notifier + 'static,
{
    async fn end(
        &self,
        request: Request<EndContactPauseRequest>,
    ) -> Result<Response<EndContactPauseReply>, Status> {
        let user = parse_id(&request.get_ref().user_id, "user_id", push_domain::UserId)?;
        let ended = self.messaging.end_contact_pause(user).await;
        Ok(Response::new(EndContactPauseReply {
            paused_until: ended.map_err(domain_error)?.map(micros),
        }))
    }
}

#[cfg(test)]
mod tests;
