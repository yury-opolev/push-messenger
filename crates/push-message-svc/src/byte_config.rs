use crate::AttachmentBytes;
use push_blob::keys::{KeyWrapper, LimitedKeyWrapper, LocalKeyWrapper};
use push_domain::{DomainError, DomainResult};
use std::{collections::BTreeMap, sync::Arc, time::Duration};

const VARIABLES: &[&str] = &[
    "PUSH_ATTACHMENT_STORE",
    "PUSH_ATTACHMENT_STORE_URL",
    "PUSH_ATTACHMENT_STORE_PREFIX",
    "PUSH_ATTACHMENT_STORE_AZURE_ACCOUNT",
    "PUSH_ATTACHMENT_STORE_AZURE_ENDPOINT",
    "PUSH_ATTACHMENT_STORE_S3_REGION",
    "PUSH_ATTACHMENT_STORE_S3_ENDPOINT",
    "PUSH_ATTACHMENT_STORE_S3_PATH_STYLE",
    "PUSH_ATTACHMENT_STORE_S3_ACCESS_KEY_FILE",
    "PUSH_ATTACHMENT_STORE_S3_SECRET_KEY_FILE",
    "PUSH_ATTACHMENT_STORE_S3_SESSION_TOKEN_FILE",
    "PUSH_ATTACHMENT_STORE_ALLOW_HTTP",
    "PUSH_ATTACHMENT_KEY_PROVIDER",
    "PUSH_ATTACHMENT_KEY_ID",
    "PUSH_ATTACHMENT_KEY_FILE",
    "PUSH_ATTACHMENT_KEY_FILE_SECONDARY",
    "PUSH_ATTACHMENT_KEY_UNWRAP_IDS",
    "PUSH_ATTACHMENT_SEGMENT_BYTES",
    "PUSH_ATTACHMENT_KEK_MIN_RSA_BITS",
    "PUSH_ATTACHMENT_DEK_CACHE",
    "PUSH_ATTACHMENT_DEK_CACHE_TTL_S",
    "PUSH_ATTACHMENT_LEGACY_PLAINTEXT",
    "PUSH_ATTACHMENT_ALLOW_UNENCRYPTED",
    "PUSH_ATTACHMENT_POSTGRES_FALLBACK",
    "AZURE_CLIENT_ID",
    "AZURE_TENANT_ID",
    "AZURE_FEDERATED_TOKEN_FILE",
    "AZURE_AUTHORITY_HOST",
    "IDENTITY_ENDPOINT",
    "AWS_REGION",
    "AWS_DEFAULT_REGION",
    "AWS_WEB_IDENTITY_TOKEN_FILE",
    "AWS_ROLE_ARN",
    "AWS_ROLE_SESSION_NAME",
    "AWS_PROFILE",
    "AWS_CONFIG_FILE",
    "AWS_SHARED_CREDENTIALS_FILE",
    "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
    "AWS_CONTAINER_CREDENTIALS_FULL_URI",
    "AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE",
    "GOOGLE_APPLICATION_CREDENTIALS",
];

#[derive(Clone, Default, PartialEq, Eq)]
pub struct ByteConfig {
    values: BTreeMap<String, String>,
}

impl std::fmt::Debug for ByteConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ByteConfig([redacted])")
    }
}

fn invalid(name: &str) -> DomainError {
    DomainError::Store(format!("invalid attachment configuration: {name}"))
}

impl ByteConfig {
    /// Whether bytes go to the PostgreSQL store, which holds no more than 25 MiB a file.
    pub fn is_postgres(&self) -> bool {
        self.get("PUSH_ATTACHMENT_STORE").unwrap_or("postgres") == "postgres"
    }

    pub fn from_lookup(lookup: &impl Fn(&str) -> Option<String>) -> DomainResult<Self> {
        let values = VARIABLES
            .iter()
            .filter_map(|name| lookup(name).map(|value| ((*name).into(), value)))
            .collect();
        let config = Self { values };
        let store = config.get("PUSH_ATTACHMENT_STORE").unwrap_or("postgres");
        if !matches!(store, "postgres" | "object-store") {
            return Err(invalid("PUSH_ATTACHMENT_STORE"));
        }
        let provider = config.get("PUSH_ATTACHMENT_KEY_PROVIDER").unwrap_or("");
        if !matches!(
            provider,
            "" | "local" | "azure-key-vault" | "aws-kms" | "gcp-kms"
        ) {
            return Err(invalid("PUSH_ATTACHMENT_KEY_PROVIDER"));
        }
        if store == "object-store" {
            if config.get("PUSH_ATTACHMENT_STORE_URL").is_none() {
                return Err(invalid("PUSH_ATTACHMENT_STORE_URL"));
            }
            if provider.is_empty() && !config.flag("PUSH_ATTACHMENT_ALLOW_UNENCRYPTED")? {
                return Err(invalid(
                    "object-store requires a key provider or explicit development allowUnencrypted",
                ));
            }
        }
        if provider == "local" && config.get("PUSH_ATTACHMENT_KEY_FILE").is_none() {
            return Err(invalid("PUSH_ATTACHMENT_KEY_FILE"));
        }
        if !matches!(provider, "" | "local") && config.get("PUSH_ATTACHMENT_KEY_ID").is_none() {
            return Err(invalid("PUSH_ATTACHMENT_KEY_ID"));
        }
        config.number(
            "PUSH_ATTACHMENT_SEGMENT_BYTES",
            4194304,
            1,
            16 * 1024 * 1024,
        )?;
        config.number("PUSH_ATTACHMENT_KEK_MIN_RSA_BITS", 4096, 4096, 16384)?;
        // A disabled cache is deliberately the only implementation: no deleted-metadata cache bypass.
        config.number("PUSH_ATTACHMENT_DEK_CACHE", 0, 0, 0)?;
        config.number("PUSH_ATTACHMENT_DEK_CACHE_TTL_S", 300, 1, 300)?;
        config.flag("PUSH_ATTACHMENT_LEGACY_PLAINTEXT")?;
        config.flag("PUSH_ATTACHMENT_POSTGRES_FALLBACK")?;
        config.flag("PUSH_ATTACHMENT_ALLOW_UNENCRYPTED")?;
        Ok(config)
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.values
            .get(name)
            .map(|v| v.trim())
            .filter(|v| !v.is_empty())
    }

    fn flag(&self, name: &str) -> DomainResult<bool> {
        match self.get(name).unwrap_or("false") {
            "true" | "1" => Ok(true),
            "false" | "0" => Ok(false),
            _ => Err(invalid(name)),
        }
    }

    fn number(&self, name: &str, default: u32, min: u32, max: u32) -> DomainResult<u32> {
        let number = self
            .get(name)
            .map(|n| n.parse().map_err(|_| invalid(name)))
            .transpose()?
            .unwrap_or(default);
        if number < min || number > max {
            return Err(invalid(name));
        }
        Ok(number)
    }

    pub async fn build(&self, store: push_store::PgStore) -> DomainResult<AttachmentBytes> {
        let provider = self.get("PUSH_ATTACHMENT_KEY_PROVIDER").unwrap_or("");
        let external = self.get("PUSH_ATTACHMENT_STORE").unwrap_or("postgres") == "object-store";
        let keys: Option<Arc<dyn KeyWrapper>> = match provider {
            "" => None,
            "local" => Some(Arc::new(LocalKeyWrapper::from_files(
                std::path::Path::new(
                    self.get("PUSH_ATTACHMENT_KEY_FILE")
                        .ok_or_else(|| invalid("PUSH_ATTACHMENT_KEY_FILE"))?,
                ),
                self.get("PUSH_ATTACHMENT_KEY_FILE_SECONDARY")
                    .map(std::path::Path::new),
            )?)),
            _ => Some(push_blob::cloud_keys::build(&|name| self.values.get(name).cloned()).await?),
        };
        let keys = keys
            .map(|keys| {
                LimitedKeyWrapper::new(keys, 8, Duration::from_secs(10))
                    .map(|k| Arc::new(k) as Arc<dyn KeyWrapper>)
            })
            .transpose()?;
        let object = if external {
            let config =
                push_blob::config::BlobConfig::from_lookup(&|name| self.values.get(name).cloned())?;
            Some(Arc::new(config.build().await?) as Arc<dyn push_domain::BlobStore>)
        } else {
            None
        };
        let postgres = Arc::new(push_store::PgBlobStore::new(store));
        AttachmentBytes::new(
            postgres,
            object,
            keys,
            self.number(
                "PUSH_ATTACHMENT_SEGMENT_BYTES",
                4194304,
                1,
                16 * 1024 * 1024,
            )?,
            self.flag("PUSH_ATTACHMENT_LEGACY_PLAINTEXT")?,
            self.flag("PUSH_ATTACHMENT_POSTGRES_FALLBACK")?,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{StreamExt, stream};
    use push_domain::{Attachment, AttachmentId, AttachmentStore, Quota, Store, Tx, UserId};
    use testcontainers_modules::postgres::Postgres;
    use testcontainers_modules::testcontainers::{ImageExt, runners::AsyncRunner};

    #[test]
    fn captures_app_service_identity_endpoint_for_provider_lookup() {
        let endpoint = "http://127.0.0.1:41741/msi/token";
        let authority = "https://login.microsoftonline.us/";
        let config = ByteConfig::from_lookup(&|name| match name {
            "IDENTITY_ENDPOINT" => Some(endpoint.into()),
            "AZURE_AUTHORITY_HOST" => Some(authority.into()),
            _ => None,
        })
        .unwrap();
        let provider_lookup = |name: &str| config.values.get(name).cloned();
        assert_eq!(
            provider_lookup("IDENTITY_ENDPOINT").as_deref(),
            Some(endpoint)
        );
        assert_eq!(
            provider_lookup("AZURE_AUTHORITY_HOST").as_deref(),
            Some(authority)
        );
    }

    #[tokio::test]
    async fn default_postgres_streams_bytes_with_metadata_quotas_and_deletion() {
        let container = Postgres::default()
            .with_tag("17-alpine")
            .start()
            .await
            .unwrap();
        let port = container.get_host_port_ipv4(5432).await.unwrap();
        let store = push_store::PgStore::connect(
            &format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres"),
            &push_store::StoreOptions::default(),
        )
        .await
        .unwrap();
        store.migrate().await.unwrap();
        let bytes = ByteConfig::default().build(store.clone()).await.unwrap();
        let uploader = UserId::new();
        let mut tx = store.begin().await.unwrap();
        tx.insert_user(uploader).await.unwrap();
        tx.commit().await.unwrap();
        let now =
            chrono::DateTime::from_timestamp_micros(chrono::Utc::now().timestamp_micros()).unwrap();
        let attachment = Attachment {
            id: AttachmentId::new(),
            uploader,
            conversation: None,
            message: None,
            ordinal: 0,
            media_type: "image/png".into(),
            size: 150_000,
            width: 1,
            height: 1,
            sha256: vec![0; 32],
            thumbnail: vec![],
            created_at: now,
            claimed_at: None,
            file: push_domain::FileMeta::default(),
        };
        let quota = Quota {
            uploads_per_hour: 1,
            bytes_per_day: 200_000,
        };
        store.reserve_blob(attachment.id).await.unwrap();
        let body = Box::pin(stream::iter((0..3).map(|_| Ok(vec![7; 50_000].into()))));
        let record = bytes.put(&attachment, body).await.unwrap();
        store
            .put(attachment.clone(), record.clone(), &quota, 160_000, now)
            .await
            .unwrap();
        let usage = store.quota_usage(uploader, now).await.unwrap();
        assert_eq!(usage.uploads_last_hour, 1);
        assert_eq!(usage.bytes_last_day, 160_000);
        let mut second = attachment.clone();
        second.id = AttachmentId::new();
        store.reserve_blob(second.id).await.unwrap();
        assert!(matches!(
            store
                .put(
                    second.clone(),
                    push_domain::attachments::BlobRecord::postgres(second.id),
                    &quota,
                    1,
                    now
                )
                .await,
            Err(DomainError::RateLimited { .. })
        ));
        let raw = push_store::PgBlobStore::new(store.clone());
        let mut read = bytes.read(attachment.id, &record).await.unwrap().unwrap();
        assert_eq!(read.size, attachment.size);
        let mut output = Vec::new();
        let mut chunks = 0;
        while let Some(part) = read.body.next().await {
            let part = part.unwrap();
            assert!(part.len() <= 65_536);
            output.extend_from_slice(&part);
            chunks += 1;
        }
        assert!(chunks > 1, "PostgreSQL downloads must remain streamed");
        assert_eq!(output, vec![7; 150_000]);
        assert_eq!(
            store.get(attachment.id).await.unwrap(),
            Some(attachment.clone())
        );
        store.delete(attachment.id).await.unwrap();
        assert!(store.blob_record(attachment.id).await.unwrap().is_none());
        assert!(
            push_domain::BlobStore::get(&raw, attachment.id, None)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(store.quota_usage(uploader, now).await.unwrap(), usage);
        store.close().await;
    }

    /// The chart's rendered message-svc environment must satisfy this parser: helm prints
    /// float64 values of one million or more in exponent notation unless rendered as integers.
    #[test]
    #[ignore = "needs helm on PATH; run by the attachment-storage CI job"]
    fn chart_rendered_object_store_environment_parses() {
        let chart = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../deploy/helm/push-messenger");
        for (extra, segment, rsa) in [
            (vec![], "4194304", "4096"),
            (
                vec![
                    "--set",
                    "attachments.encryption.segmentBytes=16777216",
                    "--set",
                    "attachments.encryption.minRsaBits=16384",
                ],
                "16777216",
                "16384",
            ),
        ] {
            let output = std::process::Command::new("helm")
                .args(["template", "t"])
                .arg(&chart)
                .args(["--show-only", "templates/message-svc.yaml"])
                .args([
                    "--set",
                    "attachments.store.type=objectStore",
                    "--set",
                    "attachments.store.objectStore.url=az://attachments",
                    "--set",
                    "attachments.store.objectStore.azure.accountName=synthetic",
                    "--set",
                    "attachments.encryption.keyProvider=azure-key-vault",
                    "--set",
                    "attachments.encryption.keyId=https://synthetic.vault.azure.net/keys/k",
                ])
                .args(&extra)
                .output()
                .expect("helm must be on PATH");
            assert!(output.status.success(), "helm template failed");
            let rendered = String::from_utf8(output.stdout).unwrap();
            let mut env = BTreeMap::new();
            let mut lines = rendered.lines().map(str::trim);
            while let Some(line) = lines.next() {
                let Some(name) = line.strip_prefix("- name: ") else {
                    continue;
                };
                if !name.starts_with("PUSH_ATTACHMENT_") {
                    continue;
                }
                let value = lines
                    .next()
                    .and_then(|l| l.strip_prefix("value: "))
                    .map(|v| v.trim_matches('"').to_string());
                if let Some(value) = value {
                    env.insert(name.to_string(), value);
                }
            }
            assert_eq!(
                env.get("PUSH_ATTACHMENT_SEGMENT_BYTES").map(String::as_str),
                Some(segment)
            );
            assert_eq!(
                env.get("PUSH_ATTACHMENT_KEK_MIN_RSA_BITS")
                    .map(String::as_str),
                Some(rsa)
            );
            ByteConfig::from_lookup(&|name| env.get(name).cloned())
                .expect("message-svc must accept the chart's rendered attachment environment");
        }
    }

    #[test]
    fn safe_defaults_and_incomplete_configs_fail_without_exposing_values() {
        assert!(ByteConfig::from_lookup(&|_| None).is_ok());
        for values in [
            vec![("PUSH_ATTACHMENT_STORE", "object-store")],
            vec![("PUSH_ATTACHMENT_KEY_PROVIDER", "local")],
            vec![("PUSH_ATTACHMENT_KEY_PROVIDER", "azure-key-vault")],
            vec![("PUSH_ATTACHMENT_SEGMENT_BYTES", "0")],
            vec![("PUSH_ATTACHMENT_KEK_MIN_RSA_BITS", "2048")],
            vec![(
                "PUSH_ATTACHMENT_STORE",
                "https://secret:credential@example.invalid/",
            )],
        ] {
            let result = ByteConfig::from_lookup(&|name| {
                values
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| value.to_string())
            });
            let error = format!("{:?}", result.unwrap_err());
            assert!(!error.contains("credential@example"));
        }
    }
}
