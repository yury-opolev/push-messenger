//! Opening a store from its URL, with the providers that attachments use.

use push_blob::config::BlobConfig;

use super::{SinkError, TrailStore};

/// Opens the store at `url`: `file:///path`, `s3://bucket/prefix`, `gs://bucket/prefix` or
/// `https://account.blob.core.windows.net/container/prefix`. The error never shows the URL.
pub async fn open(url: &str) -> Result<TrailStore, SinkError> {
    let refused = || SinkError::Open("the URL or its provider settings are not valid".into());
    let store = BlobConfig::from_url(url, "")
        .map_err(|_| refused())?
        .build()
        .await
        .map_err(|_| refused())?;
    Ok(TrailStore::new(store.object_store()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_directory_url_opens_a_store_of_files() {
        let directory = tempfile::tempdir().unwrap();
        let url = url::Url::from_directory_path(directory.path()).unwrap();

        let store = open(url.as_str()).await.unwrap();
        store
            .create("manifests/0/day.json", b"{}".to_vec())
            .await
            .unwrap();

        assert!(directory.path().join("manifests/0/day.json").exists());
    }

    #[tokio::test]
    async fn a_url_with_credentials_is_refused_without_showing_them() {
        let refused = open("s3://user:secret@bucket/trail").await.unwrap_err();

        assert!(!refused.to_string().contains("secret"), "{refused}");
    }
}
