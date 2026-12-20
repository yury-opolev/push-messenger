//! The audit tables of the `messaging` schema: the outbox, the recording state of each
//! conversation and the opt-outs (migration 0016).

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use push_audit::record::AuditRecord;
use push_domain::audit::{
    AuditMember, AuditTx, OptOutChange, OutboxRow, RecordedMessage, RecordingState, decode_record,
    encode_record,
};
use push_domain::{ConversationId, DomainResult, MessageId, UserId};
use sqlx::Row;
use uuid::Uuid;

use crate::error::store_error;
use crate::store::PgTx;

#[async_trait]
impl AuditTx for PgTx {
    async fn audit_members(&mut self, users: &[UserId]) -> DomainResult<Vec<AuditMember>> {
        let ids: Vec<Uuid> = users.iter().map(|user| user.0).collect();
        let rows = sqlx::query(
            "SELECT u.user_id, o.owner_user_id, coalesce(x.opted_out, false) AS opted_out \
             FROM unnest($1::uuid[]) WITH ORDINALITY AS u(user_id, position) \
             LEFT JOIN messaging.agent_owner o ON o.agent_user_id = u.user_id \
             LEFT JOIN messaging.audit_opt_out x ON x.user_id = u.user_id \
             ORDER BY u.position",
        )
        .bind(ids)
        .fetch_all(self.conn())
        .await
        .map_err(store_error)?;
        rows.iter()
            .map(|row| {
                Ok(AuditMember {
                    user: UserId(row.try_get("user_id")?),
                    owner: row.try_get::<Option<Uuid>, _>("owner_user_id")?.map(UserId),
                    opted_out: row.try_get("opted_out")?,
                })
            })
            .collect::<Result<_, sqlx::Error>>()
            .map_err(store_error)
    }

    async fn set_audit_opt_out(&mut self, change: OptOutChange) -> DomainResult<()> {
        sqlx::query(
            "INSERT INTO messaging.audit_opt_out (user_id, opted_out, changed_at, changed_by) \
             VALUES ($1, $2, $3, $4) \
             ON CONFLICT (user_id) DO UPDATE SET opted_out = EXCLUDED.opted_out, \
             changed_at = EXCLUDED.changed_at, changed_by = EXCLUDED.changed_by",
        )
        .bind(change.user.0)
        .bind(change.opted_out)
        .bind(change.at)
        .bind(change.changed_by.0)
        .execute(self.conn())
        .await
        .map_err(store_error)?;
        Ok(())
    }

    async fn audit_recording(
        &mut self,
        conversation: ConversationId,
    ) -> DomainResult<Option<RecordingState>> {
        let row: Option<(bool, bool)> = sqlx::query_as(
            "SELECT recorded, snapshot_due FROM messaging.audit_conversation_state \
             WHERE conversation_id = $1",
        )
        .bind(conversation.0)
        .fetch_optional(self.conn())
        .await
        .map_err(store_error)?;
        Ok(row.map(|(recorded, snapshot_due)| RecordingState {
            recorded,
            snapshot_due,
        }))
    }

    async fn set_audit_recording(
        &mut self,
        conversation: ConversationId,
        state: RecordingState,
        at: DateTime<Utc>,
    ) -> DomainResult<()> {
        sqlx::query(
            "INSERT INTO messaging.audit_conversation_state \
             (conversation_id, recorded, snapshot_due, since) VALUES ($1, $2, $3, $4) \
             ON CONFLICT (conversation_id) DO UPDATE SET recorded = EXCLUDED.recorded, \
             snapshot_due = EXCLUDED.snapshot_due, \
             since = CASE WHEN audit_conversation_state.recorded = EXCLUDED.recorded \
             THEN audit_conversation_state.since ELSE EXCLUDED.since END",
        )
        .bind(conversation.0)
        .bind(state.recorded)
        .bind(state.snapshot_due)
        .bind(at)
        .execute(self.conn())
        .await
        .map_err(store_error)?;
        Ok(())
    }

    async fn mark_audit_message(
        &mut self,
        conversation: ConversationId,
        message: MessageId,
        captured_seq: Option<i64>,
    ) -> DomainResult<()> {
        sqlx::query(
            "INSERT INTO messaging.audit_message (message_id, conversation_id, captured_seq) \
             VALUES ($1, $2, $3) \
             ON CONFLICT (message_id) DO UPDATE SET captured_seq = EXCLUDED.captured_seq",
        )
        .bind(message.0)
        .bind(conversation.0)
        .bind(captured_seq)
        .execute(self.conn())
        .await
        .map_err(store_error)?;
        Ok(())
    }

    async fn audit_message(&mut self, message: MessageId) -> DomainResult<Option<RecordedMessage>> {
        let row: Option<Option<i64>> = sqlx::query_scalar(
            "SELECT captured_seq FROM messaging.audit_message WHERE message_id = $1",
        )
        .bind(message.0)
        .fetch_optional(self.conn())
        .await
        .map_err(store_error)?;
        Ok(row.map(|captured_seq| RecordedMessage { captured_seq }))
    }
    async fn queue_audit_record(&mut self, record: &AuditRecord) -> DomainResult<()> {
        sqlx::query(
            "INSERT INTO messaging.audit_outbox \
             (occurred_at, kind, conversation_id, payload, config_version) \
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(record.occurred_at.0)
        .bind(record.body.kind().as_str())
        .bind(record.conversation_id)
        .bind(encode_record(record)?)
        .bind(&record.config_version)
        .execute(self.conn())
        .await
        .map_err(store_error)?;
        Ok(())
    }

    async fn audit_outbox(&mut self, after: i64, limit: u32) -> DomainResult<Vec<OutboxRow>> {
        let rows = sqlx::query(
            "SELECT id, payload FROM messaging.audit_outbox WHERE id > $1 ORDER BY id LIMIT $2",
        )
        .bind(after)
        .bind(i64::from(limit))
        .fetch_all(self.conn())
        .await
        .map_err(store_error)?;
        rows.iter()
            .map(|row| {
                let text: String = row.try_get("payload").map_err(store_error)?;
                Ok(OutboxRow {
                    id: row.try_get("id").map_err(store_error)?,
                    record: decode_record(&text)?,
                })
            })
            .collect()
    }
}
