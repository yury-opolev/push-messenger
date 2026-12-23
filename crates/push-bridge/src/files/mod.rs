//! Files (docs/agent-bridge.md, "Files"): the owner's files saved in the agent's inbox, and
//! the files the backend's `send_file` may send. Nothing here executes a file or reads
//! its content; logs carry counts and codes only, never a name, a path or bytes.
//!
//! - [`config`]: the `files` section of `config.json`.
//! - [`inbox`]: the folder the files are saved in, inside the roots, and its size cap.
//! - [`receive`]: downloading a message's files into the inbox.
//! - [`load`]: the file a `send_file` names, checked.
//! - [`text`]: what the backend and the owner read about them.

pub mod config;
pub mod inbox;
pub mod load;
pub mod receive;
pub mod text;

#[cfg(test)]
mod receive_tests;

use push_sdk::{AttachmentInfo, AttachmentKind};

/// Whether `attachment` is a file (not an image).
pub fn is_file(attachment: &AttachmentInfo) -> bool {
    attachment.kind == AttachmentKind::File
}
