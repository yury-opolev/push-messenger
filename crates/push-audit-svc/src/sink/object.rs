//! Opening a store from its URL, with the providers that attachments use.

use std::sync::Arc;

use object_store::local::LocalFileSystem;
use push_blob::config::{BlobBuilder, BlobConfig};

use super::s3::S3Options;
use super::{SinkError, TrailStore};

/// Opens the store at `url`: `file:///path`, `s3://bucket/prefix`, `gs://bucket/prefix` or
/// `https://account.blob.core.windows.net/container/prefix`. A store in memory is refused,
/// because it loses the trail on restart. Local files are synced to disk after each change.
/// An S3 store is reached with `s3`, and every object written to it carries its SHA-256.
/// The error never shows the URL.
pub async fn open(url: &str, s3: &S3Options) -> Result<TrailStore, SinkError> {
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
        "s3" => cloud(s3.builder(&parsed).ok_or_else(refused)?).await,
        _ => cloud(BlobConfig::from_url(url, "").map_err(|_| refused())?).await,
    }
}

/// Opens the archive at `url`, as [`open`] does. An S3 archive reads each object by its only
/// version, because S3 Object Lock keeps every version ([`super::bucket`]).
pub async fn open_archive(url: &str, s3: &S3Options) -> Result<TrailStore, SinkError> {
    let parsed = url::Url::parse(url).map_err(|_| refused())?;
    if parsed.scheme() != "s3" {
        return open(url, s3).await;
    }
    let builder = s3.builder(&parsed).ok_or_else(refused)?;
    let blobs = builder.build().await.map_err(|_| refused())?;
    let credentials = blobs.s3_credentials().ok_or_else(refused)?;
    let bucket = s3.bucket(&parsed, credentials).ok_or_else(refused)??;
    Ok(TrailStore::versioned(
        blobs.object_store(),
        Arc::new(bucket),
    ))
}

/// The cloud store that `builder` describes.
async fn cloud(builder: BlobBuilder) -> Result<TrailStore, SinkError> {
    let store = builder.build().await.map_err(|_| refused())?;
    Ok(TrailStore::new(store.object_store()))
}

fn refused() -> SinkError {
    SinkError::Open("the URL or its provider settings are not valid".into())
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

    #[tokio::test]
    async fn a_cloud_url_opens_without_reaching_the_cloud() {
        let store = open("gs://trail-bucket/archive", &S3Options::default()).await;
        assert!(store.is_ok(), "{store:?}");
        let s3 = open("s3://trail-bucket/archive", &S3Options::default()).await;
        assert!(s3.is_ok(), "{s3:?}");
    }

    #[tokio::test]
    async fn only_an_s3_archive_reads_by_versions() {
        let options = S3Options::default();
        let s3 = open_archive("s3://trail-bucket/archive", &options)
            .await
            .unwrap();
        let gcs = open_archive("gs://trail-bucket/archive", &options)
            .await
            .unwrap();

        assert!(s3.bucket().is_some());
        assert!(gcs.bucket().is_none());
        for url in ["not a url", "s3://trail-bucket/archive?x=1"] {
            let refused = open_archive(url, &options).await.unwrap_err();
            assert!(matches!(refused, SinkError::Open(_)), "{refused}");
        }
    }

    #[tokio::test]
    async fn an_unknown_scheme_or_bad_s3_settings_are_refused() {
        let bad_endpoint = S3Options {
            endpoint: Some("ftp://minio.example".into()),
            ..S3Options::default()
        };
        let hosted_address = S3Options {
            endpoint: Some("http://127.0.0.1:9000".into()),
            virtual_hosted: true,
            ..S3Options::default()
        };
        for (url, options) in [
            ("https://unknown.example/trail", S3Options::default()),
            ("ftp://trail/archive", S3Options::default()),
            ("s3://trail/archive?x=1", S3Options::default()),
            ("s3://trail/archive", bad_endpoint),
            ("s3://trail/archive", hosted_address),
            ("file://remote-host/share/trail", S3Options::default()),
        ] {
            let refused = open(url, &options).await.unwrap_err();
            assert!(matches!(refused, SinkError::Open(_)), "{url}: {refused}");
            assert!(!refused.to_string().contains("trail"), "{refused}");
        }
    }
}
