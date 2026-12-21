//! The records that push-audit itself adds to the trail: the settings when they change, and
//! the outages of the sink. It queues them in the outbox, like message-svc, so the drain
//! chains them in order with the rest.

use chrono::{DateTime, Utc};
use push_audit::record::{Actor, AuditRecord, Body, Payload, Timestamp};
use push_audit::{AuditConfig, canonical_json};
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::archive::ArchiveError;

/// What the trail's own records take from the settings.
#[derive(Clone, Debug, PartialEq)]
pub struct Trail {
    /// The configuration version that every record refers to.
    pub version: String,
    /// The effective settings, without secrets, for the `audit.config` record.
    pub settings: Value,
    /// `buffer.maxRecords`: the bound of the outbox.
    pub bound: i64,
    /// An archive that nothing proves locked, for `archive.unverified`.
    pub unverified: Option<Unverified>,
}

/// An archive that nothing proves locked, and the start of push-audit that runs with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unverified {
    /// The kind of store, such as `file`.
    pub backend: &'static str,
    /// A fresh id for each start of push-audit.
    pub run: Uuid,
}

impl Trail {
    pub fn of(config: &AuditConfig) -> Trail {
        Trail {
            version: config.version().to_string(),
            settings: config.redacted_settings(),
            bound: config.buffer.max_records,
            unverified: None,
        }
    }

    /// A record of the service itself at `at`.
    pub(crate) fn record(&self, at: DateTime<Utc>, payload: Payload) -> AuditRecord {
        AuditRecord {
            id: Uuid::now_v7(),
            occurred_at: Timestamp(at),
            client_ts: None,
            actor: Actor::service(),
            conversation_id: None,
            members_at_time: None,
            correlation: None,
            config_version: self.version.clone(),
            policy_version: None,
            body: Body::Plain(payload),
        }
    }
}

/// Queues `record` in the outbox, in the drainer's transaction.
pub(crate) async fn queue(
    transaction: &mut PgConnection,
    record: &AuditRecord,
) -> Result<(), ArchiveError> {
    let value = serde_json::to_value(record)
        .map_err(|error| ArchiveError::Invalid(format!("a record of the trail: {error}")))?;
    let payload = canonical_json(&value)?;
    sqlx::query(
        "INSERT INTO messaging.audit_outbox (occurred_at, kind, payload, config_version) \
         VALUES ($1, $2, $3, $4)",
    )
    .bind(record.occurred_at.0)
    .bind(record.body.kind().as_str())
    .bind(payload)
    .bind(&record.config_version)
    .execute(transaction)
    .await
    .map_err(|error| ArchiveError::Ledger(error.to_string()))?;
    Ok(())
}
