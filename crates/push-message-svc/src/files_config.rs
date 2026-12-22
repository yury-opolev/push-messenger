//! File attachments: the settings an admin gives and the limits they imply.
//!
//! | Variable | Meaning | Default |
//! |---|---|---|
//! | `PUSH_ATTACHMENT_FILES_ENABLED` | `true` or `false`: accept files besides images; needs attachments | `false` |
//! | `PUSH_ATTACHMENT_FILES_POLICY` | `allowlist`, `denylist` or `any` | `allowlist` |
//! | `PUSH_ATTACHMENT_FILES_ALLOW` | comma-separated groups and media types an allowlist accepts | the common document, archive, audio and video groups |
//! | `PUSH_ATTACHMENT_FILES_DENY` | comma-separated groups and media types a denylist refuses | none |
//! | `PUSH_ATTACHMENT_FILES_ALWAYS_DENY` | groups and types refused under every policy | `executables,scripts,installers` |
//! | `PUSH_ATTACHMENT_FILES_OVERRIDE_ALWAYS_DENY` | `true` or `false`: accept an exact type listed in the allow list although it is always denied | `false` |
//! | `PUSH_ATTACHMENT_MAX_FILE_BYTES` | the largest file in bytes, 1 to 262144000; 26214400 at most with the PostgreSQL byte store; 104857600 at most while audit copies attachment bytes | `26214400` |
//! | `PUSH_ATTACHMENT_STORAGE_PER_USER_BYTES` | stored bytes of images and files per user; 0 is unlimited | `2147483648` |
//! | `PUSH_ATTACHMENT_FILE_BYTES_PER_DAY` | file bytes received per user per rolling 24 hours, at least the largest file | 4 times the largest file |
//! | `PUSH_ATTACHMENT_REQUIRE_UPLOAD_DIGEST` | `true` or `false`: a file upload must carry its SHA-256 | `true` |
//! | `PUSH_ATTACHMENT_HASH_BLOCKLIST_FILE` | a file of SHA-256 digests in hex, one per line, that are refused | none |
//! | `PUSH_ATTACHMENT_HASH_BLOCKLIST_RELOAD_SECONDS` | how often the blocklist file is read again, 1 to 3600 | `30` |
//! | `PUSH_ATTACHMENT_MAX_CONCURRENT_FILE_UPLOADS` | file uploads buffered at once by this process, 1 to 64 | `2` |
//! | `PUSH_ATTACHMENT_FILES_MAX_PER_MESSAGE` | files one message carries, 1 to 20; a message always carries at most 4 images | `10` |

use std::path::PathBuf;
use std::time::Duration;

use push_audit::{AttachmentMode, AuditConfig, EventFamily};
use push_domain::{MAX_FILES_PER_MESSAGE, StorageQuota};
use push_media::files::{FilePolicy, PolicyError, PolicyMode};

use crate::config::{ConfigError, flag, number_in, parsed};

const MIB: u64 = 1024 * 1024;
/// The largest file a buffered upload holds, and the most while audit copies bytes.
const MAX_BUFFERED_FILE_BYTES: u64 = 100 * MIB;
/// The largest file: an upload streams to the object store, never held whole.
const MAX_STREAMED_FILE_BYTES: u64 = 250 * MIB;
/// The most the PostgreSQL byte store holds in one object.
const MAX_POSTGRES_FILE_BYTES: u64 = 25 * MIB;
const DEFAULT_ALLOW: &str =
    "pdf,text,markdown,csv,json,xml,log,office,opendocument,zip,gzip,tar,7z,audio,video";
const DEFAULT_ALWAYS_DENY: &str = "executables,scripts,installers";

/// What an admin decided about files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilesConfig {
    /// Whether files are accepted besides images.
    pub enabled: bool,
    /// Which detected types are stored.
    pub policy: FilePolicy,
    /// The largest file, in bytes.
    pub max_bytes: u64,
    /// The stored-bytes and daily file-bytes limits of each user.
    pub storage: StorageQuota,
    /// Whether a file upload must carry its SHA-256.
    pub require_upload_digest: bool,
    /// The file of refused SHA-256 digests.
    pub hash_blocklist: Option<PathBuf>,
    /// How often the blocklist file is read again.
    pub blocklist_reload: Duration,
    /// File uploads buffered at once by this process.
    pub max_concurrent_uploads: usize,
    /// The most files one message carries.
    pub max_per_message: usize,
}

impl Default for FilesConfig {
    fn default() -> Self {
        Self::from_lookup(&|_| None).expect("the defaults are valid")
    }
}

impl FilesConfig {
    /// The settings from the environment. Refuses what the Helm chart refuses too: a size
    /// out of range, a daily limit under one file, an unknown group.
    pub fn from_lookup(lookup: &impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let max_bytes = max_file_bytes(lookup)?;
        let file_bytes_per_day = number_in(
            lookup,
            "PUSH_ATTACHMENT_FILE_BYTES_PER_DAY",
            max_bytes.saturating_mul(4),
            max_bytes..=u64::MAX,
        )?;
        Ok(Self {
            enabled: flag(lookup, "PUSH_ATTACHMENT_FILES_ENABLED", false)?,
            policy: policy(lookup)?,
            max_bytes,
            storage: StorageQuota {
                bytes_per_user: parsed(
                    lookup,
                    "PUSH_ATTACHMENT_STORAGE_PER_USER_BYTES",
                    2048 * MIB,
                )?,
                file_bytes_per_day,
            },
            require_upload_digest: flag(lookup, "PUSH_ATTACHMENT_REQUIRE_UPLOAD_DIGEST", true)?,
            hash_blocklist: lookup("PUSH_ATTACHMENT_HASH_BLOCKLIST_FILE")
                .map(|path| path.trim().to_owned())
                .filter(|path| !path.is_empty())
                .map(PathBuf::from),
            blocklist_reload: Duration::from_secs(number_in(
                lookup,
                "PUSH_ATTACHMENT_HASH_BLOCKLIST_RELOAD_SECONDS",
                30,
                1..=3600,
            )?),
            max_concurrent_uploads: number_in(
                lookup,
                "PUSH_ATTACHMENT_MAX_CONCURRENT_FILE_UPLOADS",
                2,
                1..=64,
            )?,
            max_per_message: number_in(
                lookup,
                "PUSH_ATTACHMENT_FILES_MAX_PER_MESSAGE",
                10,
                1..=MAX_FILES_PER_MESSAGE,
            )?,
        })
    }

    /// The bytes of storage `used` leaves the user; none without a storage quota.
    pub fn quota_remaining(&self, used: u64) -> Option<u64> {
        let limit = self.storage.bytes_per_user;
        (limit != 0).then(|| limit.saturating_sub(used))
    }
}

/// `PUSH_ATTACHMENT_MAX_FILE_BYTES`, within what the byte store can hold. Past
/// [`MAX_BUFFERED_FILE_BYTES`] it also needs audit not to copy attachment bytes: the copy
/// and the export of push-audit-svc still buffer whole objects.
fn max_file_bytes(lookup: &impl Fn(&str) -> Option<String>) -> Result<u64, ConfigError> {
    const NAME: &str = "PUSH_ATTACHMENT_MAX_FILE_BYTES";
    let max = number_in(lookup, NAME, 25 * MIB, 1..=MAX_STREAMED_FILE_BYTES)?;
    let invalid = |reason: &str| ConfigError::Invalid {
        name: NAME,
        value: max.to_string(),
        reason: reason.to_owned(),
    };
    let postgres = crate::ByteConfig::from_lookup(lookup).is_ok_and(|bytes| bytes.is_postgres());
    if postgres && max > MAX_POSTGRES_FILE_BYTES {
        return Err(invalid(
            "the PostgreSQL byte store holds at most 26214400 bytes; use an object store",
        ));
    }
    if max > MAX_BUFFERED_FILE_BYTES && audit_copies_bytes(lookup) {
        return Err(invalid(
            "audit copies attachment bytes; set audit.attachments to hash or metadata to allow more than 104857600 bytes",
        ));
    }
    Ok(max)
}

/// Whether audit is on and keeps a copy of the bytes of attachments.
fn audit_copies_bytes(lookup: &impl Fn(&str) -> Option<String>) -> bool {
    AuditConfig::from_lookup(lookup).is_ok_and(|audit| {
        audit.enabled
            && audit.attachments == AttachmentMode::Bytes
            && audit.include.contains(&EventFamily::Attachments)
    })
}

fn policy(lookup: &impl Fn(&str) -> Option<String>) -> Result<FilePolicy, ConfigError> {
    let mode: PolicyMode = parsed(
        lookup,
        "PUSH_ATTACHMENT_FILES_POLICY",
        PolicyMode::Allowlist,
    )?;
    let allow = entries(lookup, "PUSH_ATTACHMENT_FILES_ALLOW", DEFAULT_ALLOW)?;
    let deny = entries(lookup, "PUSH_ATTACHMENT_FILES_DENY", "")?;
    let always_deny = entries(
        lookup,
        "PUSH_ATTACHMENT_FILES_ALWAYS_DENY",
        DEFAULT_ALWAYS_DENY,
    )?;
    let policy = FilePolicy::parse(mode, &allow, &deny, &always_deny)
        .map_err(|error| unknown_entry("PUSH_ATTACHMENT_FILES_POLICY", &error))?;
    let overridden = flag(lookup, "PUSH_ATTACHMENT_FILES_OVERRIDE_ALWAYS_DENY", false)?;
    Ok(policy.with_override_always_deny(overridden))
}

/// The comma-separated groups and media types of `name`, each known to the policy.
fn entries(
    lookup: &impl Fn(&str) -> Option<String>,
    name: &'static str,
    default: &str,
) -> Result<Vec<String>, ConfigError> {
    let entries: Vec<String> = lookup(name)
        .unwrap_or_else(|| default.to_owned())
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(str::to_owned)
        .collect();
    FilePolicy::parse(PolicyMode::Any, &entries, &[], &[])
        .map_err(|error| unknown_entry(name, &error))?;
    Ok(entries)
}

fn unknown_entry(name: &'static str, error: &PolicyError) -> ConfigError {
    ConfigError::Invalid {
        name,
        value: String::new(),
        reason: error.to_string(),
    }
}

#[cfg(test)]
mod tests;
