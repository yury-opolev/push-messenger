//! The audit tables of the `messaging` schema: the outbox, the recording state of each
//! conversation and the opt-outs (migration 0016), and the marks of deleted accounts, held
//! actions and invites (migration 0017), what the runs remember about audit (migrations
//! 0018 and 0019), and the bound of the outbox with the sink writer's heartbeat (0023).

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use push_audit::record::{AuditRecord, Day};
use push_domain::audit::{
    AgentVersions, AuditMember, AuditRun, AuditStart, AuditTx, MemberView, OptOutChange, OutboxRow,
    RecordedMessage, RecordingState, decode_record, encode_record,
};
use push_domain::{
    AttachmentId, ComputerId, ConversationId, DomainError, DomainResult, MessageId, UserId,
};
use sqlx::Row;
use uuid::Uuid;

use crate::error::store_error;
use crate::store::PgTx;
use crate::{audit_agents, audit_capacity};

/// The run row's columns, null without a row, and whether any conversation is recorded.
type StartRow = (Option<bool>, Option<i64>, Option<bool>, bool);

/// A row of `messaging.audit_run`.
fn run((enabled, generation, swept): (bool, i64, bool)) -> AuditRun {
    AuditRun {
        enabled,
        generation,
        swept,
    }
}

#[async_trait]
impl AuditTx for PgTx {
    async fn audit_members(&mut self, users: &[UserId]) -> DomainResult<Vec<AuditMember>> {
        let ids: Vec<Uuid> = users.iter().map(|user| user.0).collect();
        let rows = sqlx::query(
            "SELECT u.user_id, o.owner_user_id, s.computer_id, coalesce(x.opted_out, false) AS opted_out \
             FROM unnest($1::uuid[]) WITH ORDINALITY AS u(user_id, position) \
             LEFT JOIN messaging.agent_owner o ON o.agent_user_id = u.user_id \
             LEFT JOIN messaging.session_agent s ON s.agent_user_id = u.user_id \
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
                    computer: row
                        .try_get::<Option<Uuid>, _>("computer_id")?
                        .map(ComputerId),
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
        let stored = sqlx::query(
            "INSERT INTO messaging.audit_conversation_state \
             (conversation_id, recorded, snapshot_due, since, first_seq) \
             SELECT $1, $2, $3, $4, last_seq FROM messaging.conversation \
             WHERE conversation_id = $1 \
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
        // No row: the conversation does not exist.
        match stored.rows_affected() {
            0 => Err(DomainError::ConversationNotFound),
            _ => Ok(()),
        }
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
    async fn queue_audit_record(
        &mut self,
        record: &AuditRecord,
        bound: Option<i64>,
    ) -> DomainResult<bool> {
        let row = audit_capacity::Row {
            occurred_at: record.occurred_at.0,
            kind: record.body.kind().as_str(),
            conversation_id: record.conversation_id,
            payload: encode_record(record)?,
            config_version: &record.config_version,
        };
        audit_capacity::queue(self.conn(), row, bound).await
    }

    async fn audit_sink_admits(&mut self, bound: i64) -> DomainResult<bool> {
        audit_capacity::admits(self.conn(), bound).await
    }

    async fn audit_sink_has_room(&mut self, bound: i64, records: i64) -> DomainResult<bool> {
        audit_capacity::has_room(self.conn(), bound, records).await
    }

    async fn register_audit_config(
        &mut self,
        version: &str,
        settings: &str,
    ) -> DomainResult<Option<Option<String>>> {
        crate::register_audit_config(self.conn(), version, settings)
            .await
            .map_err(store_error)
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

    async fn user_deleted_at(&mut self, user: UserId) -> DomainResult<Option<DateTime<Utc>>> {
        sqlx::query_scalar("SELECT deleted_at FROM messaging.deleted_user WHERE user_id = $1")
            .bind(user.0)
            .fetch_optional(self.conn())
            .await
            .map_err(store_error)
    }

    async fn mark_audit_computer_change(&mut self, event: Uuid) -> DomainResult<bool> {
        sqlx::query(
            "DELETE FROM messaging.audit_computer_change WHERE noted_at < now() - interval '30 days'",
        )
        .execute(self.conn())
        .await
        .map_err(store_error)?;
        let noted = sqlx::query(
            "INSERT INTO messaging.audit_computer_change (event_id) VALUES ($1) \
             ON CONFLICT (event_id) DO NOTHING",
        )
        .bind(event)
        .execute(self.conn())
        .await
        .map_err(store_error)?;
        Ok(noted.rows_affected() == 1)
    }

    async fn mark_audit_account_deleted(
        &mut self,
        user: UserId,
        at: DateTime<Utc>,
    ) -> DomainResult<bool> {
        let inserted = sqlx::query(
            "INSERT INTO messaging.audit_deleted_account (user_id, marked_at) VALUES ($1, $2) \
             ON CONFLICT (user_id) DO NOTHING",
        )
        .bind(user.0)
        .bind(at)
        .execute(self.conn())
        .await
        .map_err(store_error)?;
        Ok(inserted.rows_affected() == 1)
    }

    async fn lock_audit_conversation(&mut self, conversation: ConversationId) -> DomainResult<()> {
        // The row lock that `next_seq`'s UPDATE takes, which changes no key: FOR NO KEY
        // UPDATE conflicts with it and leaves foreign key checks of other rows alone.
        let locked: Option<Uuid> = sqlx::query_scalar(
            "SELECT conversation_id FROM messaging.conversation \
             WHERE conversation_id = $1 FOR NO KEY UPDATE",
        )
        .bind(conversation.0)
        .fetch_optional(self.conn())
        .await
        .map_err(store_error)?;
        locked.map(|_| ()).ok_or(DomainError::ConversationNotFound)
    }

    async fn put_audit_held_action(&mut self, action: Uuid, policy: &str) -> DomainResult<()> {
        sqlx::query(
            "INSERT INTO messaging.audit_held_action (action_id, policy_version) VALUES ($1, $2) \
             ON CONFLICT (action_id) DO UPDATE SET policy_version = EXCLUDED.policy_version",
        )
        .bind(action)
        .bind(policy)
        .execute(self.conn())
        .await
        .map_err(store_error)?;
        Ok(())
    }

    async fn audit_held_action(&mut self, action: Uuid) -> DomainResult<Option<String>> {
        sqlx::query_scalar(
            "SELECT policy_version FROM messaging.audit_held_action WHERE action_id = $1",
        )
        .bind(action)
        .fetch_optional(self.conn())
        .await
        .map_err(store_error)
    }

    async fn audit_invite(&mut self, code: &str) -> DomainResult<Option<Uuid>> {
        sqlx::query_scalar("SELECT invite_id FROM messaging.audit_invite WHERE code = $1")
            .bind(code)
            .fetch_optional(self.conn())
            .await
            .map_err(store_error)
    }

    async fn put_audit_invite(&mut self, code: &str, invite: Uuid) -> DomainResult<()> {
        sqlx::query(
            "INSERT INTO messaging.audit_invite (code, invite_id) VALUES ($1, $2) \
             ON CONFLICT (code) DO NOTHING",
        )
        .bind(code)
        .bind(invite)
        .execute(self.conn())
        .await
        .map_err(store_error)?;
        Ok(())
    }

    async fn audit_member_views(
        &mut self,
        conversation: ConversationId,
    ) -> DomainResult<Vec<MemberView>> {
        let rows: Vec<(Uuid, bool, bool)> = sqlx::query_as(
            "SELECT m.user_id, coalesce(v.hidden, false), d.user_id IS NOT NULL \
             FROM messaging.conversation_member m \
             JOIN messaging.conversation c ON c.conversation_id = m.conversation_id \
             LEFT JOIN messaging.conversation_view v \
                ON v.conversation_id = m.conversation_id AND v.user_id = m.user_id \
             LEFT JOIN messaging.conversation_member p \
                ON p.conversation_id = m.conversation_id AND p.user_id <> m.user_id AND c.kind = 1 \
             LEFT JOIN messaging.deleted_user d ON d.user_id = p.user_id \
             WHERE m.conversation_id = $1 ORDER BY m.user_id",
        )
        .bind(conversation.0)
        .fetch_all(self.conn())
        .await
        .map_err(store_error)?;
        Ok(rows
            .into_iter()
            .map(|(user, hidden, peer_deleted)| MemberView {
                user: UserId(user),
                hidden,
                peer_deleted,
            })
            .collect())
    }

    async fn audit_run(&mut self) -> DomainResult<Option<AuditRun>> {
        let row: Option<(bool, i64, bool)> =
            sqlx::query_as("SELECT enabled, generation, swept FROM messaging.audit_run")
                .fetch_optional(self.conn())
                .await
                .map_err(store_error)?;
        Ok(row.map(run))
    }

    async fn audit_start(&mut self) -> DomainResult<AuditStart> {
        // One read; the EXISTS uses the partial index of recorded conversations.
        let row: StartRow = sqlx::query_as(
            "SELECT r.enabled, r.generation, r.swept, EXISTS \
             (SELECT 1 FROM messaging.audit_conversation_state WHERE recorded) \
             FROM (SELECT 1) AS one LEFT JOIN messaging.audit_run r ON true",
        )
        .fetch_one(self.conn())
        .await
        .map_err(store_error)?;
        let (enabled, generation, swept, recorded) = row;
        let stored = enabled.zip(generation).zip(swept);
        Ok(AuditStart {
            run: stored.map(|((enabled, generation), swept)| run((enabled, generation, swept))),
            recorded,
        })
    }

    async fn lock_audit_run(&mut self) -> DomainResult<Option<AuditRun>> {
        let row: Option<(bool, i64, bool)> =
            sqlx::query_as("SELECT enabled, generation, swept FROM messaging.audit_run FOR SHARE")
                .fetch_optional(self.conn())
                .await
                .map_err(store_error)?;
        Ok(row.map(run))
    }

    async fn begin_audit_on(&mut self, at: DateTime<Utc>) -> DomainResult<()> {
        sqlx::query(
            "INSERT INTO messaging.audit_run (enabled, generation, swept, changed_at) \
             VALUES (true, 1, false, $1) \
             ON CONFLICT (singleton) DO UPDATE SET enabled = true, \
             generation = audit_run.generation + 1, swept = false, changed_at = $1",
        )
        .bind(at)
        .execute(self.conn())
        .await
        .map_err(store_error)?;
        Ok(())
    }

    async fn claim_audit_off(&mut self, generation: i64, at: DateTime<Utc>) -> DomainResult<bool> {
        let claimed = sqlx::query(
            "INSERT INTO messaging.audit_run (enabled, generation, swept, changed_at) \
             VALUES (false, $1, false, $2) \
             ON CONFLICT (singleton) DO UPDATE SET enabled = false, swept = false, \
             changed_at = $2 WHERE audit_run.generation = $1",
        )
        .bind(generation)
        .bind(at)
        .execute(self.conn())
        .await
        .map_err(store_error)?;
        Ok(claimed.rows_affected() == 1)
    }

    async fn finish_audit_off(&mut self, generation: i64, at: DateTime<Utc>) -> DomainResult<bool> {
        let finished = sqlx::query(
            "UPDATE messaging.audit_run SET swept = true, changed_at = $2 \
             WHERE generation = $1 AND NOT enabled AND NOT EXISTS \
             (SELECT 1 FROM messaging.audit_conversation_state WHERE recorded)",
        )
        .bind(generation)
        .bind(at)
        .execute(self.conn())
        .await
        .map_err(store_error)?;
        Ok(finished.rows_affected() == 1)
    }

    async fn recorded_conversations(&mut self, limit: u32) -> DomainResult<Vec<ConversationId>> {
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT conversation_id FROM messaging.audit_conversation_state \
             WHERE recorded ORDER BY conversation_id LIMIT $1",
        )
        .bind(i64::from(limit))
        .fetch_all(self.conn())
        .await
        .map_err(store_error)?;
        Ok(ids.into_iter().map(ConversationId).collect())
    }

    async fn claim_agent_batch(
        &mut self,
        batch: Uuid,
        agent: UserId,
        at: DateTime<Utc>,
    ) -> DomainResult<bool> {
        audit_agents::claim_agent_batch(self.conn(), batch, agent.0, at)
            .await
            .map_err(store_error)
    }

    async fn report_agent_client(
        &mut self,
        agent: UserId,
        versions: &AgentVersions,
        at: DateTime<Utc>,
    ) -> DomainResult<()> {
        audit_agents::report_agent_client(self.conn(), agent.0, versions, at)
            .await
            .map_err(store_error)
    }

    async fn queue_attachment_copy(
        &mut self,
        attachment: AttachmentId,
        day: Day,
        at: DateTime<Utc>,
    ) -> DomainResult<bool> {
        self.queue_copy(attachment, day, at).await
    }

    async fn finish_attachment_copy(&mut self, attachment: AttachmentId) -> DomainResult<bool> {
        self.finish_copy(attachment).await
    }
}
