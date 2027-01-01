//! How uploads are received: the share of one user, and how slowly a body may arrive.
//!
//! | Variable | Meaning | Default |
//! |---|---|---|
//! | `PUSH_ATTACHMENT_UPLOADS_PER_USER` | uploads one user has in progress at once in this process, 1 to 16; below the places for images and the places for files | `2` |
//! | `PUSH_ATTACHMENT_UPLOAD_STALL_SECONDS` | the seconds in which a body must bring the bytes of its least speed, 5 to 120 | `30` |
//! | `PUSH_ATTACHMENT_UPLOAD_MIN_BYTES_PER_SECOND` | the least speed of a body, 1024 to 1048576 bytes a second | `8192` |

use std::time::Duration;

use crate::config::{ConfigError, number_in};

/// What an admin decided about receiving uploads, images and files alike.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReceivingConfig {
    /// The uploads one user has in progress at once in this process.
    pub per_user: u32,
    /// The time in which a body must bring the bytes of its least speed.
    pub stall: Duration,
    /// The least speed of a body.
    pub min_bytes_per_second: u64,
}

impl ReceivingConfig {
    /// The settings, where `images` and `files` are the places for uploads in this process.
    /// One user never has all of either.
    pub(super) fn from_lookup(
        lookup: &impl Fn(&str) -> Option<String>,
        images: usize,
        files: usize,
    ) -> Result<Self, ConfigError> {
        const PER_USER: &str = "PUSH_ATTACHMENT_UPLOADS_PER_USER";
        let per_user: u32 = number_in(lookup, PER_USER, 2, 1..=16)?;
        if per_user as usize >= images.min(files) {
            return Err(ConfigError::Invalid {
                name: PER_USER,
                value: per_user.to_string(),
                reason: format!(
                    "must be below the places for images ({images}) and for files ({files})"
                ),
            });
        }
        Ok(Self {
            per_user,
            stall: Duration::from_secs(number_in(
                lookup,
                "PUSH_ATTACHMENT_UPLOAD_STALL_SECONDS",
                30,
                5..=120,
            )?),
            min_bytes_per_second: number_in(
                lookup,
                "PUSH_ATTACHMENT_UPLOAD_MIN_BYTES_PER_SECOND",
                8 * 1024,
                1024..=1024 * 1024,
            )?,
        })
    }
}
