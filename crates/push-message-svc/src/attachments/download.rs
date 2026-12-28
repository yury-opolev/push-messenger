//! Downloads (docs/attachments.md): who asks (the user of a signed link, or the caller of an
//! access token), the attachment they may read, and the stored bytes, checked against their
//! digest as they stream.

use std::ops::Range;

use futures_util::{StreamExt, stream};
use push_domain::attachments::BlobRecord;
use push_domain::{
    Attachment, AttachmentId, AttachmentKind, BlobRead, ByteStream, Clock, DomainError, Notifier,
    ScanState, Store, UserId,
};
use push_media::files::{download_file_name, stored_extension};
use push_proto::internal::v1::{
    DownloadCaller, DownloadHead, DownloadPart, DownloadRequest, LinkForm, download_part,
};
use push_proto::v1::{self, ErrorCode};
use push_proto::{DownloadMethods, error_status, id};
use tonic::{Code, Status};
use uuid::Uuid;

use super::{
    AttachmentSettings, AttachmentsApi, DownloadStream, chunks, link_refused, not_found, refused,
    wire,
};
use crate::convert::{domain_error, invalid, micros};
use crate::verify_stream::verified;
use range::Slice;

mod range;

/// Whom a download is for.
enum Reader {
    /// The user a link was issued to.
    Member(UserId),
    /// The owner of an agent that an owner link was issued for.
    Owner { owner: UserId, agent: UserId },
    /// The user of an access token.
    SignedIn(UserId),
}

impl Reader {
    /// Who reads, for the audit trail.
    fn user(&self) -> UserId {
        match self {
            Self::Member(user) | Self::SignedIn(user) => *user,
            Self::Owner { owner, .. } => *owner,
        }
    }
}

/// A download that was let in.
struct Grant {
    attachment: AttachmentId,
    reader: Reader,
    /// When the link expires, in microseconds; for a token, when a link issued now would.
    expires_at: i64,
}

/// An owner link's signature is `owner.<owner uuid>.<mac>`; any other is a member's.
fn split_signature(signature: &str) -> Result<(Option<UserId>, &str), Status> {
    let Some(owner_link) = signature.strip_prefix("owner.") else {
        return Ok((None, signature));
    };
    let (owner, mac) = owner_link.split_once('.').ok_or_else(link_refused)?;
    let owner = Uuid::parse_str(owner).map_err(|_| link_refused())?;
    Ok((Some(UserId(owner)), mac))
}

/// The link of `request`, when its signature holds under the keys of `settings`.
fn signed_link(settings: &AttachmentSettings, request: &DownloadRequest) -> Result<Grant, Status> {
    let (Ok(attachment), Ok(user)) = (id(&request.attachment_id), id(&request.user_id)) else {
        return Err(link_refused());
    };
    // The gateway treats the signature as opaque. Owner links authenticate both
    // principals, so stripping or replacing this prefix cannot turn one into a
    // normal member link.
    let (owner, mac) = split_signature(&request.signature)?;
    let keys = settings.keys.current();
    let signed = match owner {
        Some(owner) => keys.verify_owner(attachment, request.expires_at, user, owner.0, mac),
        None => keys.verify(attachment, request.expires_at, user, mac),
    };
    if !signed {
        return Err(link_refused());
    }
    let agent = UserId(user);
    Ok(Grant {
        attachment: AttachmentId(attachment),
        reader: match owner {
            Some(owner) => Reader::Owner { owner, agent },
            None => Reader::Member(agent),
        },
        expires_at: request.expires_at,
    })
}

/// Whether `request` comes in a form that is on. The gateway checks this too, but it may have
/// another setting, or be of another version. One from before the field `link_form` does not
/// say where the signature was: then either form of a link will do.
fn is_taken(methods: DownloadMethods, request: &DownloadRequest) -> bool {
    if request.caller.is_some() {
        return methods.token;
    }
    match request.link_form() {
        LinkForm::Header => methods.header,
        LinkForm::Query => methods.query,
        LinkForm::Unspecified => methods.header || methods.query,
    }
}

fn switched_off() -> Status {
    refused(
        Code::PermissionDenied,
        ErrorCode::DownloadMethodOff,
        "this server does not take downloads in this form",
    )
}

/// A refusal of content that is blocked, or that a scan has not cleared.
fn blocked() -> Status {
    domain_error(DomainError::AttachmentBlocked)
}

/// What the download says of the attachment before its bytes: those of `slice`.
fn head(target: &Attachment, link_expires_at: i64, slice: &Slice) -> DownloadHead {
    let file = target.file.kind == AttachmentKind::File;
    let (size, start) = match slice {
        Slice::Part(range) => (range.end - range.start, range.start),
        Slice::Whole => (target.size, 0),
        Slice::Unsatisfiable => (0, 0),
    };
    DownloadHead {
        media_type: target.media_type.clone(),
        size,
        total_size: target.size,
        partial: matches!(slice, Slice::Part(_)),
        range_start: start,
        range_unsatisfiable: *slice == Slice::Unsatisfiable,
        link_expires_at,
        kind: wire::kind(target.file.kind).into(),
        file_name: if file {
            download_name(target)
        } else {
            String::new()
        },
        sha256: target.sha256.clone(),
    }
}

/// The name a file downloads under: its own, ending in an extension that fits its type.
fn download_name(target: &Attachment) -> String {
    let name = &target.file.file_name;
    download_file_name(name, &stored_extension(&target.media_type, name))
}

/// The head, then the chunks of `body` if any; a failure of `body` ends the stream.
fn parts(head: DownloadHead, body: Option<ByteStream>) -> DownloadStream {
    let first = DownloadPart {
        part: Some(download_part::Part::Head(head)),
    };
    let rest = body
        .unwrap_or_else(|| Box::pin(stream::empty()))
        .flat_map(|part| {
            stream::iter(match part {
                Ok(part) => chunks(part)
                    .map(|chunk| {
                        Ok(DownloadPart {
                            part: Some(download_part::Part::Chunk(chunk)),
                        })
                    })
                    .collect::<Vec<_>>(),
                Err(error) => vec![Err(domain_error(error))],
            })
        });
    Box::pin(stream::once(async { Ok(first) }).chain(rest))
}

impl<S, C, N> AttachmentsApi<S, C, N>
where
    S: Store + 'static,
    C: Clock + 'static,
    N: Notifier + 'static,
{
    /// The download `request` asks for, when its link or its caller holds, its attachment is
    /// theirs to read and the content is not blocked. The bytes are hashed as they stream, so stored
    /// bytes that are not the ones that were checked in end the stream with an error.
    pub(super) async fn download_parts(
        &self,
        request: DownloadRequest,
    ) -> Result<DownloadStream, Status> {
        let settings = self.settings()?;
        let grant = self.granted(settings, &request).await?;
        let target = self.target(&grant).await?;
        if let Some(refused) = refusal(settings, &target) {
            return Err(refused);
        }
        let slice = match target.file.kind {
            AttachmentKind::File => Slice::of(&request.range, target.size),
            _ => Slice::Whole,
        };
        let head = head(&target, grant.expires_at, &slice);
        if slice == Slice::Unsatisfiable {
            return Ok(parts(head, None));
        }
        if request.head_only {
            // Opens the first byte only, so a HEAD answers 404 exactly when the GET would.
            self.open(target.id, (target.size > 0).then_some(0..1))
                .await?;
            return Ok(parts(head, None));
        }
        let read = self.open(target.id, slice.part()).await?;
        self.messaging
            .record_attachment_access(grant.reader.user(), &target)
            .await
            .map_err(domain_error)?;
        // A range cannot be hashed whole; the encryption authenticates the segments it reads.
        let body = match slice {
            Slice::Part(_) => read.body,
            _ => verified(read.body, &target.sha256),
        };
        Ok(parts(head, Some(body)))
    }

    /// Who may ask: the caller of an access token, or the holder of a link that holds and has
    /// not expired. Never both, and only in a form that is on, which is looked at first.
    async fn granted(
        &self,
        settings: &AttachmentSettings,
        request: &DownloadRequest,
    ) -> Result<Grant, Status> {
        if !is_taken(settings.download_methods, request) {
            return Err(switched_off());
        }
        let now = self.messaging.now();
        let Some(caller) = &request.caller else {
            let grant = signed_link(settings, request)?;
            return if grant.expires_at <= micros(now) {
                Err(link_refused())
            } else {
                Ok(grant)
            };
        };
        if !request.signature.is_empty() {
            return Err(invalid("a caller and a link"));
        }
        let user = self.caller_of(caller).await?;
        Ok(Grant {
            attachment: AttachmentId(id(&request.attachment_id).map_err(|_| not_found())?),
            reader: Reader::SignedIn(user),
            expires_at: micros(now + settings.link_ttl),
        })
    }

    async fn caller_of(&self, caller: &DownloadCaller) -> Result<UserId, Status> {
        self.signed_in(&caller.user_id, &caller.device_id, caller.issued_at)
            .await
    }

    /// The attachment the reader may have: for an owner link, one the owner may read through
    /// the agent.
    async fn target(&self, grant: &Grant) -> Result<Attachment, Status> {
        let (svc, attachment) = (&self.messaging, grant.attachment);
        let found = match grant.reader {
            Reader::Member(user) => svc.download_target(attachment, user).await,
            Reader::Owner { owner, agent } => {
                svc.owner_download_target(owner, agent, attachment).await
            }
            Reader::SignedIn(user) => svc.token_download_target(user, attachment).await,
        };
        found.map_err(domain_error)?.ok_or_else(not_found)
    }

    /// The stored bytes of `id`, or of `range` of them.
    async fn open(&self, id: AttachmentId, range: Option<Range<u64>>) -> Result<BlobRead, Status> {
        let record = self.blob_record(id).await?;
        let read = self.bytes.read_range(id, &record, range.clone());
        if let Some(read) = read.await.map_err(domain_error)? {
            return Ok(read);
        }
        // A verified online migration may have switched and retired the old generation
        // between the metadata lookup and opening the byte stream.
        let current = self.blob_record(id).await?;
        if current == record {
            return Err(not_found());
        }
        let read = self.bytes.read_range(id, &current, range).await;
        read.map_err(domain_error)?.ok_or_else(not_found)
    }

    async fn blob_record(&self, id: AttachmentId) -> Result<BlobRecord, Status> {
        let record = self.messaging.attachment_store().blob_record(id).await;
        record.map_err(domain_error)?.ok_or_else(not_found)
    }
}

/// Why the content may not be handed out, if it may not: the SHA-256 of the stored bytes or
/// that of the upload is on the blocklist, or the scan quarantined it (blocked), or the scan
/// has not given its verdict yet (pending, which a later try may find cleared).
fn refusal(settings: &AttachmentSettings, target: &Attachment) -> Option<Status> {
    let uploaded = target.file.upload_sha256.as_deref().unwrap_or_default();
    if settings.blocklist.contains(&target.sha256) || settings.blocklist.contains(uploaded) {
        return Some(blocked());
    }
    match target.file.scan_state {
        ScanState::None | ScanState::Clean => None,
        ScanState::Pending => Some(scan_pending()),
        ScanState::Quarantined => Some(blocked()),
    }
}

/// A refusal of a file whose scan has no verdict yet.
fn scan_pending() -> Status {
    error_status(
        Code::FailedPrecondition,
        v1::Error {
            code: ErrorCode::ScanPending.into(),
            message: "scan pending".to_owned(),
            retryable: true,
            ..v1::Error::default()
        },
    )
}
#[cfg(test)]
pub(crate) mod tests;
