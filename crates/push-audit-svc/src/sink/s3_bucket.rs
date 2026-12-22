//! Signed S3 requests that `object_store` cannot send: the bucket's Object Lock settings, the
//! retention of a version and its extension, the probe's changes, deleting a version, and the
//! list of versions and delete markers.
//! They are signed with the store's own credentials, never follow a redirect, and never show
//! a URL or a credential in an error. Keys are named as `object_store` names them.

use std::time::SystemTime;

use base64::Engine;
use chrono::{DateTime, SecondsFormat, Utc};
use md5::{Digest, Md5};

use object_store::aws::AwsCredentialProvider;
use reqwest::{Method, StatusCode};
use url::Url;

use super::SinkError;
use super::bucket::{
    Change, Extension, LockSettings, ObjectVersion, Provider, Retention, VersionDelete,
    VersionedBucket,
};
use super::keys::Prefix;
use super::rest::{self, Answer};
use super::s3_signing::{Unsigned, signed_headers, wire_url};
use super::s3_xml::{self, VersionsPage};

/// An S3 bucket, reached with signed requests.
pub struct S3Bucket {
    /// The bucket's URL: `https://s3.region.amazonaws.com/bucket` or a virtual host.
    base: Url,
    prefix: Prefix,
    region: String,
    credentials: AwsCredentialProvider,
    client: reqwest::Client,
}

impl std::fmt::Debug for S3Bucket {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("S3Bucket")
    }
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
        let prefix = Prefix::parse(prefix)?;
        let client = rest::client()?;
        Ok(S3Bucket {
            base,
            prefix,
            region,
            credentials,
            client,
        })
    }

    fn url(&self, name: Option<&str>, query: &[(&str, &str)]) -> String {
        let key = name.map(|name| self.prefix.key(name));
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
        rest::send(request.body(unsigned.body.to_vec())).await
    }

    /// Sends a signed request with `body` and its Content-MD5, as S3 Object Lock requires.
    async fn send_body(&self, method: &str, url: &str, body: &[u8]) -> Result<Answer, SinkError> {
        let md5 = base64::engine::general_purpose::STANDARD.encode(Md5::digest(body));
        let headers = [("content-md5", md5)];
        let unsigned = Unsigned {
            method,
            url,
            headers: &headers,
            body,
        };
        self.send_with(unsigned).await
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
    fn provider(&self) -> Provider {
        Provider::S3
    }

    async fn versions(&self, prefix: &str) -> Result<Vec<ObjectVersion>, SinkError> {
        let prefix = self.prefix.key(prefix);
        let mut found = Vec::new();
        let mut after: Option<(String, String)> = None;
        loop {
            let page = self.page(&prefix, after.as_ref()).await?;
            found.extend(page.versions.into_iter().filter_map(|version| {
                let name = self.prefix.name_of(&version.name)?;
                Some(ObjectVersion { name, ..version })
            }));
            match page.next {
                Some(next) if after.as_ref() == Some(&next) => return Err(unexpected_page()),
                Some(next) => after = Some(next),
                None => return Ok(found),
            }
        }
    }

    async fn lock_settings(&self) -> Result<LockSettings, SinkError> {
        let answer = self
            .send(Method::GET, self.url(None, &[("object-lock", "")]))
            .await?;
        let configuration = match (answer.status, code(&answer).as_deref()) {
            (StatusCode::OK, _) => Some(s3_xml::lock_configuration(&answer.body)?),
            (StatusCode::NOT_FOUND, Some("ObjectLockConfigurationNotFoundError")) => None,
            _ => return Err(unexpected(&answer)),
        };
        Ok(LockSettings::ObjectLock(configuration))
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

    /// A delete without a version id only adds a delete marker; S3 never refuses it.
    async fn delete_current(&self, name: &str) -> Result<Change, SinkError> {
        let answer = self.send(Method::DELETE, self.url(Some(name), &[])).await?;
        match answer.status {
            StatusCode::OK | StatusCode::NO_CONTENT => Ok(Change::Done(None)),
            _ => Err(unexpected(&answer)),
        }
    }

    /// A write adds a new version; S3 never refuses it for a lock.
    async fn replace(&self, name: &str, bytes: Vec<u8>) -> Result<Change, SinkError> {
        let url = self.url(Some(name), &[]);
        let answer = self.send_body("PUT", &url, &bytes).await?;
        match answer.status {
            StatusCode::OK => Ok(Change::Done(
                answer.header("x-amz-version-id").map(str::to_string),
            )),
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
        let answer = self.send_body("PUT", &url, body.as_bytes()).await?;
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
    rest::unexpected(answer, code(answer))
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

#[cfg(test)]
mod tests;
