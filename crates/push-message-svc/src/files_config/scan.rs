//! Content scans (docs/attachments.md): whether uploads wait for a scanner, where it is, and
//! how long the server waits for it.
//!
//! | Variable | Meaning | Default |
//! |---|---|---|
//! | `PUSH_ATTACHMENT_SCAN_MODE` | `none` or `hook`: with `hook`, files wait for the scanner's verdict | `none` |
//! | `PUSH_ATTACHMENT_SCAN_URL` | the scanner's webhook; required with `hook`, and `https` | none |
//! | `PUSH_ATTACHMENT_SCAN_TOKEN` | a bearer token sent to the scanner; a secret, so from the environment only | none |
//! | `PUSH_ATTACHMENT_SCAN_ALLOW_HTTP` | `true` or `false`: accept a plain `http` URL, for a scanner inside the cluster | `false` |
//! | `PUSH_ATTACHMENT_SCAN_TIMEOUT_SECONDS` | how long one scan may take, 1 to 3600 | `120` |
//! | `PUSH_ATTACHMENT_SCAN_RETRIES` | how often a failed scan is tried again before the file is quarantined, 0 to 10 | `2` |
//! | `PUSH_ATTACHMENT_SCAN_CONCURRENCY` | scans this process runs at once, 1 to 32 | `2` |
//! | `PUSH_ATTACHMENT_SCAN_QUARANTINE_RETENTION_DAYS` | days the bytes of a quarantined file are kept for an admin; 0 deletes them at once, 0 to 365 | `0` |
//! | `PUSH_ATTACHMENT_SCAN_IMAGES` | `true` or `false`: scan images too | `false` |

use std::str::FromStr;
use std::time::Duration;

use push_domain::AttachmentKind;

use crate::config::{ConfigError, flag, number_in, parsed};

const MODE: &str = "PUSH_ATTACHMENT_SCAN_MODE";
const URL: &str = "PUSH_ATTACHMENT_SCAN_URL";

/// Whether uploads are scanned.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ScanMode {
    /// Nothing is scanned.
    #[default]
    None,
    /// A webhook scans the bytes; a file waits for its verdict.
    Hook,
}

impl FromStr for ScanMode {
    type Err = String;

    /// Parses `none` or `hook`, ASCII case aside.
    fn from_str(text: &str) -> Result<Self, String> {
        match text.trim().to_ascii_lowercase().as_str() {
            "none" => Ok(Self::None),
            "hook" => Ok(Self::Hook),
            other => Err(format!("{other:?} is not none or hook")),
        }
    }
}

/// The bearer token of the scanner. Never shown in a log or a debug print.
#[derive(Clone, PartialEq, Eq)]
pub struct ScanToken(String);

impl ScanToken {
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for ScanToken {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ScanToken(<redacted>)")
    }
}

/// What an admin decided about content scans.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanConfig {
    pub mode: ScanMode,
    /// The webhook, when the mode is `hook`.
    pub url: Option<String>,
    pub token: Option<ScanToken>,
    /// How long one scan may take.
    pub timeout: Duration,
    /// How often a failed scan is tried again.
    pub retries: u32,
    /// Scans this process runs at once.
    pub concurrency: usize,
    /// How long the bytes of a quarantined file are kept.
    pub quarantine_retention: Duration,
    /// Whether images are scanned too.
    pub scan_images: bool,
}

impl Default for ScanConfig {
    fn default() -> Self {
        Self::from_lookup(&|_| None).expect("the defaults are valid")
    }
}

impl ScanConfig {
    pub(super) fn from_lookup(
        lookup: &impl Fn(&str) -> Option<String>,
    ) -> Result<Self, ConfigError> {
        let mode = parsed(lookup, MODE, ScanMode::None)?;
        let allow_http = flag(lookup, "PUSH_ATTACHMENT_SCAN_ALLOW_HTTP", false)?;
        let days = number_in(
            lookup,
            "PUSH_ATTACHMENT_SCAN_QUARANTINE_RETENTION_DAYS",
            0u64,
            0..=365,
        )?;
        Ok(Self {
            mode,
            url: webhook(lookup, mode, allow_http)?,
            token: lookup("PUSH_ATTACHMENT_SCAN_TOKEN")
                .map(|token| token.trim().to_owned())
                .filter(|token| !token.is_empty())
                .map(ScanToken),
            timeout: Duration::from_secs(number_in(
                lookup,
                "PUSH_ATTACHMENT_SCAN_TIMEOUT_SECONDS",
                120,
                1..=3600,
            )?),
            retries: number_in(lookup, "PUSH_ATTACHMENT_SCAN_RETRIES", 2, 0..=10)?,
            concurrency: number_in(lookup, "PUSH_ATTACHMENT_SCAN_CONCURRENCY", 2, 1..=32)?,
            quarantine_retention: Duration::from_secs(days * 24 * 3600),
            scan_images: flag(lookup, "PUSH_ATTACHMENT_SCAN_IMAGES", false)?,
        })
    }

    /// Whether an upload of `kind` waits for a verdict: files do under `hook`, images only
    /// when they are scanned too.
    pub fn scans(&self, kind: AttachmentKind) -> bool {
        self.mode == ScanMode::Hook && (kind == AttachmentKind::File || self.scan_images)
    }
}

/// The webhook of `PUSH_ATTACHMENT_SCAN_URL`: required under `hook`, and `https` unless
/// `allow_http`. The scanner gets the bytes of every file, so the transport is not left to
/// chance. The URL is never shown: it may carry a password.
fn webhook(
    lookup: &impl Fn(&str) -> Option<String>,
    mode: ScanMode,
    allow_http: bool,
) -> Result<Option<String>, ConfigError> {
    if mode == ScanMode::None {
        return Ok(None);
    }
    let invalid = |reason: &str| ConfigError::Invalid {
        name: URL,
        value: "<redacted>".to_owned(),
        reason: reason.to_owned(),
    };
    let text = lookup(URL).map(|text| text.trim().to_owned());
    let text = text
        .filter(|text| !text.is_empty())
        .ok_or_else(|| invalid("required when the scan mode is hook"))?;
    let url = reqwest::Url::parse(&text).map_err(|_| invalid("not a URL"))?;
    let secure = url.scheme() == "https" || (allow_http && url.scheme() == "http");
    if !secure || url.host_str().is_none() {
        return Err(invalid(
            "must be an https URL (http only with PUSH_ATTACHMENT_SCAN_ALLOW_HTTP)",
        ));
    }
    Ok(Some(text))
}

#[cfg(test)]
mod tests;
