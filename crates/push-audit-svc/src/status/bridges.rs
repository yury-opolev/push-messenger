//! What the agents' bridges report about their support for agent actions, read from the
//! messaging database: which agents there are, and which of them reported in seven days.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use push_store::Connector;
use sqlx::{Connection, PgConnection};
use uuid::Uuid;

use super::sources::{BridgeReport, StatusError};
use super::{BridgeDetail, BridgeStatus, SilentAgent};

/// The agents without a report are listed up to this many.
const SILENT_LISTED: i64 = 100;

const AGENTS: &str = "SELECT count(*) FROM messaging.agent_owner";

const REPORTING: &str = "SELECT count(*) FROM messaging.agent_owner o \
    JOIN messaging.audit_agent_client c ON c.agent_id = o.agent_user_id \
    WHERE c.reported_at > now() - interval '7 days'";

const SILENT: &str = "SELECT o.agent_user_id, c.reported_at FROM messaging.agent_owner o \
    LEFT JOIN messaging.audit_agent_client c ON c.agent_id = o.agent_user_id \
    WHERE c.reported_at IS NULL OR c.reported_at <= now() - interval '7 days' \
    ORDER BY o.agent_user_id LIMIT $1";

/// Reads the reports with the drain role, which may read nothing else about agents.
pub struct PgBridgeReport {
    connector: Connector,
}

impl PgBridgeReport {
    pub fn new(connector: Connector) -> Self {
        Self { connector }
    }
}

fn failed(error: sqlx::Error) -> StatusError {
    StatusError::Read(error.to_string())
}

async fn read(connection: &mut PgConnection) -> Result<BridgeDetail, StatusError> {
    let agents: i64 = sqlx::query_scalar(AGENTS)
        .fetch_one(&mut *connection)
        .await
        .map_err(failed)?;
    let reporting: i64 = sqlx::query_scalar(REPORTING)
        .fetch_one(&mut *connection)
        .await
        .map_err(failed)?;
    let silent: Vec<(Uuid, Option<DateTime<Utc>>)> = sqlx::query_as(SILENT)
        .bind(SILENT_LISTED)
        .fetch_all(&mut *connection)
        .await
        .map_err(failed)?;
    Ok(BridgeDetail {
        agents,
        reporting,
        without_support: silent
            .into_iter()
            .map(|(agent_id, last_report)| SilentAgent {
                agent_id,
                last_report,
            })
            .collect(),
    })
}

#[async_trait]
impl BridgeReport for PgBridgeReport {
    async fn report(&self) -> Result<BridgeStatus, StatusError> {
        let mut connection = PgConnection::connect_with(&self.connector.options())
            .await
            .map_err(failed)?;
        let detail = read(&mut connection).await;
        let _ = connection.close().await;
        Ok(BridgeStatus {
            tracked: true,
            detail: Some(detail?),
        })
    }
}
