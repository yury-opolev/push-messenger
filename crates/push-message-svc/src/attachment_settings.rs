//! How message-svc serves attachments, from the configuration.

use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use push_credentials::{ReloadableSecret, SecretReloader};
use push_domain::{AttachmentId, Quota, UserId};
use push_media::Limits;
use push_proto::DownloadMethods;
use push_proto::v1::AttachmentLinkReply;
use tokio_util::sync::CancellationToken;

use crate::attachments::{LinkKeys, link_path, unsigned_path};
use crate::blocklist::HashBlocklist;
use crate::config::AttachmentsConfig;
use crate::convert::micros;
use crate::files_config::FilesConfig;

/// How message-svc serves attachments, when they are enabled.
#[derive(Debug, Clone)]
pub struct AttachmentSettings {
    /// The link keys, read at every link and download, so a reload applies at once.
    pub keys: ReloadableSecret<LinkKeys>,
    /// The largest upload, in bytes received.
    pub max_bytes: u64,
    /// The most pixels of an image.
    pub max_pixels: u64,
    /// The upload quotas of each user.
    pub quota: Quota,
    /// How long a link works.
    pub link_ttl: TimeDelta,
    /// The forms of download that are served, and that a link is issued for.
    pub download_methods: DownloadMethods,
    /// Images decoded at once by this process.
    pub max_concurrent_decodes: usize,
    /// Upload bodies buffered at once by this process, each up to `max_bytes`.
    pub max_concurrent_uploads: usize,
    /// Files besides images: the policy, the size and the storage limits.
    pub files: FilesConfig,
    /// The refused SHA-256 digests of files, reloaded while the service runs.
    pub blocklist: Arc<HashBlocklist>,
}

impl AttachmentSettings {
    /// With `keys` and the default limits: 10 MiB, 40 MP, the default quota,
    /// 5-minute links, 1 decode and 8 buffered uploads at once, and no files.
    pub fn new(keys: ReloadableSecret<LinkKeys>) -> Self {
        Self {
            keys,
            max_bytes: 10 * 1024 * 1024,
            max_pixels: Limits::default().max_pixels,
            quota: Quota::default(),
            link_ttl: TimeDelta::seconds(300),
            download_methods: DownloadMethods::default(),
            max_concurrent_decodes: 1,
            max_concurrent_uploads: 8,
            files: FilesConfig::default(),
            blocklist: Arc::new(HashBlocklist::empty()),
        }
    }

    /// The files one message may carry: none while files are off.
    pub fn max_files_per_message(&self) -> usize {
        if self.files.enabled {
            self.files.max_per_message
        } else {
            0
        }
    }

    /// Reads the blocklist file again at the configured interval until `shutdown`; none
    /// without a blocklist file. The task ends with `shutdown`, so its handle may be dropped.
    pub fn watch_blocklist(
        &self,
        shutdown: &CancellationToken,
    ) -> Option<tokio::task::JoinHandle<()>> {
        self.blocklist
            .spawn(self.files.blocklist_reload, shutdown.clone())
    }

    /// A link to `attachment` for `user`, valid for the link TTL from `now`.
    pub(crate) fn link(
        &self,
        attachment: AttachmentId,
        user: UserId,
        now: DateTime<Utc>,
    ) -> AttachmentLinkReply {
        let expires_at = micros(now + self.link_ttl);
        let signature = self.keys.current().sign(attachment.0, expires_at, user.0);
        self.reply(attachment, user, (expires_at, signature))
    }

    pub(crate) fn owner_link(
        &self,
        attachment: AttachmentId,
        agent: UserId,
        owner: UserId,
        now: DateTime<Utc>,
    ) -> AttachmentLinkReply {
        let expires_at = micros(now + self.link_ttl);
        let signature = self
            .keys
            .current()
            .sign_owner(attachment.0, expires_at, agent.0, owner.0);
        self.reply(attachment, agent, (expires_at, signature))
    }

    /// The link in the forms that are on. The parts of a form that is off are empty, so
    /// nobody holds a credential that opens nothing.
    fn reply(
        &self,
        attachment: AttachmentId,
        user: UserId,
        (expires_at, signature): (i64, String),
    ) -> AttachmentLinkReply {
        let mut reply = AttachmentLinkReply {
            expires_at,
            ..AttachmentLinkReply::default()
        };
        if self.download_methods.query {
            reply.url = link_path(attachment.0, expires_at, user.0, &signature);
        }
        if self.download_methods.header {
            reply.url_without_signature = unsigned_path(attachment.0, expires_at, user.0);
            reply.signature = signature;
        }
        reply
    }
}

/// The attachment settings when attachments are enabled, their link keys registered with
/// `reloader` so a rotated key file applies from the next link on.
pub(crate) fn attachment_settings(
    reloader: &SecretReloader,
    config: &AttachmentsConfig,
) -> anyhow::Result<Option<AttachmentSettings>> {
    let (true, Some(key)) = (config.enabled, config.link_key.as_deref()) else {
        return Ok(None);
    };
    let keys = reloader
        .watch(
            ("PUSH_ATTACHMENT_LINK_KEY", key),
            config
                .link_key_secondary
                .as_deref()
                .map(|secondary| ("PUSH_ATTACHMENT_LINK_KEY_SECONDARY", secondary)),
            LinkKeys::build,
        )
        .map_err(crate::config::problem)?;
    Ok(Some(AttachmentSettings {
        keys,
        max_bytes: config.max_bytes,
        max_pixels: config.max_pixels,
        quota: Quota {
            uploads_per_hour: config.uploads_per_hour,
            bytes_per_day: config.bytes_per_day,
        },
        link_ttl: crate::server::delta(config.link_ttl),
        download_methods: config.download_methods,
        max_concurrent_decodes: config.max_concurrent_decodes,
        max_concurrent_uploads: config.max_concurrent_uploads,
        files: config.files.clone(),
        blocklist: Arc::new(load_blocklist(&config.files)?),
    }))
}

/// The blocklist the admin named, read now so a service never starts without it, or none.
fn load_blocklist(files: &FilesConfig) -> anyhow::Result<HashBlocklist> {
    match &files.hash_blocklist {
        Some(path) => Ok(HashBlocklist::load(path)?),
        None => Ok(HashBlocklist::empty()),
    }
}

#[cfg(test)]
mod tests;
