//! Opening a store from its URL, with the providers that attachments use.

use std::sync::Arc;

use object_store::local::LocalFileSystem;
use push_blob::config::{BlobBuilder, BlobConfig};
use push_blob::provider::ObjectBlobStore;

use super::s3::S3Options;
use super::{AzureContainer, SinkError, TrailStore};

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

/// Opens the archive at `url`, as [`open`] does. An S3 or Azure archive reads each object by
/// its only version ([`super::bucket`]). An Azure archive must be named by its `https` URL,
/// which names its account. A GCS archive opens as a plain store, and the lock check refuses
/// it.
pub async fn open_archive(url: &str, s3: &S3Options) -> Result<TrailStore, SinkError> {
    let parsed = url::Url::parse(url).map_err(|_| refused())?;
    match parsed.scheme() {
        "s3" => s3_archive(&parsed, s3).await,
        "https" => azure_archive(url, &parsed).await,
        "az" | "azure" => Err(SinkError::Open(
            "name an Azure archive by its URL https://<account>.blob.core.windows.net/\
             <container>/<prefix>"
                .into(),
        )),
        _ => open(url, s3).await,
    }
}

async fn s3_archive(parsed: &url::Url, s3: &S3Options) -> Result<TrailStore, SinkError> {
    let builder = s3.builder(parsed).ok_or_else(refused)?;
    let blobs = builder.build().await.map_err(|_| refused())?;
    let credentials = blobs.s3_credentials().ok_or_else(refused)?;
    let bucket = s3.bucket(parsed, credentials).ok_or_else(refused)??;
    Ok(TrailStore::versioned(
        blobs.object_store(),
        Arc::new(bucket),
    ))
}

async fn azure_archive(url: &str, parsed: &url::Url) -> Result<TrailStore, SinkError> {
    let blobs = cloud_blobs(url).await?;
    let credentials = blobs.azure_credentials().ok_or_else(refused)?;
    let host = parsed.host_str().ok_or_else(refused)?;
    let path = parsed.path().trim_matches('/');
    let (container, prefix) = path.split_once('/').unwrap_or((path, ""));
    let base = url::Url::parse(&format!("https://{host}/{container}")).map_err(|_| refused())?;
    let container = Arc::new(AzureContainer::new(base, prefix, credentials)?);
    let store = TrailStore::versioned(blobs.object_store(), container.clone());
    Ok(store
        .with_holder(container.clone())
        .with_rehydrator(container))
}

/// The cloud store at `url`, as push-blob opens it.
async fn cloud_blobs(url: &str) -> Result<ObjectBlobStore, SinkError> {
    let builder = BlobConfig::from_url(url, "").map_err(|_| refused())?;
    builder.build().await.map_err(|_| refused())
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
    use crate::sink::bucket::Provider;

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
    async fn a_cloud_archive_reads_by_versions() {
        let options = S3Options::default();
        let urls = [
            ("s3://trail-bucket/archive", Provider::S3),
            (
                "https://account.blob.core.windows.net/trail/archive",
                Provider::Azure,
            ),
        ];
        for (url, provider) in urls {
            let archive = open_archive(url, &options).await.unwrap();
            assert_eq!(archive.bucket().unwrap().provider(), provider, "{url}");
        }
        let directory = tempfile::tempdir().unwrap();
        let files = url::Url::from_directory_path(directory.path()).unwrap();
        let local = open_archive(files.as_str(), &options).await.unwrap();
        assert!(local.bucket().is_none());
        let gcs = open_archive("gs://trail-bucket/archive", &options).await;
        assert!(gcs.unwrap().bucket().is_none());
        for url in [
            "not a url",
            "s3://trail-bucket/archive?x=1",
            "https://account.blob.core.windows.net/trail?x=1",
            "az://trail/archive",
        ] {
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
