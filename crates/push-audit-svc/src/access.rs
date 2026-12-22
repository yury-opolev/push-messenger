//! The trail's record of an admin's access to it: an export, a status read, a load or a
//! rebuild. Each is queued in the outbox as an `audit.access` record before the answer is
//! published, so no access leaves the trail unrecorded. It also writes one `security` log line.

use async_trait::async_trait;
use chrono::Utc;
use push_audit::record::trail::{
    AccessAction, AccessFilter, ActorFilter, FilterMode, TrailAccessed,
};
use push_audit::record::{Actor, AuditRecord, Body, Payload, Timestamp};
use push_store::Connector;
use uuid::Uuid;

use crate::drain::Drain;
use crate::export::plan::DayRange;
use crate::hot::query::ActorRole;
use crate::trail::queue;

/// Who used the admin interface: an Entra user by object id, or the operator token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdminActor {
    /// The Entra object id, or the nil id for the operator token.
    pub id: Uuid,
    /// `entra:<tenant>` or `operator-token`.
    pub session: String,
    pub client_ip: Option<String>,
}

impl AdminActor {
    fn actor(&self) -> Actor {
        Actor {
            client_ip: self.client_ip.clone(),
            ..Actor::admin(self.id, &self.session)
        }
    }
}

/// The filters of a request as an access record states them.
pub fn access_filter(
    range: DayRange,
    conversation: Option<Uuid>,
    actor: Option<(Uuid, ActorRole)>,
) -> AccessFilter {
    AccessFilter {
        conversation_id: conversation,
        actor: actor.map(|(id, role)| ActorFilter {
            id,
            mode: match role {
                ActorRole::Author => FilterMode::Author,
                ActorRole::Member => FilterMode::Member,
                ActorRole::Both => FilterMode::Both,
            },
        }),
        from_day: range.from,
        to_day: range.to,
    }
}

/// What an admin did with the trail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccessEntry {
    pub actor: AdminActor,
    pub action: AccessAction,
    pub filter: Option<AccessFilter>,
    pub records: Option<u64>,
    pub target: Option<String>,
    /// The export that this record belongs to, for the intent and the completing record.
    pub export_id: Option<Uuid>,
}

#[derive(Debug, thiserror::Error)]
pub enum AccessError {
    #[error("the access cannot be recorded, so it is refused: {0}")]
    Queue(String),
}

#[async_trait]
pub trait AccessLog: Send + Sync {
    /// Records the access, or fails. Nothing is published for an access that failed to record.
    async fn record(&self, entry: &AccessEntry) -> Result<(), AccessError>;
}

/// Queues access records in the outbox, as the drain role: it has `INSERT` there and no more.
pub struct PgAccessLog {
    connector: Connector,
    /// The configuration version that every record refers to.
    version: String,
}

impl PgAccessLog {
    pub fn new(connector: Connector, version: String) -> PgAccessLog {
        PgAccessLog { connector, version }
    }
}

#[async_trait]
impl AccessLog for PgAccessLog {
    async fn record(&self, entry: &AccessEntry) -> Result<(), AccessError> {
        let failed = |error: &dyn std::fmt::Display| AccessError::Queue(error.to_string());
        let record = access_record(&self.version, entry, Utc::now());
        let mut drain = Drain::connect(&self.connector.options())
            .await
            .map_err(|error| failed(&error))?;
        let queued = queue(&mut drain.connection, &record)
            .await
            .map_err(|error| failed(&error));
        let closed = drain.close().await.map_err(|error| failed(&error));
        queued.and(closed)
    }
}

/// The `audit.access` record of `entry`, at `at`.
pub fn access_record(version: &str, entry: &AccessEntry, at: chrono::DateTime<Utc>) -> AuditRecord {
    AuditRecord {
        id: Uuid::now_v7(),
        occurred_at: Timestamp(at),
        client_ts: None,
        actor: entry.actor.actor(),
        conversation_id: None,
        members_at_time: None,
        correlation: None,
        config_version: version.to_string(),
        policy_version: None,
        body: Body::Plain(Payload::TrailAccessed(TrailAccessed {
            action: entry.action,
            filter: entry.filter.clone(),
            records: entry.records,
            target: entry.target.clone(),
            export_id: entry.export_id,
        })),
    }
}

/// Logs the access on the `security` target. Never a token, and never a record.
pub fn security_line(entry: &AccessEntry) {
    let (actor, session) = (&entry.actor.id, &entry.actor.session);
    let (ip, records) = (
        entry.actor.client_ip.as_deref().unwrap_or("unknown"),
        entry.records,
    );
    let (action, target_name) = (&entry.action, entry.target.as_deref());
    tracing::info!(target: "security", event = "audit.admin.access", action = ?action, actor = %actor,
        session = %session, ip, records, target_name, "an admin accessed the audit trail");
}

#[cfg(test)]
mod tests;
