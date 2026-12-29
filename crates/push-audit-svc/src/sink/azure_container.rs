//! Azure requests that `object_store` cannot send to a container with version-level
//! immutability: the container's setting, the immutability policy of a blob version and its
//! extension, the probe's changes, deleting a version, and the list of blob versions.
//! They carry the store's own Entra ID token, never follow a redirect, and never show a URL
//! or a credential in an error. Names are written as `object_store` writes them.

use chrono::{DateTime, Utc};
use object_store::azure::{AzureCredential, AzureCredentialProvider};
use reqwest::header::{AUTHORIZATION, CONTENT_LENGTH};
use reqwest::{Method, StatusCode};
use url::Url;

use super::SinkError;
use super::azure_xml;
use super::bucket::{
    self, Change, Extension, LockSettings, ObjectVersion, Page, Provider, Retention, VersionDelete,
    VersionedBucket,
};
use super::keys::Prefix;
use super::rest::{self, Answer};
use super::s3_signing::wire_url;
use super::s3_xml;

/// The version of the Blob service API: the first with version-level immutability is
/// 2020-10-02.
pub(super) const API_VERSION: &str = "2023-11-03";

/// The error code of a change that an immutability policy refuses.
const IMMUTABLE: &str = "BlobImmutableDueToPolicy";

/// The header that says whether the container supports version-level immutability.
const VERSION_LEVEL: &str = "x-ms-immutable-storage-with-versioning-enabled";

/// An Azure container, reached with the store's Entra ID token.
pub struct AzureContainer {
    /// The container's URL: `https://account.blob.core.windows.net/container`.
    base: Url,
    prefix: Prefix,
    credentials: AzureCredentialProvider,
    client: reqwest::Client,
}

impl std::fmt::Debug for AzureContainer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("AzureContainer")
    }
}

/// One request to the container.
pub(super) struct Request<'request> {
    pub(super) method: Method,
    pub(super) name: Option<&'request str>,
    pub(super) query: &'request [(&'request str, &'request str)],
    pub(super) headers: &'request [(&'static str, String)],
    pub(super) body: Vec<u8>,
}

impl<'request> Request<'request> {
    pub(super) fn new(method: Method, name: Option<&'request str>) -> Request<'request> {
        Request {
            method,
            name,
            query: &[],
            headers: &[],
            body: Vec::new(),
        }
    }
}

impl AzureContainer {
    /// The container at `base`, for the store under `prefix`, the rest of the store's path.
    pub fn new(
        base: Url,
        prefix: &str,
        credentials: AzureCredentialProvider,
    ) -> Result<AzureContainer, SinkError> {
        Ok(AzureContainer {
            base,
            prefix: Prefix::parse(prefix)?,
            credentials,
            client: rest::client()?,
        })
    }

    pub(super) async fn send(&self, request: Request<'_>) -> Result<Answer, SinkError> {
        let key = request.name.map(|name| self.prefix.key(name));
        let url = wire_url(&self.base, key.as_deref(), request.query);
        let token = self.credentials.get_credential().await?;
        let AzureCredential::BearerToken(token) = token.as_ref() else {
            return Err(SinkError::Request(
                "the archive's Azure credential is not an Entra ID token".into(),
            ));
        };
        let writes = request.method == Method::PUT;
        let mut built = self
            .client
            .request(request.method, url)
            .header(AUTHORIZATION, rest::bearer(token)?)
            .header("x-ms-version", API_VERSION)
            .header("x-ms-date", http_date(Utc::now()));
        for (name, value) in request.headers {
            built = built.header(*name, value);
        }
        if writes {
            // The client leaves the length out when there is no body, and Azure answers 411.
            built = built.header(CONTENT_LENGTH, request.body.len());
        }
        rest::send(built.body(request.body)).await
    }

    async fn page(&self, prefix: &str, marker: Option<String>) -> Result<Page, SinkError> {
        let mut query = vec![
            ("restype", "container"),
            ("comp", "list"),
            ("include", "versions"),
            ("prefix", prefix),
        ];
        query.extend(marker.as_deref().map(|marker| ("marker", marker)));
        let request = Request {
            query: &query,
            ..Request::new(Method::GET, None)
        };
        let answer = self.send(request).await?;
        match answer.status {
            StatusCode::OK => azure_xml::blobs_page(&answer.body),
            _ => Err(unexpected(&answer)),
        }
    }
}

#[async_trait::async_trait]
impl VersionedBucket for AzureContainer {
    fn provider(&self) -> Provider {
        Provider::Azure
    }

    /// A name whose versions are all previous ones counts as hidden by a delete marker.
    async fn versions(&self, prefix: &str) -> Result<Vec<ObjectVersion>, SinkError> {
        let key = self.prefix.key(prefix);
        bucket::listed(&self.prefix, |marker| self.page(&key, marker)).await
    }

    async fn lock_settings(&self) -> Result<LockSettings, SinkError> {
        let query = [("restype", "container")];
        let request = Request {
            query: &query,
            ..Request::new(Method::GET, None)
        };
        let answer = self.send(request).await?;
        if answer.status != StatusCode::OK {
            return Err(unexpected(&answer));
        }
        let enabled = answer
            .header(VERSION_LEVEL)
            .map(|value| value.eq_ignore_ascii_case("true"));
        Ok(LockSettings::VersionLevel(enabled))
    }

    async fn retention(&self, name: &str, version: &str) -> Result<Option<Retention>, SinkError> {
        let query = [("versionid", version)];
        let request = Request {
            query: &query,
            ..Request::new(Method::HEAD, Some(name))
        };
        let answer = self.send(request).await?;
        if answer.status != StatusCode::OK {
            return Err(unexpected(&answer));
        }
        immutability(&answer)
    }

    async fn delete_current(&self, name: &str) -> Result<Change, SinkError> {
        let answer = self.send(Request::new(Method::DELETE, Some(name))).await?;
        match answer.status {
            StatusCode::ACCEPTED => Ok(Change::Done(None)),
            _ if refused(&answer) => Ok(Change::Refused),
            _ => Err(unexpected(&answer)),
        }
    }

    async fn replace(&self, name: &str, bytes: Vec<u8>) -> Result<Change, SinkError> {
        let headers = [("x-ms-blob-type", "BlockBlob".to_string())];
        let request = Request {
            headers: &headers,
            body: bytes,
            ..Request::new(Method::PUT, Some(name))
        };
        let answer = self.send(request).await?;
        match answer.status {
            StatusCode::CREATED => Ok(Change::Done(
                answer.header("x-ms-version-id").map(str::to_string),
            )),
            _ if refused(&answer) => Ok(Change::Refused),
            _ => Err(unexpected(&answer)),
        }
    }

    async fn extend_retention(
        &self,
        name: &str,
        version: &str,
        until: DateTime<Utc>,
    ) -> Result<Extension, SinkError> {
        let query = [("comp", "immutabilityPolicies"), ("versionid", version)];
        let headers = [
            ("x-ms-immutability-policy-until-date", http_date(until)),
            ("x-ms-immutability-policy-mode", "Locked".to_string()),
        ];
        let request = Request {
            query: &query,
            headers: &headers,
            ..Request::new(Method::PUT, Some(name))
        };
        let answer = self.send(request).await?;
        match answer.status {
            StatusCode::OK => Ok(Extension::Extended),
            StatusCode::FORBIDDEN | StatusCode::CONFLICT => Ok(Extension::Refused),
            _ => Err(unexpected(&answer)),
        }
    }

    async fn delete_version(&self, name: &str, version: &str) -> Result<VersionDelete, SinkError> {
        let query = [("versionid", version)];
        let request = Request {
            query: &query,
            ..Request::new(Method::DELETE, Some(name))
        };
        let answer = self.send(request).await?;
        match answer.status {
            StatusCode::ACCEPTED => Ok(VersionDelete::Deleted),
            StatusCode::FORBIDDEN => Ok(VersionDelete::Refused),
            _ if refused(&answer) => Ok(VersionDelete::Refused),
            _ => Err(unexpected(&answer)),
        }
    }
}

/// The immutability policy of a blob version, from the headers of its properties. Its mode
/// is `Locked` or `Unlocked`. `None` when the version has no policy.
fn immutability(answer: &Answer) -> Result<Option<Retention>, SinkError> {
    let Some(until) = answer.header("x-ms-immutability-policy-until-date") else {
        return Ok(None);
    };
    let until = DateTime::parse_from_rfc2822(until).map_err(|_| s3_xml::unreadable())?;
    let mode = match answer.header("x-ms-immutability-policy-mode") {
        Some(mode) if mode.eq_ignore_ascii_case("locked") => "Locked",
        Some(mode) if mode.eq_ignore_ascii_case("unlocked") => "Unlocked",
        _ => return Err(s3_xml::unreadable()),
    };
    Ok(Some(Retention {
        mode: mode.into(),
        retain_until: until.with_timezone(&Utc),
    }))
}

/// A date as the headers of Azure write it.
pub(crate) fn http_date(time: DateTime<Utc>) -> String {
    time.format("%a, %d %b %Y %H:%M:%S GMT").to_string()
}

/// The error code of an answer: its header, or the code in its body.
pub(super) fn code(answer: &Answer) -> Option<String> {
    let header = answer.header("x-ms-error-code").map(str::to_string);
    header.or_else(|| s3_xml::error_code(&answer.body))
}

/// Whether the answer is the refusal of an immutability policy.
fn refused(answer: &Answer) -> bool {
    answer.status == StatusCode::CONFLICT && code(answer).as_deref() == Some(IMMUTABLE)
}

pub(super) fn unexpected(answer: &Answer) -> SinkError {
    rest::unexpected(answer, code(answer))
}

#[cfg(test)]
pub(in crate::sink) mod tests;
