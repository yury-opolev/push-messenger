//! Real gateway/SDK signed downloads over encrypted local storage (and optional MinIO).
mod common;

use common::Stack;
use futures_util::StreamExt;
use push_domain::BlobStore;
use std::{path::PathBuf, time::Duration};

struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        let path = std::env::current_dir()
            .unwrap()
            .join("target")
            .join(format!("blob-images-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn images(minio: bool) {
    let directory = Directory::new();
    let objects = directory.0.join("objects");
    let apps = directory.0.join("apps");
    std::fs::create_dir_all(&objects).unwrap();
    std::fs::create_dir_all(&apps).unwrap();
    let key = directory.0.join("kek");
    std::fs::write(&key, [7; 32]).unwrap();
    let (mut datastores, _containers) = common::attachments_datastores().await;
    let url = datastores
        .message_svc
        .iter()
        .find(|(k, _)| k == "PUSH_DATABASE_URL")
        .unwrap()
        .1
        .clone();
    let mut values = vec![
        (
            "PUSH_ATTACHMENT_STORE".to_owned(),
            "object-store".to_owned(),
        ),
        ("PUSH_ATTACHMENT_KEY_PROVIDER".into(), "local".into()),
        (
            "PUSH_ATTACHMENT_KEY_FILE".into(),
            key.to_string_lossy().into_owned(),
        ),
        ("PUSH_ATTACHMENT_SEGMENT_BYTES".into(), "1024".into()),
        (
            "PUSH_ATTACHMENT_STORE_PREFIX".into(),
            format!("smoke-{}", uuid::Uuid::new_v4()),
        ),
    ];
    if minio {
        let env = |name| std::env::var(name).expect(name);
        values.extend([
            (
                "PUSH_ATTACHMENT_STORE_URL".into(),
                format!("s3://{}", env("PUSH_BLOB_MINIO_BUCKET")),
            ),
            (
                "PUSH_ATTACHMENT_STORE_S3_ENDPOINT".into(),
                env("PUSH_BLOB_MINIO_ENDPOINT"),
            ),
            ("PUSH_ATTACHMENT_STORE_S3_REGION".into(), "us-east-1".into()),
            ("PUSH_ATTACHMENT_STORE_S3_PATH_STYLE".into(), "true".into()),
            ("PUSH_ATTACHMENT_STORE_ALLOW_HTTP".into(), "true".into()),
            (
                "PUSH_ATTACHMENT_STORE_S3_ACCESS_KEY_FILE".into(),
                env("PUSH_BLOB_MINIO_ACCESS_KEY_FILE"),
            ),
            (
                "PUSH_ATTACHMENT_STORE_S3_SECRET_KEY_FILE".into(),
                env("PUSH_BLOB_MINIO_SECRET_KEY_FILE"),
            ),
        ]);
    } else {
        values.push((
            "PUSH_ATTACHMENT_STORE_URL".into(),
            reqwest::Url::from_directory_path(&objects)
                .unwrap()
                .to_string(),
        ));
    }
    let raw = push_blob::config::BlobConfig::from_lookup(&|name| {
        values
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    })
    .unwrap()
    .build()
    .await
    .unwrap();
    datastores.message_svc.extend(values);
    let stack = Stack::start(datastores).await;
    let mut target = stack.smoke_target(apps.to_string_lossy().into_owned());
    target.attachments = true;
    tokio::time::timeout(Duration::from_secs(120), push_smoke::images(&target))
        .await
        .unwrap()
        .unwrap();
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    let ids: Vec<uuid::Uuid> =
        sqlx::query_scalar("SELECT object_id FROM messaging.attachment_blob_records")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert!(!ids.is_empty());
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM messaging.attachment_data")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        count, 0,
        "object-store uploads leave no PostgreSQL attachment bytes"
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM messaging.attachment_blob_chunks")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        count, 0,
        "object-store uploads leave no PostgreSQL blob chunks"
    );
    for id in &ids {
        let mut read = raw
            .get(push_domain::AttachmentId(*id), None)
            .await
            .unwrap()
            .unwrap();
        let mut ciphertext = Vec::new();
        while let Some(part) = read.body.next().await {
            ciphertext.extend_from_slice(&part.unwrap());
        }
        assert!(ciphertext.starts_with(b"PUSHBLB\0"));
        assert!(!ciphertext.windows(8).any(|p| p == b"\x89PNG\r\n\x1a\n"));
    }
    // The trigger is also exercised by direct metadata deletion, independent of domain callers.
    sqlx::query("DELETE FROM messaging.attachments")
        .execute(&pool)
        .await
        .unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM messaging.attachment_blob_records")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        count, 0,
        "metadata deletion removes live encryption envelopes"
    );
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let count: i64 =
                sqlx::query_scalar("SELECT count(*) FROM messaging.attachment_blob_deletions")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            if count == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    for id in ids {
        assert!(
            raw.get(push_domain::AttachmentId(id), None)
                .await
                .unwrap()
                .is_none()
        );
    }
    pool.close().await;
    stack.stop().await;
}

#[tokio::test]
#[ignore = "opt-in encrypted local storage smoke; requires Docker"]
async fn encrypted_local_images_through_the_whole_stack() {
    images(false).await;
}

#[tokio::test]
#[ignore = "requires disposable MinIO bucket and PUSH_BLOB_MINIO_* file credentials"]
async fn encrypted_minio_images_through_the_whole_stack() {
    images(true).await;
}
