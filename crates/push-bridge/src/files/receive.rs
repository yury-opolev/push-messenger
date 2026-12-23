//! Downloading the files of one message into the inbox: each one only once the server's
//! scan lets it (a pending file is waited for, a quarantined one is never downloaded), its
//! bytes checked by the SDK against the size and SHA-256 the server stated.
//!
//! Logs carry counts and codes only.

use std::path::PathBuf;
use std::time::Duration;

use push_sdk::{AttachmentInfo, ConversationId, MessageId, ScanState, SdkError};
use tokio::time::Instant;

use super::inbox::{Inbox, InboxError};
use crate::messenger::Messenger;

/// How long a pending scan is waited for, and how often it is looked at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    pub poll: Duration,
    pub scan_wait: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            poll: Duration::from_secs(2),
            scan_wait: Duration::from_secs(120),
        }
    }
}

/// Why a file was not saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// The server's scan blocked it.
    Quarantined,
    /// Its scan did not end in time.
    StillScanning,
    /// It is larger than the whole inbox may hold.
    NoRoom,
    /// Its bytes did not match the checksum the server stated.
    Tampered,
    /// The inbox is outside the roots (or cannot be made).
    Inbox,
    /// Anything else.
    Failed,
}

impl Refused {
    /// The code logs carry.
    pub fn code(self) -> &'static str {
        match self {
            Self::Quarantined => "quarantined",
            Self::StillScanning => "still_scanning",
            Self::NoRoom => "no_room",
            Self::Tampered => "integrity_error",
            Self::Inbox => "inbox",
            Self::Failed => "failed",
        }
    }
}

/// A file saved in the inbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved {
    /// The name it was saved under (may carry a number).
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
}

/// What came of a message's files, in their order.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Received {
    pub saved: Vec<Saved>,
    /// The name the sender gave (never empty) and why it was not saved.
    pub refused: Vec<(String, Refused)>,
}

/// The files of one delivered message.
#[derive(Debug, Clone)]
pub struct Incoming {
    pub message: Option<MessageId>,
    pub conversation: ConversationId,
    pub seq: Option<i64>,
    pub files: Vec<AttachmentInfo>,
}

/// Where the files go.
pub struct Destination<'a> {
    pub inbox: &'a Inbox,
    pub roots: &'a [PathBuf],
    /// `2026-12-22`.
    pub day: &'a str,
    pub timing: Timing,
}

/// Downloads every file of `incoming` that may be.
pub async fn receive<M: Messenger + ?Sized>(
    messenger: &M,
    incoming: Incoming,
    target: &Destination<'_>,
) -> Received {
    let mut received = Received::default();
    for file in &incoming.files {
        match receive_one(messenger, &incoming, file, target).await {
            Ok(saved) => received.saved.push(saved),
            Err(refused) => {
                tracing::info!(event = "file_refused", code = refused.code());
                received.refused.push((shown_name(file), refused));
            }
        }
    }
    tracing::info!(
        event = "files_received",
        saved = received.saved.len(),
        refused = received.refused.len()
    );
    received
}

/// The sender's name for the file, or `a file`.
fn shown_name(file: &AttachmentInfo) -> String {
    match file.file_name.trim() {
        "" => "a file".to_owned(),
        name => name.to_owned(),
    }
}

async fn receive_one<M: Messenger + ?Sized>(
    messenger: &M,
    incoming: &Incoming,
    file: &AttachmentInfo,
    target: &Destination<'_>,
) -> Result<Saved, Refused> {
    let message = incoming.message.ok_or(Refused::Failed)?;
    await_scan(messenger, incoming, file, target.timing).await?;
    let directory = make_room(target, file.size).await?;
    match messenger
        .save_attachment(message, file.id, &directory)
        .await
    {
        Ok(path) => Ok(saved(path, file.size)),
        Err(error) => Err(refusal_of(&error)),
    }
}

/// Waits while the file's scan is pending (as long as `timing` says); a blocked file is
/// refused at once, a clean one or one never scanned goes on.
pub(crate) async fn await_scan<M: Messenger + ?Sized>(
    messenger: &M,
    incoming: &Incoming,
    file: &AttachmentInfo,
    timing: Timing,
) -> Result<(), Refused> {
    let give_up = Instant::now() + timing.scan_wait;
    let mut state = file.scan_state;
    loop {
        match state {
            ScanState::Quarantined => return Err(Refused::Quarantined),
            ScanState::Clean | ScanState::None => return Ok(()),
            ScanState::Pending if Instant::now() >= give_up => return Err(Refused::StillScanning),
            ScanState::Pending => tokio::time::sleep(timing.poll).await,
        }
        let seq = incoming.seq;
        let looked = match seq {
            Some(seq) => {
                messenger
                    .scan_state(incoming.conversation, seq, file.id)
                    .await
            }
            None => None,
        };
        state = looked.unwrap_or(ScanState::Pending);
    }
}

/// The folder for the file, once the inbox has room for `size` bytes more.
async fn make_room(target: &Destination<'_>, size: u64) -> Result<PathBuf, Refused> {
    let (inbox, roots, day) = (
        target.inbox.clone(),
        target.roots.to_vec(),
        target.day.to_owned(),
    );
    let made = tokio::task::spawn_blocking(move || {
        inbox.make_room(size, &roots)?;
        inbox.day_dir(&day, &roots)
    })
    .await;
    match made {
        Ok(Ok(directory)) => Ok(directory),
        Ok(Err(InboxError::TooLarge)) => Err(Refused::NoRoom),
        _ => Err(Refused::Inbox),
    }
}

fn saved(path: PathBuf, size: u64) -> Saved {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    Saved { name, path, size }
}

/// The refusal for what the SDK's save answered.
fn refusal_of(error: &SdkError) -> Refused {
    match error.code() {
        "integrity_error" => Refused::Tampered,
        "blocked_content" => Refused::Quarantined,
        "scan_pending" => Refused::StillScanning,
        code => {
            tracing::warn!(event = "file_download_failed", code);
            Refused::Failed
        }
    }
}
