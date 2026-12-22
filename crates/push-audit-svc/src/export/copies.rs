//! The bytes of attachments in an export package. An attachment whose record names an archive
//! object gets its plain bytes in `attachments/<attachment id>`, checked against the recorded
//! SHA-256. When the copy is not in the archive yet, is being brought back from the archive
//! tier, or its key was destroyed, `attachments.jsonl` says so in its `copy` field and the
//! export goes on.

use std::collections::HashSet;

use uuid::Uuid;

use super::attachments::AttachmentEntry;
use super::package::{PackageWriter, Streamed};
use crate::attachments::CopyKeys;
use crate::attachments::open::{Found, Plain, open_copy};
use crate::sink::{SinkError, TrailStore};

/// Opens the copies of the attachments that an export lists.
pub struct Copies {
    archive: TrailStore,
    keys: CopyKeys,
    included: HashSet<Uuid>,
}

impl Copies {
    pub fn new(archive: TrailStore, keys: CopyKeys) -> Copies {
        Copies {
            archive,
            keys,
            included: HashSet::new(),
        }
    }

    /// The entry with the state of its copy. The plain bytes of a copy that opens are streamed
    /// into the package as `attachments/<attachment id>`. An attachment is added once, however
    /// many records name it.
    pub async fn attach(
        &mut self,
        mut entry: AttachmentEntry,
        writer: &mut PackageWriter<'_>,
    ) -> Result<AttachmentEntry, SinkError> {
        let (Some(object), Some(sha256)) = (entry.object.as_deref(), entry.sha256) else {
            return Ok(entry);
        };
        let found = open_copy(&self.archive, &self.keys, object, sha256).await;
        let state = match found {
            Ok(Found::Plain(plain)) => self.include(&entry, plain, writer).await?,
            Ok(Found::Pending) => "copy_pending",
            Ok(Found::Rehydrating) => "rehydrating",
            Ok(Found::Unrecoverable(_)) => "unrecoverable",
            Err(error) => {
                tracing::warn!(error = %error, "the copy of an attachment cannot be read");
                "unreadable"
            }
        };
        entry.copy = Some(state);
        Ok(entry)
    }

    /// Streams the bytes of a copy that opens into the package, unless they are there already.
    /// Bytes that fail on the way are not kept, and the copy is reported unreadable.
    async fn include(
        &mut self,
        entry: &AttachmentEntry,
        plain: Plain,
        writer: &mut PackageWriter<'_>,
    ) -> Result<&'static str, SinkError> {
        if self.included.contains(&entry.attachment_id) {
            return Ok("included");
        }
        let name = format!("attachments/{}", entry.attachment_id);
        match writer.put_stream(&name, plain.body).await? {
            Streamed::Written => {
                self.included.insert(entry.attachment_id);
                Ok("included")
            }
            Streamed::Unreadable(reason) => {
                tracing::warn!(reason = %reason, "the bytes of an attachment failed on the way");
                Ok("unreadable")
            }
        }
    }
}
#[cfg(test)]
mod tests;
