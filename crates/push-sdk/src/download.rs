//! Downloading an attachment's bytes (docs/attachments.md): into memory, or into a file in
//! a directory the app names. Either way the bytes are counted and hashed as they come and
//! checked against the SHA-256 of the message's attachment and the response's
//! `Content-Digest` ([`crate::integrity`]); a file that fails is deleted, so a tampered
//! download never reaches the app.

use std::path::{Path, PathBuf};

use tokio::io::AsyncWriteExt;

use crate::SdkError;
use crate::attachments::{AttachmentApi, Failure};

/// What a download is checked against: the attachment as the message carries it, when held.
#[derive(Debug, Clone, Default)]
pub(crate) struct Known {
    pub size: Option<u64>,
    pub sha256: Option<Vec<u8>>,
}

/// Why a download stopped: the server refused it, or what came did not pass.
#[derive(Debug)]
pub(crate) enum Fetch {
    Refused(Failure),
    Failed(SdkError),
}

/// Where downloaded bytes go.
pub(crate) trait Sink {
    async fn put(&mut self, chunk: &[u8]) -> std::io::Result<()>;
}

impl Sink for Vec<u8> {
    async fn put(&mut self, chunk: &[u8]) -> std::io::Result<()> {
        self.extend_from_slice(chunk);
        Ok(())
    }
}

impl Sink for tokio::fs::File {
    async fn put(&mut self, chunk: &[u8]) -> std::io::Result<()> {
        self.write_all(chunk).await
    }
}

fn storage(error: &std::io::Error) -> Fetch {
    Fetch::Failed(SdkError::Storage(format!(
        "the file could not be written: {}",
        error.kind()
    )))
}

/// Fetches `url` into `sink` and checks it.
async fn stream<S: Sink>(
    api: &AttachmentApi,
    url: &str,
    known: &Known,
    sink: &mut S,
) -> Result<(), Fetch> {
    let mut transfer = api
        .download(url, known.size)
        .await
        .map_err(Fetch::Refused)?;
    while let Some(chunk) = transfer.next().await.map_err(Fetch::Refused)? {
        sink.put(&chunk).await.map_err(|error| storage(&error))?;
    }
    transfer
        .finish(known.sha256.as_deref())
        .map_err(Fetch::Failed)
}

/// The bytes of `url`, checked.
pub(crate) async fn fetch_bytes(
    api: AttachmentApi,
    url: String,
    known: Known,
) -> Result<Vec<u8>, Fetch> {
    let mut bytes = Vec::new();
    stream(&api, &url, &known, &mut bytes).await?;
    Ok(bytes)
}

/// Where a download is written: a directory and the name to try first.
#[derive(Debug, Clone)]
pub(crate) struct Destination {
    pub directory: PathBuf,
    pub name: String,
}

/// `name`, or `stem (n).ext` for the first `n` that is free.
fn numbered(name: &str, number: u32) -> String {
    if number == 0 {
        return name.to_owned();
    }
    match name.rsplit_once('.') {
        Some((stem, extension)) => format!("{stem} ({number}).{extension}"),
        None => format!("{name} ({number})"),
    }
}

/// Reserves a name in the directory for the file: an empty file nobody else holds.
async fn reserve(destination: &Destination) -> Result<PathBuf, Fetch> {
    for number in 0..1000 {
        let path = destination
            .directory
            .join(numbered(&destination.name, number));
        let created = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .await;
        match created {
            Ok(_) => return Ok(path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(storage(&error)),
        }
    }
    Err(Fetch::Failed(SdkError::Storage(
        "no free file name in the directory".to_owned(),
    )))
}

/// Writes the download to `<path>.part`, then moves it over the reserved `path`.
async fn write_part(
    api: &AttachmentApi,
    (url, known): (&str, &Known),
    path: &Path,
) -> Result<(), Fetch> {
    let mut part = path.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    let mut file = tokio::fs::File::create(&part)
        .await
        .map_err(|error| storage(&error))?;
    let written = stream(api, url, known, &mut file).await;
    let finished = match written {
        Ok(()) => file.flush().await.map_err(|error| storage(&error)),
        Err(fetch) => Err(fetch),
    };
    drop(file);
    let moved = match finished {
        Ok(()) => tokio::fs::rename(&part, path)
            .await
            .map_err(|error| storage(&error)),
        Err(fetch) => Err(fetch),
    };
    if moved.is_err() {
        let _ = tokio::fs::remove_file(&part).await;
    }
    moved
}

/// Saves `url` in the destination's directory under a name that is free, and returns the
/// path. Nothing is left behind when the download fails or does not pass its checks.
pub(crate) async fn fetch_file(
    api: AttachmentApi,
    url: String,
    known: Known,
    destination: Destination,
) -> Result<PathBuf, Fetch> {
    let path = reserve(&destination).await?;
    match write_part(&api, (&url, &known), &path).await {
        Ok(()) => Ok(path),
        Err(fetch) => {
            let _ = tokio::fs::remove_file(&path).await;
            Err(fetch)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_taken_name_gets_a_number_before_its_extension() {
        assert_eq!(numbered("report.pdf", 0), "report.pdf");
        assert_eq!(numbered("report.pdf", 2), "report (2).pdf");
        assert_eq!(numbered("archive.tar.gz", 1), "archive.tar (1).gz");
        assert_eq!(numbered("noextension", 3), "noextension (3)");
    }

    #[tokio::test]
    async fn names_are_reserved_one_by_one_and_never_overwritten() {
        let directory = std::env::temp_dir().join(format!("push-sdk-{}", uuid::Uuid::now_v7()));
        tokio::fs::create_dir(&directory).await.unwrap();
        let destination = Destination {
            directory: directory.clone(),
            name: "a.txt".to_owned(),
        };
        let first = reserve(&destination).await.unwrap();
        let second = reserve(&destination).await.unwrap();
        assert_eq!(first.file_name().unwrap(), "a.txt");
        assert_eq!(second.file_name().unwrap(), "a (1).txt");
        let missing = Destination {
            directory: directory.join("missing"),
            name: "a.txt".to_owned(),
        };
        assert!(matches!(reserve(&missing).await, Err(Fetch::Failed(_))));
        tokio::fs::remove_dir_all(&directory).await.unwrap();
    }
}
