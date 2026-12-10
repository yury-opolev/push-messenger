//! Cloud-managed attachment key encryption keys.
//!
//! Azure requires **read key properties**, wrapKey and unwrapKey permissions. A
//! wraps-only identity cannot validate the RSA size, operations or current version;
//! startup therefore fails closed instead of silently weakening the policy. Only
//! RSA-OAEP-256 is used. Versionless Azure/GCP IDs follow rotation; envelopes retain
//! the immutable version. AWS KMS does not expose a selectable symmetric material
//! version: envelopes retain the key ARN, and KMS's authenticated ciphertext blob
//! retains the material-version information.
//!
//! Identity uses the normal Azure workload/managed identity variables, AWS default
//! chain (including profiles, SSO, IRSA and instance/container identity), and Google
//! ADC (including external-account workload identity). No credentials or provider
//! response bodies are included in errors. Apply `LimitedKeyWrapper` at the service
//! boundary for an aggregate concurrency/retry/timeout budget.

use std::{collections::HashSet, sync::Arc, time::Duration};

use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use push_domain::{DomainError, DomainResult};
use serde_json::Value;
use zeroize::Zeroizing;

use crate::keys::{Dek, KeyWrapper, WrappedKey, key_error};

mod aws;
mod azure;
mod gcp;

fn config_error(message: &'static str) -> DomainError {
    DomainError::Store(message.into())
}

fn http_client() -> DomainResult<reqwest::Client> {
    push_credentials::install_crypto_provider();
    reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| key_error())
}

async fn json_response(response: reqwest::Response, properties: bool) -> DomainResult<Value> {
    if !response.status().is_success() {
        return Err(if properties {
            config_error(
                "attachment KEK properties unavailable; grant key read-properties permission and verify key configuration",
            )
        } else {
            key_error()
        });
    }
    if response.content_length().is_some_and(|len| len > 64 * 1024) {
        return Err(key_error());
    }
    let mut response = response;
    let mut body = Zeroizing::new(Vec::new());
    while let Some(chunk) = response.chunk().await.map_err(|_| key_error())? {
        if body.len() + chunk.len() > 64 * 1024 {
            return Err(key_error());
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| key_error())
}

fn decoded(value: &Value, field: &str) -> DomainResult<Vec<u8>> {
    STANDARD
        .decode(value[field].as_str().ok_or_else(key_error)?)
        .map_err(|_| key_error())
}

fn dek(bytes: Vec<u8>) -> DomainResult<Dek> {
    let bytes = Zeroizing::new(bytes);
    Ok(Zeroizing::new(
        bytes.as_slice().try_into().map_err(|_| key_error())?,
    ))
}

trait CloudKey: KeyWrapper {
    fn allows(&self, id: &str) -> bool;
}

struct Router(Vec<Arc<dyn CloudKey>>);

#[async_trait]
impl KeyWrapper for Router {
    async fn wrap(&self, dek: &Dek) -> DomainResult<WrappedKey> {
        self.0[0].wrap(dek).await
    }

    async fn unwrap(&self, key: &WrappedKey) -> DomainResult<Dek> {
        for provider in &self.0 {
            if provider.allows(&key.key_id) {
                return provider.unwrap(key).await;
            }
        }
        Err(key_error())
    }
}

/// Build and validate cloud KEKs, including explicitly allowlisted migration keys.
/// `PUSH_ATTACHMENT_KEY_UNWRAP_IDS` is a comma-separated list. IDs with an Azure
/// vault URL, AWS ARN, or Google `projects/` prefix select that provider regardless
/// of the primary provider. Other additional IDs use the primary provider.
pub async fn build(lookup: &impl Fn(&str) -> Option<String>) -> DomainResult<Arc<dyn KeyWrapper>> {
    let provider = lookup("PUSH_ATTACHMENT_KEY_PROVIDER").unwrap_or_default();
    if !matches!(
        provider.as_str(),
        "azure" | "azure-key-vault" | "aws" | "aws-kms" | "gcp" | "gcp-kms"
    ) {
        return Err(config_error("invalid PUSH_ATTACHMENT_KEY_PROVIDER"));
    }
    let floor = lookup("PUSH_ATTACHMENT_KEK_MIN_RSA_BITS")
        .map(|s| s.parse::<usize>())
        .transpose()
        .map_err(|_| config_error("invalid PUSH_ATTACHMENT_KEK_MIN_RSA_BITS"))?
        .unwrap_or(4096);
    if floor < 4096 {
        return Err(config_error(
            "PUSH_ATTACHMENT_KEK_MIN_RSA_BITS must be at least 4096",
        ));
    }
    let primary = lookup("PUSH_ATTACHMENT_KEY_ID")
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| config_error("PUSH_ATTACHMENT_KEY_ID is required"))?;
    let mut ids = vec![primary];
    if let Some(extra) = lookup("PUSH_ATTACHMENT_KEY_UNWRAP_IDS") {
        for id in extra.split(',') {
            if id.trim().is_empty() {
                return Err(config_error("invalid PUSH_ATTACHMENT_KEY_UNWRAP_IDS"));
            }
            ids.push(id.trim().to_owned());
        }
    }
    let mut seen = HashSet::new();
    let mut backends: Vec<Arc<dyn CloudKey>> = Vec::new();
    for id in ids {
        if !seen.insert(id.clone()) {
            continue;
        }
        let kind = if id.starts_with("https://") {
            "azure"
        } else if id.starts_with("arn:") {
            "aws"
        } else if id.starts_with("projects/") {
            "gcp"
        } else {
            provider.as_str()
        };
        let backend: Arc<dyn CloudKey> = match kind {
            "azure" | "azure-key-vault" => {
                let source = push_credentials::AzureConfig::from_lookup(lookup)
                    .map_err(|_| {
                        config_error("invalid Azure attachment KEK identity configuration")
                    })?
                    .source()
                    .map_err(|_| key_error())?;
                Arc::new(azure::Azure::new(id, source, floor, http_client()?).await?)
            }
            "aws" | "aws-kms" => Arc::new(aws::Aws::new(id, aws_sdk_config().await).await?),
            "gcp" | "gcp-kms" => {
                Arc::new(gcp::Gcp::new(id, gcp_token_source().await?, http_client()?).await?)
            }
            _ => return Err(config_error("invalid attachment KEK provider")),
        };
        backends.push(backend);
    }
    Ok(Arc::new(Router(backends)))
}

/// Standard AWS SDK identity and region chain, also reusable by byte providers.
pub async fn aws_sdk_config() -> aws_types::SdkConfig {
    aws_config::defaults(aws_config::BehaviorVersion::latest())
        .load()
        .await
}

/// Cached, refreshing Google ADC source (service accounts, workload identity,
/// authorized-user ADC, or metadata), also reusable by byte providers.
pub async fn gcp_token_source() -> DomainResult<Arc<dyn google_cloud_token::TokenSource>> {
    push_credentials::install_crypto_provider();
    let credentials = google_cloud_auth::credentials::Builder::default()
        .with_scopes(["https://www.googleapis.com/auth/cloud-platform"])
        .build()
        .map_err(|_| {
            config_error("Google attachment KEK application-default credentials unavailable")
        })?;
    Ok(Arc::new(GoogleSource(credentials)))
}

/// Create ADC from an explicitly captured credential file, or the normal chain.
pub async fn gcp_token_source_from_file(
    path: Option<&std::path::Path>,
) -> DomainResult<Arc<dyn google_cloud_token::TokenSource>> {
    use google_cloud_auth::credentials::{
        external_account, impersonated, service_account, user_account,
    };
    let Some(path) = path else {
        return gcp_token_source().await;
    };
    push_credentials::install_crypto_provider();
    let failed =
        || config_error("Google attachment KEK application-default credentials unavailable");
    use tokio::io::AsyncReadExt;
    let mut bytes = Zeroizing::new(Vec::new());
    tokio::fs::File::open(path)
        .await
        .map_err(|_| failed())?
        .take(64 * 1024 + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| failed())?;
    if bytes.len() > 64 * 1024 {
        return Err(failed());
    }
    let json: Value = serde_json::from_slice(&bytes).map_err(|_| failed())?;
    let scopes = ["https://www.googleapis.com/auth/cloud-platform"];
    let credentials = match json["type"].as_str() {
        Some("service_account") => service_account::Builder::new(json)
            .with_access_specifier(service_account::AccessSpecifier::from_scopes(scopes))
            .build(),
        Some("authorized_user") => user_account::Builder::new(json).with_scopes(scopes).build(),
        Some("external_account") => external_account::Builder::new(json)
            .with_scopes(scopes)
            .build(),
        Some("impersonated_service_account") => {
            impersonated::Builder::new(json).with_scopes(scopes).build()
        }
        _ => return Err(failed()),
    }
    .map_err(|_| failed())?;
    Ok(Arc::new(GoogleSource(credentials)))
}

struct GoogleSource(google_cloud_auth::credentials::Credentials);

impl std::fmt::Debug for GoogleSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GoogleSource { .. }")
    }
}

#[async_trait]
impl google_cloud_token::TokenSource for GoogleSource {
    async fn token(&self) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        let response = self
            .0
            .headers(Default::default())
            .await
            .map_err(|_| key_error())?;
        let google_cloud_auth::credentials::CacheableResource::New { data, .. } = response else {
            return Err(key_error().into());
        };
        Ok(data
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .ok_or_else(key_error)?
            .to_owned())
    }
}

#[cfg(test)]
mod tests;
