//! Downloading an attachment's bytes (docs/attachments.md): into memory, or into a file in
//! a directory the app names. Either way the bytes are counted and hashed as they come and
//! checked against the SHA-256 of the message's attachment and the response's
//! `Content-Digest` ([`crate::integrity`]); a file that fails is deleted, so a tampered
//! download never reaches the app.

use std::path::{Path, PathBuf};

use tokio::io::AsyncWriteExt;

use crate::SdkError;
use crate::attachments::{AttachmentApi, Failure};

/// What a download fetches, and what lets it in. No `Debug`: each holds a credential.
#[derive(Clone)]
pub(crate) struct Source {
    pub url: String,
    pub credential: Credential,
}

/// What a download sends beside its URL.
#[derive(Clone)]
pub(crate) enum Credential {
    AccessToken(String),
    /// The signature of a link whose URL is without it.
    Signature(String),
    /// Nothing: the URL is a whole link.
    InUrl,
}

impl Source {
    pub fn link(url: String) -> Self {
        Self {
            url,
            credential: Credential::InUrl,
        }
    }

    /// `request` with the credential.
    pub fn authorize(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.credential {
            Credential::AccessToken(token) => request.bearer_auth(token),
            Credential::Signature(signature) => {
                request.header(push_proto::SIGNATURE_HEADER, signature)
            }
            Credential::InUrl => request,
        }
    }
}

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

/// Fetches `source` into `sink` and checks it.
async fn stream<S: Sink>(
    api: &AttachmentApi,
    source: &Source,
    known: &Known,
    sink: &mut S,
) -> Result<(), Fetch> {
    let mut transfer = api
        .download(source, known.size)
        .await
        .map_err(Fetch::Refused)?;
    while let Some(chunk) = transfer.next().await.map_err(Fetch::Refused)? {
        sink.put(&chunk).await.map_err(|error| storage(&error))?;
    }
    transfer
        .finish(known.sha256.as_deref())
        .map_err(Fetch::Failed)
}

/// The bytes of `source`, checked.
pub(crate) async fn fetch_bytes(
    api: AttachmentApi,
    source: Source,
    known: Known,
) -> Result<Vec<u8>, Fetch> {
    let mut bytes = Vec::new();
    stream(&api, &source, &known, &mut bytes).await?;
    Ok(bytes)
}

/// Where a download is written: a directory and the name to try first.
#[derive(Debug, Clone)]
pub(crate) struct Destination {
    pub directory: PathBuf,
    pub name: String,
}

/// The longest file name the common file systems take, in bytes.
const NAME_MAX: usize = 255;

/// `name`, or `stem (n).ext` for a number: the stem is cut so the whole name still fits.
fn numbered(name: &str, number: u32) -> String {
    if number == 0 {
        return name.to_owned();
    }
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension)) => (stem, format!(".{extension}")),
        None => (name, String::new()),
    };
    let suffix = format!(" ({number}){extension}");
    let room = NAME_MAX.saturating_sub(suffix.len()).min(stem.len());
    let end = (0..=room)
        .rev()
        .find(|&at| stem.is_char_boundary(at))
        .unwrap_or(0);
    format!("{}{suffix}", &stem[..end])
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

/// A new hidden file in the directory for the bytes to arrive in: a name nobody else uses,
/// never one that belongs to another program.
async fn open_part(directory: &Path) -> Result<(tokio::fs::File, PathBuf), Fetch> {
    for _ in 0..100 {
        let path = directory.join(format!(".{}.part", uuid::Uuid::now_v7().simple()));
        let created = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .await;
        match created {
            Ok(file) => return Ok((file, path)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(storage(&error)),
        }
    }
    Err(Fetch::Failed(SdkError::Storage(
        "no free temporary name in the directory".to_owned(),
    )))
}

/// Writes the download to a temporary file, then moves it over the reserved `path`.
async fn write_part(
    api: &AttachmentApi,
    (source, known): (&Source, &Known),
    path: &Path,
) -> Result<(), Fetch> {
    let directory = path.parent().unwrap_or_else(|| Path::new("."));
    let (mut file, part) = open_part(directory).await?;
    let written = stream(api, source, known, &mut file).await;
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
/// Saves `source` in the destination's directory under a name that is free, and returns the
/// path. Nothing is left behind when the download fails or does not pass its checks.
pub(crate) async fn fetch_file(
    api: AttachmentApi,
    source: Source,
    known: Known,
    destination: Destination,
) -> Result<PathBuf, Fetch> {
    let path = reserve(&destination).await?;
    match write_part(&api, (&source, &known), &path).await {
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

    use std::convert::Infallible;
    use std::time::Duration;

    use axum::Router;
    use axum::body::{Body, Bytes};
    use axum::routing::get;
    use sha2::{Digest, Sha256};

    async fn serve(router: Router) -> (AttachmentApi, String) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let api = AttachmentApi::new(&format!("ws://{address}/v1/socket"), None).unwrap();
        (api, format!("http://{address}"))
    }

    /// `count` pieces `gap` apart, then the end of the body, or no end at all.
    fn ticking(count: usize, gap: Duration, stalls: bool) -> Body {
        let pieces = futures_util::stream::unfold(0, move |sent| async move {
            if sent < count {
                tokio::time::sleep(gap).await;
                return Some((Ok::<_, Infallible>(Bytes::from("ab")), sent + 1));
            }
            if stalls {
                std::future::pending::<()>().await;
            }
            None
        });
        Body::from_stream(pieces)
    }

    fn scratch() -> PathBuf {
        let directory = std::env::temp_dir().join(format!("push-sdk-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir(&directory).unwrap();
        directory
    }

    fn hello() -> Known {
        Known {
            size: Some(5),
            sha256: Some(Sha256::digest(b"hello").to_vec()),
        }
    }

    #[tokio::test]
    async fn a_save_never_touches_a_part_file_that_belongs_to_another_program() {
        let (api, origin) = serve(Router::new().route("/ok", get(|| async { "hello" }))).await;
        let directory = scratch();
        std::fs::write(directory.join("report.pdf.part"), "keep").unwrap();
        let destination = Destination {
            directory: directory.clone(),
            name: "report.pdf".to_owned(),
        };
        let source = Source::link(format!("{origin}/ok"));
        let saved = fetch_file(api, source, hello(), destination).await.unwrap();
        assert_eq!(std::fs::read(&saved).unwrap(), b"hello");
        assert_eq!(
            std::fs::read(directory.join("report.pdf.part")).unwrap(),
            b"keep"
        );
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 2);
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[tokio::test]
    async fn the_longest_names_can_be_saved_twice() {
        let (api, origin) = serve(Router::new().route("/ok", get(|| async { "hello" }))).await;
        let directory = scratch();
        let name = format!("{}.pdf", "x".repeat(251));
        assert_eq!(name.len(), NAME_MAX);
        let numbered_name = numbered(&name, 12);
        assert!(numbered_name.len() <= NAME_MAX && numbered_name.ends_with(" (12).pdf"));
        let multibyte = numbered(&format!("{}.txt", "é".repeat(127)), 3);
        assert!(multibyte.len() <= NAME_MAX && multibyte.ends_with(" (3).txt"));
        let destination = Destination {
            directory: directory.clone(),
            name,
        };
        for _ in 0..2 {
            let source = Source::link(format!("{origin}/ok"));
            let saved = fetch_file(api.clone(), source, hello(), destination.clone()).await;
            assert_eq!(std::fs::read(saved.unwrap()).unwrap(), b"hello");
        }
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 2);
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[tokio::test]
    async fn a_stalled_body_fails_and_a_slow_one_that_keeps_coming_succeeds() {
        let router = Router::new()
            .route("/stall", get(|| async { ticking(1, Duration::ZERO, true) }))
            .route(
                "/slow",
                get(|| async { ticking(5, Duration::from_millis(150), false) }),
            );
        let (api, origin) = serve(router).await;
        let api = api.with_idle(Duration::from_millis(400));

        let mut stalled = api
            .download(&Source::link(format!("{origin}/stall")), None)
            .await
            .unwrap();
        assert_eq!(stalled.next().await.unwrap().unwrap(), b"ab");
        let error = stalled.next().await.unwrap_err();
        assert_eq!(error.status(), None);
        assert!(error.into_error().is_retryable());

        // Slower overall than the idle limit, but never silent for that long.
        let started = tokio::time::Instant::now();
        let source = Source::link(format!("{origin}/slow"));
        let bytes = fetch_bytes(api, source, Known::default()).await.unwrap();
        assert_eq!(bytes, b"ababababab");
        assert!(started.elapsed() > Duration::from_millis(400));
    }

    #[tokio::test]
    async fn an_error_body_that_stalls_still_gives_the_status() {
        let router = Router::new().route(
            "/refused",
            get(|| async {
                (
                    axum::http::StatusCode::FORBIDDEN,
                    ticking(0, Duration::ZERO, true),
                )
            }),
        );
        let (api, origin) = serve(router).await;
        let api = api.with_idle(Duration::from_millis(300));
        let source = Source::link(format!("{origin}/refused"));
        let download = api.download(&source, None);
        let outcome = tokio::time::timeout(Duration::from_secs(5), download).await;
        let failure = outcome.expect("the error body is bounded").err().unwrap();
        assert_eq!(failure.status(), Some(403));
    }
}
