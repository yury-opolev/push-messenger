//! The limits of resumable uploads (docs/attachments.md).
//!
//! | Variable | Meaning | Default |
//! |---|---|---|
//! | `PUSH_ATTACHMENT_UPLOAD_CHUNK_BYTES` | the size of every chunk but the last, 1048576 to 67108864 | `8388608` |
//! | `PUSH_ATTACHMENT_UPLOAD_MAX_OPEN_SESSIONS` | open upload sessions per user, 1 to 32 | `4` |
//! | `PUSH_ATTACHMENT_UPLOAD_CHUNK_RETRIES` | how often the bytes of one chunk may arrive in vain before they count toward the day, 1 to 20 | `4` |
//! | `PUSH_ATTACHMENT_UPLOAD_SESSION_TTL_SECONDS` | how long a session lives, 60 to 604800 | `86400` |

use std::time::Duration;

use push_domain::ChunkRetries;

use crate::config::{ConfigError, number_in};

const MIB: u64 = 1024 * 1024;

/// What an admin decided about resumable uploads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UploadSessionConfig {
    /// The size of every chunk but the last, in bytes.
    pub chunk_bytes: u64,
    /// The open sessions one user may hold.
    pub max_open: u32,
    /// How often the bytes of one chunk may arrive in vain before they count.
    pub chunk_retries: ChunkRetries,
    /// How long a session lives from its creation.
    pub ttl: Duration,
}

impl UploadSessionConfig {
    pub(super) fn from_lookup(
        lookup: &impl Fn(&str) -> Option<String>,
    ) -> Result<Self, ConfigError> {
        Ok(Self {
            chunk_bytes: number_in(
                lookup,
                "PUSH_ATTACHMENT_UPLOAD_CHUNK_BYTES",
                8 * MIB,
                MIB..=64 * MIB,
            )?,
            max_open: number_in(
                lookup,
                "PUSH_ATTACHMENT_UPLOAD_MAX_OPEN_SESSIONS",
                4,
                1..=32,
            )?,
            chunk_retries: ChunkRetries(number_in(
                lookup,
                "PUSH_ATTACHMENT_UPLOAD_CHUNK_RETRIES",
                4,
                1..=20,
            )?),
            ttl: Duration::from_secs(number_in(
                lookup,
                "PUSH_ATTACHMENT_UPLOAD_SESSION_TTL_SECONDS",
                24 * 3600,
                60..=7 * 24 * 3600,
            )?),
        })
    }
}
