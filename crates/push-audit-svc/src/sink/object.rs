//! Opening a store from its URL, with the providers that attachments use.

use std::sync::Arc;

use object_store::local::LocalFileSystem;
use push_blob::config::BlobConfig;

use super::s3::S3Options;
use super::{SinkError, TrailStore};

/// Opens the store at `url`: `file:///path`, `s3://bucket/prefix`, `gs://bucket/prefix` or
/// `https://account.blob.core.windows.net/container/prefix`. A store in memory is refused,
/// because it loses the trail on restart. Local files are synced to disk after each change.
/// An S3 store is reached with `s3`, and every object written to it carries its SHA-256.
/// The error never shows the URL.
pub async fn open(url: &str, s3: &S3Options) -> Result<TrailStore, SinkError> {
    let refused = || SinkError::Open("the URL or its provider settings are not valid".into());
    let parsed = url::Url::parse(url).map_err(|_| refused())?;
    match parsed.scheme() {
        "memory" => Err(SinkError::Open(
            "a store in memory loses the trail on restart; use a durable store".into(),
        )),
        "file" => {
            let root = parsed.to_file_path().map_err(|()| refused())?;
            let files = LocalFileSystem::new_with_prefix(&root).map_err(|_| refused())?;
            Ok(TrailStore::files(Arc::new(files), root))
        }
        "s3" => {
            let builder = s3.builder(&parsed).ok_or_else(refused)?;
            let store = builder.build().await.map_err(|_| refused())?;
            Ok(TrailStore::new(store.object_store()))
        }
        _ => {
            let store = BlobConfig::from_url(url, "")
                .map_err(|_| refused())?
                .build()
                .await
                .map_err(|_| refused())?;
            Ok(TrailStore::new(store.object_store()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_directory_url_opens_a_store_of_files() {
        let directory = tempfile::tempdir().unwrap();
        let url = url::Url::from_directory_path(directory.path()).unwrap();

        let store = open(url.as_str(), &S3Options::default()).await.unwrap();
        store
            .create("manifests/0/day.json", b"{}".to_vec())
            .await
            .unwrap();

        assert!(directory.path().join("manifests/0/day.json").exists());
        let missing = url::Url::from_directory_path(directory.path().join("absent")).unwrap();
        assert!(open(missing.as_str(), &S3Options::default()).await.is_err());
    }

    #[tokio::test]
    async fn a_store_in_memory_is_refused() {
        let refused = open("memory:///", &S3Options::default()).await.unwrap_err();

        assert!(refused.to_string().contains("durable"), "{refused}");
    }

    #[tokio::test]
    async fn a_url_with_credentials_is_refused_without_showing_them() {
        for url in ["s3://user:secret@bucket/trail", "not a url secret"] {
            let refused = open(url, &S3Options::default()).await.unwrap_err();
            assert!(!refused.to_string().contains("secret"), "{refused}");
        }
    }
}
