//! The erasure request of the admin listener: `POST /v1/audit/erasures`.
//!
//! It destroys the data keys of one account up to a month, so its sealed payloads can no
//! longer be read. It is refused while `erasure` is `none` and while a legal hold is on.

use chrono::Utc;
use push_audit::Label;
use push_audit::record::Timestamp;
use push_audit::record::trail::AccessAction;
use serde::Deserialize;
use uuid::Uuid;

use super::actions::ActionError;
use super::request::Invalid;
use super::service::{TrailAdmin, unavailable};
use crate::access::{AccessEntry, AdminActor, security_line};
use crate::drain::Drain;
use crate::erasure::Month;
use crate::erasure::request::{EraseError, Erased};
use push_audit::record::Day;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ErasureBody {
    pub subject: Uuid,
    /// Why the account is erased, as a label such as `erasure_request`.
    pub reason: String,
    /// The last month to destroy, as `YYYY-MM`. Without it, every month up to now.
    #[serde(default)]
    pub through_month: Option<String>,
}

/// An erasure request that passed its checks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ErasureInput {
    pub subject: Uuid,
    pub reason: Label,
    pub through: Option<Month>,
}

/// Checks the reason and the month of a request.
pub fn validate_erasure(body: ErasureBody, _today: Day) -> Result<ErasureInput, Invalid> {
    let reason = body
        .reason
        .parse()
        .map_err(|_| Invalid("reason must be a short label such as erasure_request"))?;
    let through = body
        .through_month
        .map(|month| month.parse())
        .transpose()
        .map_err(|_| Invalid("through_month must be a month written YYYY-MM"))?;
    Ok(ErasureInput {
        subject: body.subject,
        reason,
        through,
    })
}

impl TrailAdmin {
    /// Records the access, destroys the keys and queues the `keys.destroyed` record.
    pub(super) async fn erase_subject(
        &self,
        actor: &AdminActor,
        input: ErasureInput,
    ) -> Result<Erased, ActionError> {
        let Some(eraser) = &self.eraser else {
            return Err(ActionError::ErasureOff);
        };
        if self.retention.legal_hold {
            return Err(ActionError::LegalHold);
        }
        let entry = AccessEntry {
            actor: actor.clone(),
            action: AccessAction::Erase,
            filter: None,
            records: None,
            target: Some(format!("subject:{}", input.subject)),
            export_id: None,
        };
        self.access.record(&entry).await.map_err(unavailable)?;
        let through = input
            .through
            .unwrap_or_else(|| Month::of(Timestamp(Utc::now()).day()));
        let mut drain = Drain::connect(&self.connector.options())
            .await
            .map_err(unavailable)?;
        let erased = eraser
            .erase(
                &mut drain.connection,
                &self.stores.locked,
                (input.subject, through),
                &input.reason,
            )
            .await;
        drain.close().await.map_err(unavailable)?;
        let erased = erased.map_err(|error: EraseError| unavailable(error))?;
        security_line(&entry);
        Ok(erased)
    }
}

#[cfg(test)]
mod tests;
