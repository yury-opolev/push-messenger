//! Attachments on PostgreSQL (spec 2026-12-09 image attachments §3, "Storage").

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use push_domain::{
    Attachment, AttachmentId, AttachmentStore, ConversationId, DomainError, DomainResult, GcReport,
    MessageId, Quota, QuotaUsage, UserId,
};
use sqlx::PgConnection;

use crate::store::PgStore;

fn todo() -> DomainError {
    DomainError::Store("attachments are not implemented on PostgreSQL yet".into())
}

/// See [`push_domain::Tx::claim_attachments`].
pub(crate) async fn claim(
    conn: &mut PgConnection,
    ids: &[AttachmentId],
    uploader: UserId,
    conversation: ConversationId,
    message: MessageId,
    now: DateTime<Utc>,
) -> DomainResult<Vec<Attachment>> {
    let _ = (conn, ids, uploader, conversation, message, now);
    Err(todo())
}

/// See [`push_domain::Tx::attachments_of`].
pub(crate) async fn of_messages(
    conn: &mut PgConnection,
    messages: &[MessageId],
) -> DomainResult<Vec<Attachment>> {
    let _ = (conn, messages);
    Err(todo())
}

/// See [`push_domain::Tx::delete_message_attachments`].
pub(crate) async fn delete_of_message(
    conn: &mut PgConnection,
    message: MessageId,
) -> DomainResult<()> {
    let _ = (conn, message);
    Err(todo())
}

/// See [`push_domain::Tx::delete_user_attachments`].
pub(crate) async fn delete_of_user(conn: &mut PgConnection, user: UserId) -> DomainResult<()> {
    let _ = (conn, user);
    Err(todo())
}

#[async_trait]
impl AttachmentStore for PgStore {
    async fn put(
        &self,
        attachment: Attachment,
        data: Vec<u8>,
        quota: &Quota,
        received_bytes: u64,
        now: DateTime<Utc>,
    ) -> DomainResult<()> {
        let _ = (attachment, data, quota, received_bytes, now);
        Err(todo())
    }

    async fn quota_usage(&self, user: UserId, now: DateTime<Utc>) -> DomainResult<QuotaUsage> {
        let _ = (user, now);
        Err(todo())
    }

    async fn get(&self, id: AttachmentId) -> DomainResult<Option<Attachment>> {
        let _ = id;
        Err(todo())
    }

    async fn data(&self, id: AttachmentId) -> DomainResult<Option<Vec<u8>>> {
        let _ = id;
        Err(todo())
    }

    async fn delete(&self, id: AttachmentId) -> DomainResult<()> {
        let _ = id;
        Err(todo())
    }

    async fn collect_garbage(&self, now: DateTime<Utc>) -> DomainResult<GcReport> {
        let _ = now;
        Err(todo())
    }
}
