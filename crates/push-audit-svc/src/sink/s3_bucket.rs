//! Signed S3 requests that `object_store` cannot send: the bucket's Object Lock settings, the
//! retention of a version, deleting a version, and the list of versions and delete markers.
//! They are signed with the store's own credentials and never show a URL in an error.

use std::time::{Duration, SystemTime};

use aws_credential_types::Credentials;
use aws_sigv4::http_request::{
    PayloadChecksumKind, PercentEncodingMode, SignableBody, SignableRequest, SigningSettings,
    UriPathNormalizationMode, sign,
};
use aws_sigv4::sign::v4;
use object_store::aws::{AwsCredential, AwsCredentialProvider};
use reqwest::{Method, StatusCode};
use url::Url;

use super::SinkError;
use super::bucket::{LockConfiguration, ObjectVersion, Retention, VersionDelete, VersionedBucket};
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
    /// The bucket at `base`, for the store under `prefix`.
    pub fn new(
        base: Url,
        prefix: &str,
        region: String,
        credentials: AwsCredentialProvider,
    ) -> Result<S3Bucket, SinkError> {
        let client = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .build()
            .map_err(failed)?;
        Ok(S3Bucket {
            base,
            prefix: prefix.trim_matches('/').to_string(),
            region,
            credentials,
            client,
        })
    }

    fn key(&self, name: &str) -> String {
        match self.prefix.is_empty() {
            true => name.to_string(),
            false => format!("{}/{name}", self.prefix),
        }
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

    fn url(&self, name: Option<&str>, query: &[(&str, &str)]) -> Url {
        let mut url = self.base.clone();
        if let (Some(name), Ok(mut segments)) = (name, url.path_segments_mut()) {
            segments.pop_if_empty().extend(self.key(name).split('/'));
        }
        url.query_pairs_mut().extend_pairs(query);
        url
    }

    async fn send(&self, method: Method, url: Url) -> Result<Answer, SinkError> {
        let credential = self.credentials.get_credential().await?;
        let headers = signed_headers(method.as_str(), url.as_str(), &credential, &self.region)?;
        let mut request = self.client.request(method, url);
        for (name, value) in headers {
            request = request.header(name, value);
        }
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
}

/// The headers that sign a request without a body, at the current time.
fn signed_headers(
    method: &str,
    url: &str,
    credential: &AwsCredential,
    region: &str,
) -> Result<Vec<(String, String)>, SinkError> {
    let identity = Credentials::new(
        &credential.key_id,
        &credential.secret_key,
        credential.token.clone(),
        None,
        "push-audit",
    )
    .into();
    let mut settings = SigningSettings::default();
    settings.payload_checksum_kind = PayloadChecksumKind::XAmzSha256;
    settings.percent_encoding_mode = PercentEncodingMode::Single;
    settings.uri_path_normalization_mode = UriPathNormalizationMode::Disabled;
    let params = v4::SigningParams::builder()
        .identity(&identity)
        .region(region)
        .name("s3")
        .time(SystemTime::now())
        .settings(settings)
        .build()
        .map_err(|_| unsigned())?
        .into();
    let headers = std::iter::empty();
    let signable = SignableRequest::new(method, url, headers, SignableBody::Bytes(&[]))
        .map_err(|_| unsigned())?;
    let (instructions, _) = sign(signable, &params)
        .map_err(|_| unsigned())?
        .into_parts();
    let signed = instructions.headers();
    Ok(signed
        .map(|(name, value)| (name.into(), value.into()))
        .collect())
}

fn code(answer: &Answer) -> Option<String> {
    s3_xml::error_code(&answer.body)
}

fn unexpected(answer: &Answer) -> SinkError {
    let code = code(answer).unwrap_or_else(|| "no error code".into());
    SinkError::Request(format!("HTTP {}: {code}", answer.status.as_u16()))
}

fn unexpected_page() -> SinkError {
    SinkError::Request("the list of versions repeats a page".into())
}

fn unsigned() -> SinkError {
    SinkError::Request("the request cannot be signed".into())
}

fn failed(error: reqwest::Error) -> SinkError {
    SinkError::Request(error.without_url().to_string())
}

#[cfg(test)]
mod tests;
