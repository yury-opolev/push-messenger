//! The rules of a send's attachments: what needs no storage is checked before the claim, and
//! what the claimed uploads are (quarantined files, images and files over their limits)
//! after it, in the send's transaction.

use chrono::{DateTime, Utc};

use crate::attachments::files::{AttachmentKind, ScanState};
use crate::attachments::{Attachment, MAX_ATTACHMENTS_PER_MESSAGE};
use crate::clock::Clock;
use crate::error::{DomainError, DomainResult};
use crate::ids::{AttachmentId, ConversationId, MessageId, UserId};
use crate::notify::Notifier;
use crate::send::SendMessage;
use crate::service::Messaging;
use crate::store::{Store, Tx};
use crate::validation::ValidationError;

/// The uploads a send claims, and for whom.
pub(crate) struct Claim<'a> {
    pub(crate) ids: &'a [AttachmentId],
    pub(crate) files_allowed: bool,
    pub(crate) uploader: UserId,
    pub(crate) conversation: ConversationId,
    pub(crate) message: MessageId,
    pub(crate) now: DateTime<Utc>,
}

impl<'a> Claim<'a> {
    /// The claim of the uploads `command` names, for the message that `command` appends.
    pub(crate) fn new(
        command: &'a SendMessage,
        conversation: ConversationId,
        message: MessageId,
        now: DateTime<Utc>,
    ) -> Self {
        Self {
            ids: &command.attachments,
            files_allowed: command.files_allowed,
            uploader: command.sender,
            conversation,
            message,
            now,
        }
    }
}

impl<S, C, N> Messaging<S, C, N>
where
    S: Store,
    C: Clock,
    N: Notifier,
{
    /// The rules of a send's attachments that need no storage (spec 2026-12-09 image
    /// attachments §1): the message is a text, it names at most
    /// [`MAX_ATTACHMENTS_PER_MESSAGE`] images and the configured number of files, and
    /// the uploads are distinct.
    pub(crate) fn check_attachments(&self, command: &SendMessage) -> DomainResult<()> {
        let max = MAX_ATTACHMENTS_PER_MESSAGE + self.max_files_per_message;
        if command.content_type != crate::model::ContentType::Text {
            return Err(
                ValidationError::Attachment("only a text message carries attachments").into(),
            );
        }
        if command.attachments.len() > max {
            return Err(too_many("attachments", max));
        }
        let twice = (command.attachments.iter().enumerate())
            .any(|(index, id)| command.attachments[..index].contains(id));
        if twice {
            return Err(ValidationError::Attachment("an attachment is referenced twice").into());
        }
        Ok(())
    }

    /// Claims the uploads of `claim` and checks what they are: a quarantined file is
    /// `AttachmentBlocked`, and a message carries at most four images and its file limit.
    pub(crate) async fn claim_checked<T: Tx>(
        &self,
        tx: &mut T,
        claim: Claim<'_>,
    ) -> DomainResult<()> {
        let Claim {
            ids,
            files_allowed,
            uploader,
            conversation,
            message,
            now,
        } = claim;
        let claimed = tx
            .claim_attachments(ids, uploader, conversation, message, now)
            .await?;
        check_claimed(&claimed, self.max_files_per_message, files_allowed)
    }
}

fn too_many(what: &'static str, max: usize) -> DomainError {
    ValidationError::TooManyAttachments { what, max }.into()
}

fn check_claimed(
    claimed: &[Attachment],
    max_files: usize,
    files_allowed: bool,
) -> DomainResult<()> {
    if claimed
        .iter()
        .any(|attachment| attachment.file.scan_state == ScanState::Quarantined)
    {
        return Err(DomainError::AttachmentBlocked);
    }
    let files = claimed
        .iter()
        .filter(|attachment| attachment.file.kind == AttachmentKind::File)
        .count();
    if files > 0 && !files_allowed {
        return Err(DomainError::NotAvailable(
            "files are not available on this connection",
        ));
    }
    if claimed.len() - files > MAX_ATTACHMENTS_PER_MESSAGE {
        return Err(too_many("images", MAX_ATTACHMENTS_PER_MESSAGE));
    }
    if files > max_files {
        return Err(too_many("files", max_files));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;
    use crate::attachments::files::FileMeta;
    use crate::clock::ManualClock;
    use crate::ids::{ClientMsgId, DeviceId};
    use crate::memory::InMemoryStore;
    use crate::model::ContentType;
    use crate::notify::NoopNotifier;

    fn stored(kind: AttachmentKind, scan_state: ScanState) -> Attachment {
        Attachment {
            id: AttachmentId::new(),
            uploader: UserId::new(),
            conversation: None,
            message: None,
            ordinal: 0,
            media_type: "application/pdf".into(),
            size: 1,
            width: 0,
            height: 0,
            sha256: Vec::new(),
            thumbnail: Vec::new(),
            created_at: chrono::Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap(),
            claimed_at: None,
            file: FileMeta {
                kind,
                scan_state,
                ..FileMeta::default()
            },
        }
    }

    fn claimed(images: usize, files: usize, scan_state: ScanState) -> Vec<Attachment> {
        let image = || stored(AttachmentKind::Image, ScanState::None);
        let file = || stored(AttachmentKind::File, scan_state);
        (0..images)
            .map(|_| image())
            .chain((0..files).map(|_| file()))
            .collect()
    }

    #[test]
    fn a_quarantined_file_blocks_the_send_and_a_pending_one_does_not() {
        let blocked = check_claimed(&claimed(0, 1, ScanState::Quarantined), 5, true);
        assert_eq!(blocked, Err(DomainError::AttachmentBlocked));
        assert_eq!(
            check_claimed(&claimed(0, 1, ScanState::Pending), 5, true),
            Ok(())
        );
    }

    #[test]
    fn files_need_the_connection_capability_and_count_apart_from_images() {
        let without = check_claimed(&claimed(1, 1, ScanState::None), 5, false);
        assert!(matches!(without, Err(DomainError::NotAvailable(_))));
        assert_eq!(
            check_claimed(&claimed(4, 5, ScanState::None), 5, true),
            Ok(())
        );
        assert_eq!(
            check_claimed(&claimed(5, 0, ScanState::None), 5, true),
            Err(too_many("images", 4))
        );
        assert_eq!(
            check_claimed(&claimed(0, 6, ScanState::None), 5, true),
            Err(too_many("files", 5))
        );
    }

    #[test]
    fn the_checks_before_the_claim_count_images_and_files_together() {
        let clock = ManualClock::new(chrono::Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap());
        let service = Messaging::new(InMemoryStore::default(), clock, NoopNotifier)
            .with_max_files_per_message(2);
        let command = |content_type, ids: Vec<AttachmentId>| SendMessage {
            sender: UserId::new(),
            device: DeviceId::new(),
            conversation: ConversationId::new(),
            client_msg_id: ClientMsgId::new(),
            content_type,
            body: Vec::new(),
            client_ts: None,
            attachments: ids,
            files_allowed: true,
            correlation: None,
            approvals_off: None,
        };
        let ids = |count: usize| (0..count).map(|_| AttachmentId::new()).collect::<Vec<_>>();
        assert_eq!(service.max_files_per_message(), 2);
        assert_eq!(
            service.check_attachments(&command(ContentType::Text, ids(6))),
            Ok(())
        );
        assert_eq!(
            service.check_attachments(&command(ContentType::Text, ids(7))),
            Err(too_many("attachments", 6))
        );
        let rich = service.check_attachments(&command(ContentType::Rich, ids(1)));
        assert!(matches!(rich, Err(DomainError::Invalid(_))));
        let twice = AttachmentId::new();
        let repeated = command(ContentType::Text, vec![twice, twice]);
        assert!(service.check_attachments(&repeated).is_err());
    }
}
