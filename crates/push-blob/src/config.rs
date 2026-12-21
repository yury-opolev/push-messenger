//! Explicit provider configuration. Cloud builders never import static secret environment
//! variables. Development S3 keys are read only from bounded, mounted files.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use aws_sdk_kms::config::{Credentials, ProvideCredentials, SharedCredentialsProvider};
use object_store::{
    ClientOptions, CredentialProvider,
    aws::{AmazonS3Builder, AwsCredential, Checksum, S3CopyIfNotExists},
    azure::MicrosoftAzureBuilder,
    gcp::{GcpCredential, GoogleCloudStorageBuilder},
};
use push_domain::{DomainError, DomainResult};
use serde::Deserialize;
use tokio::io::AsyncReadExt;
use tokio::sync::{Mutex, OnceCell};
use zeroize::Zeroizing;

use crate::provider::ObjectBlobStore;

#[derive(Deserialize)]
#[serde(tag = "provider", rename_all = "snake_case", deny_unknown_fields)]
pub enum BlobConfig {
    Memory,
    Local {
        root: PathBuf,
    },
    Azure {
        account: String,
        container: String,
        identity: AzureIdentity,
    },
    S3 {
        bucket: String,
        region: String,
    },
    DevelopmentS3 {
        bucket: String,
        region: String,
        endpoint: String,
        credentials: Option<CredentialFiles>,
    },
    Gcs {
        bucket: String,
    },
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AzureIdentity {
    Managed {
        client_id: Option<String>,
    },
    Workload {
        client_id: String,
        tenant_id: String,
        token_file: PathBuf,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CredentialFiles {
    pub access_key: PathBuf,
    pub secret_key: PathBuf,
    pub session_token: Option<PathBuf>,
}

pub struct BlobBuilder {
    config: BlobConfig,
    prefix: String,
    reach: Reach,
}

/// How a store is reached: its endpoint, credentials, identity settings and checksums.
struct Reach {
    endpoint: Option<String>,
    path_style: bool,
    allow_http: bool,
    credentials: Option<CredentialFiles>,
    identity_env: Option<BTreeMap<String, String>>,
    sha256: bool,
}

impl Reach {
    /// The provider's own endpoint and identity, with path-style requests.
    fn direct() -> Reach {
        Reach {
            endpoint: None,
            path_style: true,
            allow_http: false,
            credentials: None,
            identity_env: None,
            sha256: false,
        }
    }
}

impl BlobBuilder {
    pub fn with_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.reach.endpoint = Some(endpoint.into());
        self
    }

    pub fn with_path_style(mut self, path_style: bool) -> Self {
        self.reach.path_style = path_style;
        self
    }

    pub fn with_allow_http(mut self, allow_http: bool) -> Self {
        self.reach.allow_http = allow_http;
        self
    }

    pub fn with_credential_files(mut self, credentials: CredentialFiles) -> Self {
        self.reach.credentials = Some(credentials);
        self
    }

    /// Sends the SHA-256 of each object written to S3, as S3 Object Lock requires.
    pub fn with_sha256_checksums(mut self) -> Self {
        self.reach.sha256 = true;
        self
    }

    pub async fn build(self) -> DomainResult<ObjectBlobStore> {
        let prefix = object_store::path::Path::parse(&self.prefix).map_err(|_| config_error())?;
        let store = self.config.build_with(self.reach).await?;
        Ok(store.prefixed(prefix))
    }
}

impl std::fmt::Debug for BlobConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BlobConfig([redacted])")
    }
}

impl std::fmt::Debug for BlobBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BlobBuilder([redacted])")
    }
}

impl BlobConfig {
    pub fn from_lookup(lookup: &impl Fn(&str) -> Option<String>) -> DomainResult<BlobBuilder> {
        let source = lookup;
        let aliases = |key: &str| {
            if matches!(
                key,
                "PUSH_ATTACHMENT_S3_ALLOW_HTTP" | "PUSH_ATTACHMENT_AZURE_ALLOW_HTTP"
            ) && let Some(value) = source("PUSH_ATTACHMENT_STORE_ALLOW_HTTP")
            {
                return Some(value);
            }
            if let Some(suffix) = key.strip_prefix("PUSH_ATTACHMENT_")
                && !suffix.starts_with("STORE_")
                && let Some(value) = source(&format!("PUSH_ATTACHMENT_STORE_{suffix}"))
            {
                return Some(value);
            }
            source(key)
        };
        let lookup = &aliases;
        let url = lookup("PUSH_ATTACHMENT_STORE_URL").ok_or_else(config_error)?;
        let prefix = lookup("PUSH_ATTACHMENT_STORE_PREFIX").unwrap_or_default();
        let mut builder = Self::from_url_with_lookup(&url, &prefix, lookup)?;
        let mut environment = BTreeMap::new();
        for key in [
            "AWS_WEB_IDENTITY_TOKEN_FILE",
            "AWS_ROLE_ARN",
            "AWS_ROLE_SESSION_NAME",
            "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
            "AWS_CONTAINER_CREDENTIALS_FULL_URI",
            "AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE",
            "AWS_PROFILE",
            "AWS_DEFAULT_PROFILE",
            "AWS_CONFIG_FILE",
            "AWS_SHARED_CREDENTIALS_FILE",
            "AZURE_AUTHORITY_HOST",
            "IDENTITY_ENDPOINT",
            "GOOGLE_APPLICATION_CREDENTIALS",
        ] {
            if let Some(value) = lookup(key) {
                environment.insert(key.into(), value);
            }
        }
        let reach = &mut builder.reach;
        reach.identity_env = Some(environment);
        match &mut builder.config {
            Self::S3 { region, .. } => {
                *region = lookup("PUSH_ATTACHMENT_S3_REGION").unwrap_or(std::mem::take(region));
                reach.endpoint = lookup("PUSH_ATTACHMENT_S3_ENDPOINT");
                reach.path_style = bool_value(lookup, "PUSH_ATTACHMENT_S3_PATH_STYLE", true)?;
                reach.allow_http = bool_value(lookup, "PUSH_ATTACHMENT_S3_ALLOW_HTTP", false)?;
                reach.credentials = match (
                    lookup("PUSH_ATTACHMENT_S3_ACCESS_KEY_FILE"),
                    lookup("PUSH_ATTACHMENT_S3_SECRET_KEY_FILE"),
                    lookup("PUSH_ATTACHMENT_S3_SESSION_TOKEN_FILE"),
                ) {
                    (None, None, None) => None,
                    (Some(access), Some(secret), token) => Some(CredentialFiles {
                        access_key: access.into(),
                        secret_key: secret.into(),
                        session_token: token.map(PathBuf::from),
                    }),
                    _ => return Err(config_error()),
                };
            }
            Self::Azure { .. } => {
                reach.endpoint = lookup("PUSH_ATTACHMENT_AZURE_ENDPOINT");
                reach.allow_http = bool_value(lookup, "PUSH_ATTACHMENT_AZURE_ALLOW_HTTP", false)?;
            }
            _ => {}
        }
        Ok(builder)
    }

    pub fn from_url(url: &str, prefix: &str) -> DomainResult<BlobBuilder> {
        Self::from_url_with_lookup(url, prefix, &|key| std::env::var(key).ok())
    }

    fn from_url_with_lookup(
        url: &str,
        prefix: &str,
        lookup: &impl Fn(&str) -> Option<String>,
    ) -> DomainResult<BlobBuilder> {
        let url = url::Url::parse(url).map_err(|_| config_error())?;
        if !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(config_error());
        }
        let host = url.host_str().unwrap_or_default();
        let object_path = url.path().trim_matches('/');
        let mut embedded_prefix = match url.scheme() {
            "s3" | "gs" | "gcs" | "az" | "azure" => object_path,
            _ => "",
        };
        let config = match url.scheme() {
            "memory" if host.is_empty() && matches!(url.path(), "" | "/") => Self::Memory,
            "file" => Self::Local {
                root: url.to_file_path().map_err(|_| config_error())?,
            },
            "s3" | "gs" | "gcs" if !host.is_empty() => {
                if url.scheme() == "s3" {
                    Self::S3 {
                        bucket: host.into(),
                        region: lookup("AWS_REGION")
                            .or_else(|| lookup("AWS_DEFAULT_REGION"))
                            .unwrap_or_else(|| "us-east-1".into()),
                    }
                } else {
                    Self::Gcs {
                        bucket: host.into(),
                    }
                }
            }
            "az" | "azure" if !host.is_empty() => Self::Azure {
                account: lookup("PUSH_ATTACHMENT_STORE_AZURE_ACCOUNT")
                    .or_else(|| lookup("PUSH_ATTACHMENT_AZURE_ACCOUNT"))
                    .or_else(|| lookup("AZURE_STORAGE_ACCOUNT"))
                    .ok_or_else(config_error)?,
                container: host.into(),
                identity: azure_identity(lookup)?,
            },
            "https" if host.ends_with(".blob.core.windows.net") => {
                let account = host.trim_end_matches(".blob.core.windows.net");
                let (container, namespace) =
                    object_path.split_once('/').unwrap_or((object_path, ""));
                embedded_prefix = namespace;
                if account.is_empty() || container.is_empty() {
                    return Err(config_error());
                }
                Self::Azure {
                    account: account.into(),
                    container: container.into(),
                    identity: azure_identity(lookup)?,
                }
            }
            _ => return Err(config_error()),
        };
        let namespace = if embedded_prefix.is_empty() {
            prefix
        } else {
            if !prefix.is_empty() && prefix.trim_matches('/') != embedded_prefix {
                return Err(config_error());
            }
            embedded_prefix
        };
        Ok(config.builder(namespace))
    }

    pub fn builder(self, prefix: impl Into<String>) -> BlobBuilder {
        BlobBuilder {
            config: self,
            prefix: prefix.into(),
            reach: Reach::direct(),
        }
    }

    pub async fn build(self) -> DomainResult<ObjectBlobStore> {
        self.build_with(Reach::direct()).await
    }

    async fn build_with(self, reach: Reach) -> DomainResult<ObjectBlobStore> {
        let Reach {
            endpoint: endpoint_override,
            allow_http,
            identity_env,
            ..
        } = &reach;
        if (endpoint_override.is_some() || reach.credentials.is_some() || *allow_http)
            && matches!(&self, Self::Memory | Self::Local { .. } | Self::Gcs { .. })
        {
            return Err(config_error());
        }
        if reach.credentials.is_some() && matches!(&self, Self::Azure { .. }) {
            return Err(config_error());
        }
        match self {
            Self::Memory => Ok(ObjectBlobStore::default()),
            Self::Local { root } => ObjectBlobStore::local(root),
            Self::Azure {
                account,
                container,
                identity,
            } => {
                let mut builder = MicrosoftAzureBuilder::new()
                    .with_account(account)
                    .with_container_name(container);
                if let Some(authority) = env_value(identity_env.as_ref(), "AZURE_AUTHORITY_HOST") {
                    validate_endpoint(&authority, *allow_http)?;
                    builder = builder.with_authority_host(authority.trim_end_matches('/'));
                }
                if let Some(endpoint) = endpoint_override.clone() {
                    let url = validate_endpoint(&endpoint, *allow_http)?;
                    builder = builder.with_endpoint(endpoint).with_client_options(
                        ClientOptions::new().with_allow_http(url.scheme() == "http"),
                    );
                }
                builder = match identity {
                    AzureIdentity::Managed { client_id } => {
                        builder = builder.with_credential_type("managed_identity");
                        if let Some(client_id) = client_id {
                            builder = builder.with_client_id(client_id);
                        }
                        if let Some(endpoint) =
                            env_value(identity_env.as_ref(), "IDENTITY_ENDPOINT")
                        {
                            builder = builder.with_msi_endpoint(endpoint);
                        }
                        builder
                    }
                    AzureIdentity::Workload {
                        client_id,
                        tenant_id,
                        token_file,
                    } => builder
                        .with_credential_type("workload_identity")
                        .with_client_id(client_id)
                        .with_tenant_id(tenant_id)
                        .with_federated_token_file(token_file.to_str().ok_or_else(config_error)?),
                };
                builder
                    .build()
                    .map(ObjectBlobStore::cloud)
                    .map_err(|_| config_error())
            }
            Self::S3 { bucket, region } => {
                if endpoint_override.is_some() {
                    build_compatible_s3(bucket, region, reach).await
                } else if reach.credentials.is_some() {
                    Err(config_error())
                } else {
                    let builder = identity_s3(bucket, region, identity_env.as_ref(), true)?;
                    build_s3(builder, reach.sha256)
                }
            }
            Self::DevelopmentS3 {
                bucket,
                region,
                endpoint,
                credentials,
            } => {
                let reach = Reach {
                    endpoint: Some(endpoint_override.clone().unwrap_or(endpoint)),
                    credentials: reach.credentials.or(credentials),
                    ..reach
                };
                build_compatible_s3(bucket, region, reach).await
            }
            Self::Gcs { bucket } => {
                let builder = GoogleCloudStorageBuilder::new()
                    .with_bucket_name(bucket)
                    .with_credentials(Arc::new(AdcGcpCredentials {
                        file: env_value(identity_env.as_ref(), "GOOGLE_APPLICATION_CREDENTIALS")
                            .map(PathBuf::from),
                        source: OnceCell::new(),
                    }));
                builder
                    .build()
                    .map(ObjectBlobStore::cloud)
                    .map_err(|_| config_error())
            }
        }
    }
}

fn azure_identity(lookup: &impl Fn(&str) -> Option<String>) -> DomainResult<AzureIdentity> {
    let client_id = lookup("AZURE_CLIENT_ID");
    match lookup("AZURE_FEDERATED_TOKEN_FILE") {
        Some(token_file) => Ok(AzureIdentity::Workload {
            client_id: client_id.ok_or_else(config_error)?,
            tenant_id: lookup("AZURE_TENANT_ID").ok_or_else(config_error)?,
            token_file: token_file.into(),
        }),
        None => Ok(AzureIdentity::Managed { client_id }),
    }
}

fn validate_endpoint(endpoint: &str, allow_http: bool) -> DomainResult<url::Url> {
    let url = url::Url::parse(endpoint).map_err(|_| config_error())?;
    let host = url
        .host_str()
        .ok_or_else(config_error)?
        .trim_end_matches('.');
    let loopback = host == "localhost"
        || host
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    if !matches!(url.scheme(), "https" | "http")
        || (url.scheme() == "http" && !loopback && !allow_http)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(config_error());
    }
    Ok(url)
}

async fn build_compatible_s3(
    bucket: String,
    region: String,
    reach: Reach,
) -> DomainResult<ObjectBlobStore> {
    let endpoint = reach.endpoint.ok_or_else(config_error)?;
    let credentials = reach.credentials;
    let url = validate_endpoint(&endpoint, reach.allow_http)?;
    if url.path() != "/" {
        return Err(config_error());
    }
    let host = url
        .host_str()
        .ok_or_else(config_error)?
        .trim_end_matches('.');
    if credentials.is_some()
        && (host == "amazonaws.com"
            || host.ends_with(".amazonaws.com")
            || host == "amazonaws.com.cn"
            || host.ends_with(".amazonaws.com.cn"))
    {
        return Err(config_error());
    }
    let identity_env = reach.identity_env.as_ref();
    let mut builder = identity_s3(bucket, region, identity_env, credentials.is_none())?
        .with_endpoint(endpoint)
        .with_allow_http(url.scheme() == "http")
        .with_virtual_hosted_style_request(!reach.path_style);
    if let Some(files) = credentials {
        let access = read_secret(&files.access_key).await?;
        let secret = read_secret(&files.secret_key).await?;
        builder = builder
            .with_access_key_id(access.as_str())
            .with_secret_access_key(secret.as_str());
        if let Some(file) = files.session_token {
            let token = read_secret(&file).await?;
            builder = builder.with_token(token.as_str());
        }
    }
    build_s3(builder, reach.sha256)
}

fn config_error() -> DomainError {
    DomainError::Store("blob configuration".into())
}

fn identity_s3(
    bucket: String,
    region: String,
    identity_env: Option<&BTreeMap<String, String>>,
    sdk_identity: bool,
) -> DomainResult<AmazonS3Builder> {
    let sdk_region = region.clone();
    let mut builder = AmazonS3Builder::new()
        .with_bucket_name(bucket)
        .with_region(region)
        .with_client_options(
            ClientOptions::new().with_default_content_type("application/octet-stream"),
        )
        .with_copy_if_not_exists(S3CopyIfNotExists::Multipart);
    // Not `from_env`: that would also accept AWS_ACCESS_KEY_ID/SECRET_ACCESS_KEY.
    for key in [
        "AWS_WEB_IDENTITY_TOKEN_FILE",
        "AWS_ROLE_ARN",
        "AWS_ROLE_SESSION_NAME",
        "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
        "AWS_CONTAINER_CREDENTIALS_FULL_URI",
        "AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE",
    ] {
        if let Some(value) = env_value(identity_env, key) {
            builder = builder.with_config(
                key.to_ascii_lowercase()
                    .parse()
                    .map_err(|_| config_error())?,
                value,
            );
        }
    }
    // A partially configured web identity must not silently fall back to IMDS.
    if env_value(identity_env, "AWS_WEB_IDENTITY_TOKEN_FILE").is_some()
        != env_value(identity_env, "AWS_ROLE_ARN").is_some()
    {
        return Err(config_error());
    }
    let explicit_workload = [
        "AWS_WEB_IDENTITY_TOKEN_FILE",
        "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
        "AWS_CONTAINER_CREDENTIALS_FULL_URI",
    ]
    .iter()
    .any(|key| env_value(identity_env, key).is_some());
    if sdk_identity && !explicit_workload {
        builder = builder.with_credentials(Arc::new(SdkAwsCredentials {
            region: sdk_region,
            profile: env_value(identity_env, "AWS_PROFILE")
                .or_else(|| env_value(identity_env, "AWS_DEFAULT_PROFILE")),
            config_file: env_value(identity_env, "AWS_CONFIG_FILE"),
            credentials_file: env_value(identity_env, "AWS_SHARED_CREDENTIALS_FILE"),
            source: OnceCell::new(),
            cached: Mutex::new(None),
        }));
    }
    Ok(builder)
}

fn bool_value(
    lookup: &impl Fn(&str) -> Option<String>,
    key: &str,
    default: bool,
) -> DomainResult<bool> {
    match lookup(key).as_deref() {
        None => Ok(default),
        Some("true" | "1") => Ok(true),
        Some("false" | "0") => Ok(false),
        _ => Err(config_error()),
    }
}

fn env_value(env: Option<&BTreeMap<String, String>>, key: &str) -> Option<String> {
    match env {
        Some(env) => env.get(key).cloned(),
        None => std::env::var(key).ok(),
    }
}

fn build_s3(builder: AmazonS3Builder, sha256: bool) -> DomainResult<ObjectBlobStore> {
    let builder = match sha256 {
        true => builder.with_checksum_algorithm(Checksum::SHA256),
        false => builder,
    };
    builder
        .build()
        .map(ObjectBlobStore::cloud)
        .map_err(|_| config_error())
}

async fn read_secret(path: &Path) -> DomainResult<Zeroizing<String>> {
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|_| config_error())?;
    let mut bytes = Zeroizing::new(Vec::new());
    file.take(16 * 1024 + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| config_error())?;
    if bytes.len() > 16 * 1024 {
        return Err(config_error());
    }
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| config_error())?
        .trim();
    if text.is_empty() {
        return Err(config_error());
    }
    Ok(Zeroizing::new(text.to_owned()))
}

struct SdkAwsCredentials {
    region: String,
    profile: Option<String>,
    config_file: Option<String>,
    credentials_file: Option<String>,
    source: OnceCell<SharedCredentialsProvider>,
    cached: Mutex<Option<Credentials>>,
}

impl std::fmt::Debug for SdkAwsCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AwsIdentity([redacted])")
    }
}

#[async_trait::async_trait]
impl CredentialProvider for SdkAwsCredentials {
    type Credential = AwsCredential;

    async fn get_credential(&self) -> object_store::Result<Arc<AwsCredential>> {
        use std::time::{Duration, SystemTime};
        let mut cached = self.cached.lock().await;
        let refresh_after = SystemTime::now() + Duration::from_secs(60);
        let fresh = cached
            .as_ref()
            .and_then(Credentials::expiry)
            .is_some_and(|expiry| expiry > refresh_after);
        if !fresh {
            let source = self.source.get_or_try_init(|| self.sdk_source()).await?;
            let credentials = source
                .provide_credentials()
                .await
                .map_err(|_| credential_error())?;
            if credentials.session_token().is_none_or(str::is_empty)
                || credentials
                    .expiry()
                    .is_none_or(|expiry| expiry <= SystemTime::now())
            {
                return Err(credential_error());
            }
            *cached = Some(credentials);
        }
        let credentials = cached.as_ref().ok_or_else(credential_error)?;
        Ok(Arc::new(AwsCredential {
            key_id: credentials.access_key_id().into(),
            secret_key: credentials.secret_access_key().into(),
            token: credentials.session_token().map(str::to_owned),
        }))
    }
}

impl SdkAwsCredentials {
    #[allow(deprecated)]
    async fn sdk_source(&self) -> object_store::Result<SharedCredentialsProvider> {
        use aws_config::profile::profile_file::{ProfileFileKind, ProfileFiles};
        let mut loader = aws_config::defaults(aws_config::BehaviorVersion::latest())
            .region(aws_types::region::Region::new(self.region.clone()));
        if let Some(profile) = &self.profile {
            loader = loader.profile_name(profile);
        }
        if self.config_file.is_some() || self.credentials_file.is_some() {
            let mut files = ProfileFiles::builder()
                .include_default_config_file(self.config_file.is_none())
                .include_default_credentials_file(self.credentials_file.is_none());
            if let Some(file) = &self.config_file {
                files = files.with_file(ProfileFileKind::Config, file);
            }
            if let Some(file) = &self.credentials_file {
                files = files.with_file(ProfileFileKind::Credentials, file);
            }
            loader = loader.profile_files(files.build());
        }
        loader
            .load()
            .await
            .credentials_provider()
            .ok_or_else(credential_error)
    }
}

struct AdcGcpCredentials {
    file: Option<PathBuf>,
    source: OnceCell<Arc<dyn google_cloud_token::TokenSource>>,
}

impl std::fmt::Debug for AdcGcpCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GcpIdentity([redacted])")
    }
}

#[async_trait::async_trait]
impl CredentialProvider for AdcGcpCredentials {
    type Credential = GcpCredential;

    async fn get_credential(&self) -> object_store::Result<Arc<GcpCredential>> {
        let source = self
            .source
            .get_or_try_init(|| async {
                crate::cloud_keys::gcp_token_source_from_file(self.file.as_deref())
                    .await
                    .map_err(|_| credential_error())
            })
            .await?;
        let token = Zeroizing::new(source.token().await.map_err(|_| credential_error())?);
        let bearer = token
            .strip_prefix("Bearer ")
            .filter(|value| !value.is_empty() && !value.chars().any(char::is_whitespace))
            .ok_or_else(credential_error)?;
        Ok(Arc::new(GcpCredential {
            bearer: bearer.into(),
        }))
    }
}

fn credential_error() -> object_store::Error {
    object_store::Error::Generic {
        store: "blob identity",
        source: "cloud credentials unavailable".into(),
    }
}

#[cfg(test)]
mod identity_tests {
    use super::*;
    use std::{
        sync::atomic::{AtomicUsize, Ordering},
        time::{Duration, SystemTime},
    };

    fn aws(expiry: Option<SystemTime>) -> SdkAwsCredentials {
        SdkAwsCredentials {
            region: "us-east-1".into(),
            profile: None,
            config_file: None,
            credentials_file: None,
            source: OnceCell::new_with(Some(SharedCredentialsProvider::new(Credentials::new(
                "private-id",
                "private-secret",
                Some("private-session".into()),
                expiry,
                "test",
            )))),
            cached: Mutex::new(None),
        }
    }

    #[tokio::test]
    async fn aws_adapter_accepts_temporary_identity_but_refuses_static_sdk_secrets() {
        let temporary = aws(Some(SystemTime::now() + Duration::from_secs(3600)));
        let value = temporary.get_credential().await.unwrap();
        assert_eq!(value.key_id, "private-id");
        assert_eq!(value.token.as_deref(), Some("private-session"));
        let static_source = aws(None);
        let error = static_source.get_credential().await.unwrap_err();
        assert!(!format!("{error:?} {error} {temporary:?} {static_source:?}").contains("private"));
    }

    #[derive(Debug)]
    struct RefreshingToken(AtomicUsize);

    #[async_trait::async_trait]
    impl google_cloud_token::TokenSource for RefreshingToken {
        async fn token(&self) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
            Ok(format!(
                "Bearer refreshed-{}",
                self.0.fetch_add(1, Ordering::SeqCst)
            ))
        }
    }

    #[tokio::test]
    async fn gcp_adapter_uses_refreshing_source_and_strips_bearer_prefix() {
        let adapter = AdcGcpCredentials {
            file: None,
            source: OnceCell::new_with(Some(Arc::new(RefreshingToken(AtomicUsize::new(0)))
                as Arc<dyn google_cloud_token::TokenSource>)),
        };
        assert_eq!(
            adapter.get_credential().await.unwrap().bearer,
            "refreshed-0"
        );
        assert_eq!(
            adapter.get_credential().await.unwrap().bearer,
            "refreshed-1"
        );
    }
}
