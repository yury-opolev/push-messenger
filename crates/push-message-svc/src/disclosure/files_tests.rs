//! `Identify` and the file limits it carries for `Ready`.

use std::sync::Arc;

use chrono::{TimeZone, Utc};
use push_credentials::ReloadableSecret;
use push_domain::attachments::{BlobRecord, Quota};
use push_domain::{
    Attachment, AttachmentFileStore, AttachmentId, AttachmentStore, DeviceId, FileUpload,
    InMemoryStore, ManualClock, Messaging, RecordingNotifier, StorageQuota, UserId,
};
use push_proto::id_bytes;
use push_proto::internal::v1::messaging_server::Messaging as MessagingRpc;
use push_proto::internal::v1::{IdentifyRequest, IdentifyResponse};
use push_proto::v1::Capability;
use tonic::Request;

use crate::attachments::{AttachmentSettings, LinkKeys};
use crate::files_config::FilesConfig;
use crate::grpc::MessagingApi;

type Clock = Arc<ManualClock>;

struct World {
    api: MessagingApi<InMemoryStore, Clock, Arc<RecordingNotifier>>,
    store: InMemoryStore,
    user: UserId,
    device: DeviceId,
}

fn files(enabled: bool, per_user: u64) -> FilesConfig {
    FilesConfig {
        enabled,
        max_bytes: 123,
        storage: StorageQuota {
            bytes_per_user: per_user,
            file_bytes_per_day: 1000,
        },
        ..FilesConfig::default()
    }
}

/// A world whose service serves attachments when `served`, with `files` configured.
async fn world(served: bool, files: FilesConfig) -> World {
    let clock = Arc::new(ManualClock::new(
        Utc.with_ymd_and_hms(2026, 12, 22, 12, 0, 0).unwrap(),
    ));
    let store = InMemoryStore::default();
    let messaging = Arc::new(
        Messaging::new(store.clone(), clock, Arc::new(RecordingNotifier::default()))
            .with_attachments(served),
    );
    let key = "a".repeat(44);
    let mut settings = AttachmentSettings::new(ReloadableSecret::fixed(
        LinkKeys::build(&key, None).unwrap(),
    ));
    settings.files = files;
    let (user, device) = (UserId::new(), DeviceId::new());
    messaging.device_registered(device, user).await.unwrap();
    World {
        api: MessagingApi::new(messaging).with_attachments(settings),
        store,
        user,
        device,
    }
}

impl World {
    async fn identify(&self) -> IdentifyResponse {
        let request = IdentifyRequest {
            user_id: id_bytes(self.user.0),
            device_id: id_bytes(self.device.0),
            issued_at: Utc::now().timestamp(),
        };
        self.api
            .identify(Request::new(request))
            .await
            .unwrap()
            .into_inner()
    }

    async fn store_bytes(&self, size: u64) {
        let at = Utc.with_ymd_and_hms(2026, 12, 22, 12, 0, 0).unwrap();
        let attachment = Attachment {
            id: AttachmentId::new(),
            uploader: self.user,
            conversation: None,
            message: None,
            ordinal: 0,
            media_type: "image/png".into(),
            size,
            width: 1,
            height: 1,
            sha256: vec![7; 32],
            thumbnail: Vec::new(),
            created_at: at,
            claimed_at: None,
            file: push_domain::FileMeta::default(),
        };
        self.store.reserve_blob(attachment.id).await.unwrap();
        let upload = FileUpload::image(attachment.clone(), BlobRecord::postgres(attachment.id));
        let quota = Quota {
            uploads_per_hour: 1000,
            bytes_per_day: 1 << 40,
        };
        self.store.put_file(upload, &quota, size, at).await.unwrap();
    }
}

fn offers(response: &IdentifyResponse, capability: Capability) -> bool {
    response.capabilities.contains(&i32::from(capability))
}

#[tokio::test]
async fn enabled_files_are_offered_with_their_limits_and_the_storage_left() {
    let world = world(true, files(true, 1000)).await;
    let before = world.identify().await;
    assert!(offers(&before, Capability::Attachments));
    assert!(offers(&before, Capability::FileAttachments));
    assert_eq!(before.attachment_max_file_bytes, 123);
    assert_eq!(before.attachment_quota_remaining, Some(1000));
    world.store_bytes(300).await;
    assert_eq!(world.identify().await.attachment_quota_remaining, Some(700));
    world.store_bytes(900).await;
    assert_eq!(world.identify().await.attachment_quota_remaining, Some(0));
}

#[tokio::test]
async fn no_storage_quota_leaves_the_remaining_bytes_unset() {
    let world = world(true, files(true, 0)).await;
    world.store_bytes(300).await;
    let response = world.identify().await;
    assert!(offers(&response, Capability::FileAttachments));
    assert_eq!(response.attachment_quota_remaining, None);
}

#[tokio::test]
async fn files_are_not_offered_when_off_or_when_attachments_are_not_served() {
    for (served, enabled) in [(true, false), (false, true)] {
        let world = world(served, files(enabled, 1000)).await;
        let response = world.identify().await;
        assert!(!offers(&response, Capability::FileAttachments));
        assert_eq!(response.attachment_max_file_bytes, 0);
        assert_eq!(response.attachment_quota_remaining, None);
    }
}
