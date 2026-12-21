//! The options of S3 stores: a custom endpoint such as MinIO, the region, path-style requests
//! and credential files. Every object written to S3 carries its SHA-256, which a bucket with
//! S3 Object Lock requires.

use std::path::PathBuf;

use object_store::aws::AwsCredentialProvider;
use push_blob::config::{BlobBuilder, BlobConfig, CredentialFiles};

use super::{S3Bucket, SinkError};
use crate::config::StartupError;

pub const S3_ENDPOINT: &str = "PUSH_AUDIT_S3_ENDPOINT";
pub const S3_REGION: &str = "PUSH_AUDIT_S3_REGION";
pub const S3_PATH_STYLE: &str = "PUSH_AUDIT_S3_PATH_STYLE";
pub const S3_ALLOW_HTTP: &str = "PUSH_AUDIT_S3_ALLOW_HTTP";
pub const S3_ACCESS_KEY_FILE: &str = "PUSH_AUDIT_S3_ACCESS_KEY_FILE";
pub const S3_SECRET_KEY_FILE: &str = "PUSH_AUDIT_S3_SECRET_KEY_FILE";
pub const S3_SESSION_TOKEN_FILE: &str = "PUSH_AUDIT_S3_SESSION_TOKEN_FILE";

/// How push-audit reaches its S3 stores. Both stores share them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct S3Options {
    /// An S3-compatible endpoint, such as `https://minio.example:9000`. AWS when unset.
    pub endpoint: Option<String>,
    /// The region. Without it, `AWS_REGION`, `AWS_DEFAULT_REGION` or `us-east-1`.
    pub region: Option<String>,
    /// Virtual-hosted requests instead of path-style ones, for a custom endpoint. The bucket
    /// then becomes the first label of the endpoint's host, which must be a name.
    pub virtual_hosted: bool,
    /// Plain HTTP to a custom endpoint that is not on this host.
    pub allow_http: bool,
    /// Files of the access key, the secret key and the optional session token, for a custom
    /// endpoint.
    pub credentials: Option<(PathBuf, PathBuf, Option<PathBuf>)>,
}

impl S3Options {
    /// Reads the options. A file of the access key needs one of the secret key.
    pub fn from_lookup(lookup: &dyn Fn(&str) -> Option<String>) -> Result<S3Options, StartupError> {
        let value = |name: &str| lookup(name).filter(|value| !value.trim().is_empty());
        let credentials = match (
            value(S3_ACCESS_KEY_FILE),
            value(S3_SECRET_KEY_FILE),
            value(S3_SESSION_TOKEN_FILE),
        ) {
            (None, None, None) => None,
            (Some(access), Some(secret), token) => {
                Some((access.into(), secret.into(), token.map(PathBuf::from)))
            }
            _ => return Err(invalid(S3_ACCESS_KEY_FILE, "needs a secret key file too")),
        };
        Ok(S3Options {
            endpoint: value(S3_ENDPOINT),
            region: value(S3_REGION),
            virtual_hosted: !flag(lookup, S3_PATH_STYLE, true)?,
            allow_http: flag(lookup, S3_ALLOW_HTTP, false)?,
            credentials,
        })
    }

    /// The builder of the S3 store at `url`, `s3://bucket/prefix`. `None` for a URL that is
    /// not of S3, or not valid, or a virtual-hosted endpoint that is an address.
    pub fn builder(&self, url: &url::Url) -> Option<BlobBuilder> {
        let bucket = url.host_str().filter(|bucket| !bucket.is_empty())?;
        if !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return None;
        }
        let config = BlobConfig::S3 {
            bucket: bucket.into(),
            region: self.region(),
        };
        let mut builder = config
            .builder(url.path().trim_matches('/'))
            .with_path_style(!self.virtual_hosted)
            .with_allow_http(self.allow_http)
            .with_sha256_checksums();
        if let Some(endpoint) = &self.endpoint {
            let endpoint = match self.virtual_hosted {
                true => bucket_endpoint(endpoint, bucket)?,
                false => endpoint.clone(),
            };
            builder = builder.with_endpoint(endpoint);
        }
        if let Some((access, secret, token)) = self.credentials.clone() {
            builder = builder.with_credential_files(CredentialFiles {
                access_key: access,
                secret_key: secret,
                session_token: token,
            });
        }
        Some(builder)
    }

    /// The bucket of the S3 store at `url`, for the signed requests that `object_store` cannot
    /// send. `None` when [`S3Options::builder`] has no builder for `url`.
    pub fn bucket(
        &self,
        url: &url::Url,
        credentials: AwsCredentialProvider,
    ) -> Option<Result<S3Bucket, SinkError>> {
        self.builder(url)?;
        let bucket = url.host_str()?;
        let base = match (&self.endpoint, self.virtual_hosted) {
            (Some(endpoint), true) => bucket_endpoint(endpoint, bucket)?,
            (Some(endpoint), false) => format!("{}/{bucket}", endpoint.trim_end_matches('/')),
            (None, _) => format!("https://s3.{}.amazonaws.com/{bucket}", self.region()),
        };
        let base = url::Url::parse(&base).ok()?;
        Some(S3Bucket::new(base, url.path(), self.region(), credentials))
    }

    /// The region: the configured one, then `AWS_REGION`, `AWS_DEFAULT_REGION` or `us-east-1`.
    fn region(&self) -> String {
        self.region
            .clone()
            .or_else(region_of_environment)
            .unwrap_or_else(|| "us-east-1".into())
    }
}

/// The endpoint of `bucket` for virtual-hosted requests: `https://bucket.minio.example` for
/// `https://minio.example`. An endpoint whose host starts with the bucket stays as it is.
fn bucket_endpoint(endpoint: &str, bucket: &str) -> Option<String> {
    let mut url = url::Url::parse(endpoint).ok()?;
    let url::Host::Domain(host) = url.host()? else {
        return None;
    };
    let qualified = format!("{bucket}.");
    if !host.starts_with(&qualified) {
        let host = format!("{qualified}{host}");
        url.set_host(Some(&host)).ok()?;
    }
    Some(url.as_str().trim_end_matches('/').to_string())
}

fn region_of_environment() -> Option<String> {
    std::env::var("AWS_REGION")
        .or_else(|_| std::env::var("AWS_DEFAULT_REGION"))
        .ok()
}

fn flag(
    lookup: &dyn Fn(&str) -> Option<String>,
    name: &'static str,
    default: bool,
) -> Result<bool, StartupError> {
    match lookup(name).as_deref().map(str::trim) {
        None | Some("") => Ok(default),
        Some("1" | "true") => Ok(true),
        Some("0" | "false") => Ok(false),
        Some(_) => Err(invalid(name, "must be true or false")),
    }
}

fn invalid(name: &'static str, reason: &str) -> StartupError {
    StartupError::Invalid {
        name,
        reason: reason.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
        }
    }

    #[test]
    fn the_options_are_read_with_path_style_by_default() {
        let read = S3Options::from_lookup(&lookup(&[
            (S3_ENDPOINT, "http://127.0.0.1:9000"),
            (S3_REGION, "eu-west-1"),
            (S3_ALLOW_HTTP, "true"),
            (S3_ACCESS_KEY_FILE, "/keys/access"),
            (S3_SECRET_KEY_FILE, "/keys/secret"),
        ]))
        .unwrap();

        assert_eq!(read.endpoint.as_deref(), Some("http://127.0.0.1:9000"));
        assert_eq!(read.region.as_deref(), Some("eu-west-1"));
        assert!(!read.virtual_hosted && read.allow_http);
        let (access, secret, token) = read.credentials.unwrap();
        assert_eq!(
            (access, secret),
            ("/keys/access".into(), "/keys/secret".into())
        );
        assert!(token.is_none());
        assert_eq!(
            S3Options::from_lookup(&lookup(&[])).unwrap(),
            S3Options::default()
        );
        let hosted = S3Options::from_lookup(&lookup(&[(S3_PATH_STYLE, "0")])).unwrap();
        assert!(hosted.virtual_hosted);
    }

    #[test]
    fn half_the_credentials_or_a_bad_flag_are_refused() {
        for pairs in [
            &[(S3_ACCESS_KEY_FILE, "/keys/access")][..],
            &[(S3_SESSION_TOKEN_FILE, "/keys/token")][..],
            &[(S3_PATH_STYLE, "maybe")][..],
        ] {
            assert!(matches!(
                S3Options::from_lookup(&lookup(pairs)),
                Err(StartupError::Invalid { .. })
            ));
        }
    }

    #[test]
    fn a_virtual_hosted_endpoint_is_qualified_with_the_bucket() {
        for (endpoint, expected) in [
            ("https://minio.example", Some("https://trail.minio.example")),
            (
                "http://minio.example:9000/",
                Some("http://trail.minio.example:9000"),
            ),
            (
                "https://trail.minio.example",
                Some("https://trail.minio.example"),
            ),
            ("http://127.0.0.1:9000", None),
            ("not a url", None),
        ] {
            assert_eq!(bucket_endpoint(endpoint, "trail").as_deref(), expected);
        }
        let hosted = S3Options {
            endpoint: Some("http://127.0.0.1:9000".into()),
            virtual_hosted: true,
            ..S3Options::default()
        };
        let url = url::Url::parse("s3://trail/archive").unwrap();
        assert!(hosted.builder(&url).is_none());
    }

    #[test]
    fn the_bucket_of_signed_requests_is_reached_as_the_store_is() {
        let credentials: AwsCredentialProvider = std::sync::Arc::new(
            object_store::StaticCredentialProvider::new(object_store::aws::AwsCredential {
                key_id: "access".into(),
                secret_key: "secret".into(),
                token: None,
            }),
        );
        let url = url::Url::parse("s3://trail/archive").unwrap();
        let minio = |virtual_hosted| S3Options {
            endpoint: Some("http://minio.example:9000/".into()),
            region: Some("eu-west-1".into()),
            virtual_hosted,
            ..S3Options::default()
        };
        for options in [S3Options::default(), minio(false), minio(true)] {
            let bucket = options.bucket(&url, credentials.clone()).unwrap();
            assert!(bucket.is_ok());
        }
        let refused = url::Url::parse("s3://trail/archive?x=1").unwrap();
        assert!(S3Options::default().bucket(&refused, credentials).is_none());
    }

    #[test]
    fn a_url_with_credentials_or_a_query_has_no_builder() {
        let options = S3Options::default();
        for url in [
            "s3://user:secret@bucket/trail",
            "s3://bucket/trail?x=1",
            "s3:/",
        ] {
            let parsed = url::Url::parse(url).unwrap();
            assert!(options.builder(&parsed).is_none(), "{url}");
        }
        let fine = url::Url::parse("s3://bucket/trail").unwrap();
        assert!(options.builder(&fine).is_some());
    }
}
