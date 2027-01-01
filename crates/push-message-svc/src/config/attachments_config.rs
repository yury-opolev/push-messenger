//! The image and file attachment settings of message-svc.

use std::time::Duration;

use push_credentials::Rejected;
use push_proto::{DOWNLOAD_METHODS_VARIABLE, DownloadMethods};

use super::{ConfigError, flag, number_in, problem, redacted, seconds_in};
use crate::files_config::FilesConfig;

/// Attachments (spec 2026-12-09 image attachments §3, and file attachments).
#[derive(Clone, PartialEq, Eq)]
pub struct AttachmentsConfig {
    pub bytes: crate::ByteConfig,
    /// Whether uploads, sends with attachments and links are served
    /// (`PUSH_ATTACHMENTS_ENABLED`).
    pub enabled: bool,
    /// The largest upload, in bytes received (`PUSH_ATTACHMENT_MAX_BYTES`).
    pub max_bytes: u64,
    /// The most pixels of an image (`PUSH_ATTACHMENT_MAX_PIXELS`).
    pub max_pixels: u64,
    /// Uploads per user per rolling hour (`PUSH_ATTACHMENT_UPLOADS_PER_HOUR`).
    pub uploads_per_hour: u32,
    /// Bytes received per user per rolling 24 hours (`PUSH_ATTACHMENT_BYTES_PER_DAY`).
    pub bytes_per_day: u64,
    /// How long a download link works (`PUSH_ATTACHMENT_LINK_TTL_S`).
    pub link_ttl: Duration,
    /// The forms of download that are served and that links are issued for (`PUSH_ATTACHMENT_DOWNLOAD_METHODS`).
    pub download_methods: DownloadMethods,
    /// Images decoded at once by this process
    /// (`PUSH_ATTACHMENT_MAX_CONCURRENT_DECODES`).
    pub max_concurrent_decodes: usize,
    /// Upload bodies buffered at once by this process
    /// (`PUSH_ATTACHMENT_MAX_CONCURRENT_UPLOADS`).
    pub max_concurrent_uploads: usize,
    /// The link HMAC key, base64 as configured (`PUSH_ATTACHMENT_LINK_KEY`).
    pub link_key: Option<String>,
    /// Its standby during a rotation (`PUSH_ATTACHMENT_LINK_KEY_SECONDARY`).
    pub link_key_secondary: Option<String>,
    /// Files besides images ([`FilesConfig`]).
    pub files: FilesConfig,
}

impl Default for AttachmentsConfig {
    fn default() -> Self {
        Self {
            bytes: crate::ByteConfig::default(),
            enabled: false,
            max_bytes: 10 * 1024 * 1024,
            max_pixels: 40_000_000,
            uploads_per_hour: 60,
            bytes_per_day: 200 * 1024 * 1024,
            link_ttl: Duration::from_secs(300),
            download_methods: DownloadMethods::default(),
            max_concurrent_decodes: 1,
            max_concurrent_uploads: 8,
            link_key: None,
            link_key_secondary: None,
            files: FilesConfig::default(),
        }
    }
}

impl std::fmt::Debug for AttachmentsConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AttachmentsConfig")
            .field("enabled", &self.enabled)
            .field("max_bytes", &self.max_bytes)
            .field("max_pixels", &self.max_pixels)
            .field("uploads_per_hour", &self.uploads_per_hour)
            .field("bytes_per_day", &self.bytes_per_day)
            .field("link_ttl", &self.link_ttl)
            .field("download_methods", &self.download_methods)
            .field("max_concurrent_decodes", &self.max_concurrent_decodes)
            .field("max_concurrent_uploads", &self.max_concurrent_uploads)
            .field("link_key", &self.link_key.as_ref().map(|_| "<redacted>"))
            .field(
                "link_key_secondary",
                &self.link_key_secondary.as_ref().map(|_| "<redacted>"),
            )
            .field("files", &self.files)
            .finish()
    }
}

/// The link keys as configured, primary then standby, checked as the service will use them.
fn link_keys(
    lookup: &impl Fn(&str) -> Option<String>,
    overlap: bool,
    enabled: bool,
) -> Result<(Option<String>, Option<String>), ConfigError> {
    const KEY: &str = "PUSH_ATTACHMENT_LINK_KEY";
    const SECONDARY: &str = "PUSH_ATTACHMENT_LINK_KEY_SECONDARY";
    let link_key = push_credentials::application_secret(lookup, KEY).map_err(problem)?;
    if enabled && link_key.is_none() {
        return Err(ConfigError::Missing(KEY));
    }
    let secondary = push_credentials::secondary_application_secret(
        lookup,
        KEY,
        SECONDARY,
        overlap,
        link_key.is_some(),
    )
    .map_err(problem)?;
    if let Some(key) = &link_key {
        crate::attachments::LinkKeys::checked(key, secondary.as_deref()).map_err(
            |(rejected, reason)| {
                let name = match rejected {
                    Rejected::Primary => KEY,
                    Rejected::Secondary => SECONDARY,
                };
                redacted(name, reason)
            },
        )?;
    }
    Ok((link_key, secondary))
}

fn download_methods(
    lookup: &impl Fn(&str) -> Option<String>,
) -> Result<DownloadMethods, ConfigError> {
    let value = lookup(DOWNLOAD_METHODS_VARIABLE);
    DownloadMethods::from_setting(value.as_deref()).map_err(|error| ConfigError::Invalid {
        name: DOWNLOAD_METHODS_VARIABLE,
        value: value.unwrap_or_default(),
        reason: error.to_string(),
    })
}

/// `PUSH_ATTACHMENT_MAX_CONCURRENT_UPLOADS`.
pub(crate) fn image_places(lookup: &impl Fn(&str) -> Option<String>) -> Result<usize, ConfigError> {
    number_in(lookup, "PUSH_ATTACHMENT_MAX_CONCURRENT_UPLOADS", 8, 2..=256)
}

impl AttachmentsConfig {
    pub(super) fn from_lookup(
        lookup: &impl Fn(&str) -> Option<String>,
        overlap: bool,
    ) -> Result<Self, ConfigError> {
        let enabled = flag(lookup, "PUSH_ATTACHMENTS_ENABLED", false)?;
        let (link_key, link_key_secondary) = link_keys(lookup, overlap, enabled)?;
        Ok(Self {
            bytes: crate::ByteConfig::from_lookup(lookup).map_err(|_| {
                redacted(
                    "PUSH_ATTACHMENT_STORE",
                    "incomplete or invalid byte storage configuration".into(),
                )
            })?,
            enabled,
            max_bytes: number_in(
                lookup,
                "PUSH_ATTACHMENT_MAX_BYTES",
                10 * 1024 * 1024,
                1..=100 * 1024 * 1024,
            )?,
            max_pixels: number_in(
                lookup,
                "PUSH_ATTACHMENT_MAX_PIXELS",
                40_000_000,
                1..=u64::MAX,
            )?,
            uploads_per_hour: number_in(
                lookup,
                "PUSH_ATTACHMENT_UPLOADS_PER_HOUR",
                60,
                1..=u32::MAX,
            )?,
            bytes_per_day: number_in(
                lookup,
                "PUSH_ATTACHMENT_BYTES_PER_DAY",
                200 * 1024 * 1024,
                1..=u64::MAX,
            )?,
            link_ttl: seconds_in(lookup, "PUSH_ATTACHMENT_LINK_TTL_S", 300, 30..=3600)?,
            download_methods: download_methods(lookup)?,
            max_concurrent_decodes: number_in(
                lookup,
                "PUSH_ATTACHMENT_MAX_CONCURRENT_DECODES",
                1,
                1..=64,
            )?,
            max_concurrent_uploads: image_places(lookup)?,
            link_key,
            link_key_secondary,
            files: FilesConfig::from_lookup(lookup)?,
        })
    }
}

#[cfg(test)]
mod tests;
