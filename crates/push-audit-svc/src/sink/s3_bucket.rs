//! Signed S3 requests that `object_store` cannot send: the bucket's Object Lock settings, the
//! retention of a version and its extension, deleting a version, and the list of versions and
//! delete markers.
//! They are signed with the store's own credentials, never follow a redirect, and never show
//! a URL or a credential in an error. Keys are named as `object_store` names them.

use std::time::{Duration, SystemTime};

use base64::Engine;
use chrono::{DateTime, SecondsFormat, Utc};
use md5::{Digest, Md5};

use object_store::aws::AwsCredentialProvider;
use object_store::path::Path;
use reqwest::redirect::Policy;
use reqwest::{Method, StatusCode};
use url::Url;

use super::SinkError;
use super::bucket::{
    Extension, LockConfiguration, ObjectVersion, Retention, VersionDelete, VersionedBucket,
};
use super::s3_signing::{Unsigned, signed_headers, wire_url};
use super::s3_xml::{self, VersionsPage};

/// How long one request may take.
const TIMEOUT: Duration = Duration::from_secs(30);

/// An S3 bucket, reached with signed requests.
pub struct S3Bucket {
    /// The bucket's URL: `https://s3.region.amazonaws.com/bucket` or a virtual host.
    base: Url,
    /// The store's prefix in the bucket, without slashes at its ends.
    prefix: String,
    region: String,
    credentials: AwsCredentialProvider,
    client: reqwest::Client,
}

impl std::fmt::Debug for S3Bucket {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("S3Bucket")
    }
}

/// The status and text of an answer.
struct Answer {
    status: StatusCode,
    body: String,
}

impl S3Bucket {
    /// The bucket at `base`, for the store under `prefix`, the path of the store's URL. The
    /// prefix is parsed as push-blob parses it, so its escapes stay part of the key.
    pub fn new(
        base: Url,
        prefix: &str,
        region: String,
        credentials: AwsCredentialProvider,
    ) -> Result<S3Bucket, SinkError> {
        let prefix = Path::parse(prefix.trim_matches('/'))
            .map_err(|_| SinkError::Open("the archive's prefix is not valid".into()))?;
        let client = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .redirect(Policy::none())
            .build()
            .map_err(failed)?;
        Ok(S3Bucket {
            base,
            prefix: prefix.to_string(),
            region,
            credentials,
            client,
        })
    }

    /// The full key of `name`, as `object_store` writes it under the store's prefix: the
    /// prefix as parsed, then the name as the store names it. A trailing `/` of a prefix stays.
    fn key(&self, name: &str) -> String {
        let relative = Path::from(name);
        let mut key = match self.prefix.is_empty() {
            true => relative.to_string(),
            false => format!("{}/{relative}", self.prefix),
        };
        if name.ends_with('/') {
            key.push('/');
        }
        key
    }

    /// The name in the store of a full key. `None` for a key outside the store's prefix.
    fn name_of(&self, key: &str) -> Option<String> {
        match self.prefix.is_empty() {
            true => Some(key.to_string()),
            false => key
                .strip_prefix(&self.prefix)
                .and_then(|rest| rest.strip_prefix('/'))
                .map(str::to_string),
        }
    }

    fn url(&self, name: Option<&str>, query: &[(&str, &str)]) -> String {
        let key = name.map(|name| self.key(name));
        wire_url(&self.base, key.as_deref(), query)
    }

    async fn send(&self, method: Method, url: String) -> Result<Answer, SinkError> {
        self.send_with(Unsigned::bare(method.as_str(), &url)).await
    }

    async fn send_with(&self, unsigned: Unsigned<'_>) -> Result<Answer, SinkError> {
        let credential = self.credentials.get_credential().await?;
        let now = SystemTime::now();
        let headers = signed_headers(&unsigned, &credential, &self.region, now)?;
        let method = Method::from_bytes(unsigned.method.as_bytes()).map_err(|_| bad_method())?;
        let request = self.client.request(method, unsigned.url).headers(headers);
        let request = request.body(unsigned.body.to_vec());
        let response = request.send().await.map_err(failed)?;
        let status = response.status();
        let body = response.text().await.map_err(failed)?;
        Ok(Answer { status, body })
    }

    async fn page(
        &self,
        prefix: &str,
        after: Option<&(String, String)>,
    ) -> Result<VersionsPage, SinkError> {
        let mut query = vec![("versions", ""), ("prefix", prefix)];
        if let Some((key, version)) = after {
            query.push(("key-marker", key));
            query.push(("version-id-marker", version));
        }
        let answer = self.send(Method::GET, self.url(None, &query)).await?;
        match answer.status {
            StatusCode::OK => s3_xml::versions_page(&answer.body),
            _ => Err(unexpected(&answer)),
        }
    }
}

#[async_trait::async_trait]
impl VersionedBucket for S3Bucket {
    async fn versions(&self, prefix: &str) -> Result<Vec<ObjectVersion>, SinkError> {
        let prefix = self.key(prefix);
        let mut found = Vec::new();
        let mut after: Option<(String, String)> = None;
        loop {
            let page = self.page(&prefix, after.as_ref()).await?;
            found.extend(page.versions.into_iter().filter_map(|version| {
                let name = self.name_of(&version.name)?;
                Some(ObjectVersion { name, ..version })
            }));
            match page.next {
                Some(next) if after.as_ref() == Some(&next) => return Err(unexpected_page()),
                Some(next) => after = Some(next),
                None => return Ok(found),
            }
        }
    }

    async fn lock_configuration(&self) -> Result<Option<LockConfiguration>, SinkError> {
        let answer = self
            .send(Method::GET, self.url(None, &[("object-lock", "")]))
            .await?;
        match (answer.status, code(&answer).as_deref()) {
            (StatusCode::OK, _) => s3_xml::lock_configuration(&answer.body).map(Some),
            (StatusCode::NOT_FOUND, Some("ObjectLockConfigurationNotFoundError")) => Ok(None),
            _ => Err(unexpected(&answer)),
        }
    }

    async fn retention(&self, name: &str, version: &str) -> Result<Option<Retention>, SinkError> {
        let query = [("retention", ""), ("versionId", version)];
        let answer = self.send(Method::GET, self.url(Some(name), &query)).await?;
        match (answer.status, code(&answer).as_deref()) {
            (StatusCode::OK, _) => s3_xml::retention(&answer.body).map(Some),
            (
                StatusCode::NOT_FOUND,
                Some("NoSuchObjectLockConfiguration" | "ObjectLockConfigurationNotFoundError"),
            ) => Ok(None),
            _ => Err(unexpected(&answer)),
        }
    }

    async fn delete_version(&self, name: &str, version: &str) -> Result<VersionDelete, SinkError> {
        let url = self.url(Some(name), &[("versionId", version)]);
        let answer = self.send(Method::DELETE, url).await?;
        match answer.status {
            StatusCode::OK | StatusCode::NO_CONTENT => Ok(VersionDelete::Deleted),
            StatusCode::FORBIDDEN => Ok(VersionDelete::Refused),
            StatusCode::BAD_REQUEST if s3_xml::says_locked(&answer.body) => {
                Ok(VersionDelete::Refused)
            }
            _ => Err(unexpected(&answer)),
        }
    }

    async fn extend_retention(
        &self,
        name: &str,
        version: &str,
        until: DateTime<Utc>,
    ) -> Result<Extension, SinkError> {
        let url = self.url(Some(name), &[("retention", ""), ("versionId", version)]);
        let body = retention_body(until);
        let md5 = base64::engine::general_purpose::STANDARD.encode(Md5::digest(&body));
        let headers = [("content-md5", md5)];
        let unsigned = Unsigned {
            method: "PUT",
            url: &url,
            headers: &headers,
            body: body.as_bytes(),
        };
        let answer = self.send_with(unsigned).await?;
        match answer.status {
            StatusCode::OK | StatusCode::NO_CONTENT => Ok(Extension::Extended),
            StatusCode::FORBIDDEN => Ok(Extension::Refused),
            StatusCode::BAD_REQUEST if s3_xml::says_locked(&answer.body) => Ok(Extension::Refused),
            _ => Err(unexpected(&answer)),
        }
    }
}

fn code(answer: &Answer) -> Option<String> {
    s3_xml::error_code(&answer.body)
}

fn unexpected(answer: &Answer) -> SinkError {
    let code = code(answer).unwrap_or_else(|| "no error code".into());
    SinkError::Request(format!("HTTP {}: {code}", answer.status.as_u16()))
}

fn bad_method() -> SinkError {
    SinkError::Request("the request has no valid method".into())
}

/// The body of a retention in compliance mode until `until`.
fn retention_body(until: DateTime<Utc>) -> String {
    format!(
        "<Retention xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Mode>COMPLIANCE</Mode>\
         <RetainUntilDate>{}</RetainUntilDate></Retention>",
        until.to_rfc3339_opts(SecondsFormat::Millis, true)
    )
}

fn unexpected_page() -> SinkError {
    SinkError::Request("the list of versions repeats a page".into())
}

fn failed(error: reqwest::Error) -> SinkError {
    SinkError::Request(error.without_url().to_string())
}

#[cfg(test)]
mod tests;
