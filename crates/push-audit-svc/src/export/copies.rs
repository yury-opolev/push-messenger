//! The bytes of attachments in an export package. An attachment whose record names an archive
//! object gets its plain bytes in `attachments/<attachment id>`, checked against the recorded
//! SHA-256. When the copy is not in the archive yet, is being brought back from the archive
//! tier, or its key was destroyed, `attachments.jsonl` says so in its `copy` field and the
//! export goes on.

use std::collections::HashSet;

use uuid::Uuid;

use super::attachments::AttachmentEntry;
use crate::attachments::CopyKeys;
use crate::attachments::open::{Found, open_copy};
use crate::sink::TrailStore;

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

    /// The entry with the state of its copy, and the file to add to the package, if there is
    /// one. An attachment is added once, however many records name it.
    pub async fn attach(
        &mut self,
        mut entry: AttachmentEntry,
    ) -> (AttachmentEntry, Option<(String, Vec<u8>)>) {
        let (Some(object), Some(sha256)) = (entry.object.as_deref(), entry.sha256) else {
            return (entry, None);
        };
        let found = open_copy(&self.archive, &self.keys, object, sha256).await;
        let (state, bytes) = match found {
            Ok(Found::Bytes(bytes)) => ("included", Some(bytes)),
            Ok(Found::Pending) => ("copy_pending", None),
            Ok(Found::Rehydrating) => ("rehydrating", None),
            Ok(Found::Unrecoverable(_)) => ("unrecoverable", None),
            Err(error) => {
                tracing::warn!(error = %error, "the copy of an attachment cannot be read");
                ("unreadable", None)
            }
        };
        entry.copy = Some(state);
        let file = bytes.filter(|_| self.included.insert(entry.attachment_id));
        let name = format!("attachments/{}", entry.attachment_id);
        (entry, file.map(|bytes| (name, bytes)))
    }
}

#[cfg(test)]
mod tests;
