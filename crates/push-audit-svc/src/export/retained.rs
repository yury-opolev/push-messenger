//! What an export keeps back or opens, by retention and erasure.
//!
//! The lines of a record stay as the archive holds them, with payloads sealed. A package that
//! has the key store opens each sealed payload into `opened.jsonl`, or says why it cannot: the
//! key was destroyed, or is missing. A plain line whose retention has expired is replaced by a
//! withheld stub, which keeps its place in the chain.

use std::collections::HashMap;

use push_audit::record::{Body, Timestamp};
use push_audit::retention::{Policy, expires_at};
use push_audit::{ChainedRecord, decode_line, withhold};
use serde_json::json;
use uuid::Uuid;

use super::ExportError;
use super::attachments::{AttachmentEntry, entries_of};
use super::copies::Copies;
use super::package::PackageWriter;
use crate::erasure::{DataKeys, Opened, open, subject_of};
use crate::retention::subjects::Deleted;
use crate::sink::SinkError;

/// Why a withheld stub stands for a line.
pub const WITHHELD: &str = "retention_expired";
/// The note of a day that has a sealed payload whose key the store does not have.
pub const KEY_MISSING: &str = "key_missing";

/// The expiry of plain lines: the policy, and where deleted accounts are looked up.
pub struct Expiry<'job> {
    pub policy: Policy,
    pub deleted: &'job mut (dyn Deleted + 'static),
    pub now: Timestamp,
    known: HashMap<Uuid, Option<Timestamp>>,
}

impl<'job> Expiry<'job> {
    pub fn new(
        policy: Policy,
        deleted: &'job mut (dyn Deleted + 'static),
        now: Timestamp,
    ) -> Expiry<'job> {
        Expiry {
            policy,
            deleted,
            now,
            known: HashMap::new(),
        }
    }

    async fn expired(&mut self, chained: &ChainedRecord) -> Result<bool, ExportError> {
        let Some(subject) = subject_of(&chained.record) else {
            return Ok(false);
        };
        let deleted = match self.known.get(&subject) {
            Some(known) => *known,
            None => {
                let found = self
                    .deleted
                    .deleted_at(subject)
                    .await
                    .map_err(|error| ExportError::Unreadable(error.to_string()))?;
                self.known.insert(subject, found);
                found
            }
        };
        let expires = expires_at(chained.day, deleted, &self.policy);
        Ok(expires.is_some_and(|expires| expires <= self.now))
    }
}

/// The opened payload of a sealed line, the note of its day and the attachments it names.
type Opening = (Option<String>, Option<&'static str>, Vec<AttachmentEntry>);

/// What an export does with each line.
pub struct Retained<'job> {
    keys: Option<&'job dyn DataKeys>,
    expiry: Option<Expiry<'job>>,
    copies: Option<Copies>,
}

/// A line as the package shows it.
#[derive(Debug, PartialEq, Eq)]
pub struct Shown {
    /// The line for `records.jsonl`: the original, or its withheld stub.
    pub line: String,
    pub withheld: bool,
    /// The line for `opened.jsonl`, for a sealed record.
    pub opened: Option<String>,
    /// A note for the day of the line.
    pub note: Option<&'static str>,
    /// The attachments that the opened payload names. A sealed line names none by itself.
    pub entries: Vec<AttachmentEntry>,
}

impl<'job> Retained<'job> {
    /// Nothing is opened and nothing is withheld.
    pub fn none() -> Retained<'job> {
        Retained {
            keys: None,
            expiry: None,
            copies: None,
        }
    }

    pub fn new(keys: Option<&'job dyn DataKeys>, expiry: Option<Expiry<'job>>) -> Retained<'job> {
        Retained {
            keys,
            expiry,
            copies: None,
        }
    }

    /// The same, and the package holds the bytes of the attachments that have a copy.
    pub fn with_copies(self, copies: Copies) -> Retained<'job> {
        Retained {
            copies: Some(copies),
            ..self
        }
    }

    /// The entry with the state of its copy, and the bytes of the copy streamed into the package.
    pub async fn attach(
        &mut self,
        entry: AttachmentEntry,
        writer: &mut PackageWriter<'_>,
    ) -> Result<AttachmentEntry, SinkError> {
        match self.copies.as_mut() {
            Some(copies) => copies.attach(entry, writer).await,
            None => Ok(entry),
        }
    }

    /// Whether the package has an `opened.jsonl`.
    pub fn opens(&self) -> bool {
        self.keys.is_some()
    }

    /// How the package shows `line`.
    pub async fn show(&mut self, line: &str) -> Result<Shown, ExportError> {
        if self.keys.is_none() && self.expiry.is_none() {
            return Ok(Shown {
                line: line.to_string(),
                withheld: false,
                opened: None,
                note: None,
                entries: Vec::new(),
            });
        }
        let unreadable = |error: &dyn std::fmt::Display| ExportError::Unreadable(error.to_string());
        let chained = decode_line(line).map_err(|error| unreadable(&error))?;
        if let Some(expiry) = self.expiry.as_mut()
            && matches!(chained.record.body, Body::Plain(_))
            && expiry.expired(&chained).await?
        {
            let stub = withhold(line, WITHHELD).map_err(|error| unreadable(&error))?;
            return Ok(Shown {
                line: stub,
                withheld: true,
                opened: None,
                note: None,
                entries: Vec::new(),
            });
        }
        let (opened, note, entries) = Self::opened(self.keys, &chained).await?;
        Ok(Shown {
            line: line.to_string(),
            withheld: false,
            opened,
            note,
            entries,
        })
    }

    async fn opened(
        keys: Option<&dyn DataKeys>,
        chained: &ChainedRecord,
    ) -> Result<Opening, ExportError> {
        let (Body::Sealed(sealed), Some(keys)) = (&chained.record.body, keys) else {
            return Ok((None, None, Vec::new()));
        };
        let id = chained.record.id;
        let outcome = open(sealed, id, keys)
            .await
            .map_err(|error| ExportError::Unreadable(error.to_string()))?;
        let (value, note, entries) = match outcome {
            Opened::Payload(payload) => (
                json!({ "record_id": id, "payload": payload_of(&payload) }),
                None,
                entries_of(id, &payload),
            ),
            Opened::Unrecoverable {
                since: Some(at),
                reason,
            } => (
                json!({ "record_id": id, "unrecoverable": format!("erased {}", at.day()), "reason": reason }),
                None,
                Vec::new(),
            ),
            Opened::Unrecoverable {
                since: None,
                reason,
            } => (
                json!({ "record_id": id, "unrecoverable": reason }),
                Some(KEY_MISSING),
                Vec::new(),
            ),
        };
        Ok((Some(value.to_string()), note, entries))
    }
}

fn payload_of(payload: &push_audit::record::Payload) -> serde_json::Value {
    serde_json::to_value(payload)
        .ok()
        .and_then(|mut value| value.get_mut("payload").map(serde_json::Value::take))
        .unwrap_or(serde_json::Value::Null)
}
