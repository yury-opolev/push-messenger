use push_blob::config::{AzureIdentity, BlobConfig, CredentialFiles};
use push_domain::{AttachmentId, BlobStore};

struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new() -> Self {
        let root = std::env::current_dir()
            .unwrap()
            .join(format!(".blob-config-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        Self(root)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn configuration_and_errors_never_expose_values() {
    let config = BlobConfig::DevelopmentS3 {
        bucket: "private-bucket".into(),
        region: "private-region".into(),
        endpoint: "https://sensitive.example.invalid/?secret=hidden".into(),
        credentials: Some(CredentialFiles {
            access_key: "sensitive-access-file".into(),
            secret_key: "sensitive-secret-file".into(),
            session_token: None,
        }),
    };
    let debug = format!("{config:?}");
    let err = config.build().await.unwrap_err();
    for text in [debug, format!("{err:?}"), err.to_string()] {
        for secret in ["private-bucket", "sensitive", "hidden"] {
            assert!(!text.contains(secret), "{text}");
        }
    }
}

#[tokio::test]
async fn development_static_keys_cannot_target_production_s3() {
    let root = Scratch::new();
    let access_key = root.0.join("access");
    let secret_key = root.0.join("secret");
    std::fs::write(&access_key, "development-test-access").unwrap();
    std::fs::write(&secret_key, "development-test-secret").unwrap();
    for endpoint in ["https://s3.amazonaws.com", "https://s3.amazonaws.com."] {
        let config = BlobConfig::DevelopmentS3 {
            bucket: "bucket".into(),
            region: "us-east-1".into(),
            endpoint: endpoint.into(),
            credentials: Some(CredentialFiles {
                access_key: access_key.clone(),
                secret_key: secret_key.clone(),
                session_token: None,
            }),
        };
        assert_eq!(
            config.build().await.unwrap_err().to_string(),
            "storage error: blob configuration"
        );
    }
    let store = BlobConfig::DevelopmentS3 {
        bucket: "bucket".into(),
        region: "us-east-1".into(),
        endpoint: "https://minio.namespace.svc".into(),
        credentials: Some(CredentialFiles {
            access_key,
            secret_key,
            session_token: None,
        }),
    }
    .build()
    .await
    .unwrap();
    let credential = store.s3_credentials().unwrap().get_credential().await;
    assert_eq!(credential.unwrap().key_id, "development-test-access");
    let local = BlobConfig::Local {
        root: root.0.clone(),
    }
    .build()
    .await
    .unwrap();
    assert!(local.s3_credentials().is_none());
}

#[tokio::test]
async fn builds_identity_based_cloud_clients_without_static_secrets() {
    for config in [
        BlobConfig::S3 {
            bucket: "bucket".into(),
            region: "us-east-1".into(),
        },
        BlobConfig::Azure {
            account: "account".into(),
            container: "container".into(),
            identity: AzureIdentity::Managed { client_id: None },
        },
        BlobConfig::Azure {
            account: "account".into(),
            container: "container".into(),
            identity: AzureIdentity::Workload {
                client_id: "client".into(),
                tenant_id: "tenant".into(),
                token_file: "workload-token".into(),
            },
        },
    ] {
        config.build().await.unwrap();
    }
}

#[test]
fn inline_static_credentials_are_rejected() {
    assert!(serde_json::from_str::<BlobConfig>(
        r#"{"provider":"s3","bucket":"b","region":"r","access_key":"inline","secret_key":"inline"}"#
    ).is_err());
}

#[tokio::test]
async fn url_builder_validates_namespaces_and_supports_cloud_endpoints() {
    for (url, endpoint) in [
        ("s3://bucket", "https://minio.namespace.svc"),
        (
            "https://account.blob.core.windows.net/container",
            "https://account.privatelink.blob.core.windows.net",
        ),
    ] {
        BlobConfig::from_url(url, "fixed/private")
            .unwrap()
            .with_endpoint(endpoint)
            .with_path_style(true)
            .build()
            .await
            .unwrap();
    }
    assert!(
        BlobConfig::from_url("s3://bucket", "../escape")
            .unwrap()
            .build()
            .await
            .is_err()
    );
    assert!(BlobConfig::from_url("https://user:secret@unknown.invalid/private", "fixed").is_err());
    assert!(BlobConfig::from_url("s3://bucket/ignored-path", "fixed").is_err());
    assert!(
        BlobConfig::from_url("s3://bucket", "fixed")
            .unwrap()
            .with_endpoint("http://minio.namespace.svc")
            .build()
            .await
            .is_err()
    );
    BlobConfig::from_url("s3://bucket", "fixed")
        .unwrap()
        .with_endpoint("http://minio.namespace.svc")
        .with_allow_http(true)
        .build()
        .await
        .unwrap();
}

#[tokio::test]
async fn local_url_prefix_isolation_is_applied_once_at_construction() {
    use bytes::Bytes;
    use futures_util::stream;
    let root = Scratch::new();
    {
        let url = url::Url::from_directory_path(&root.0).unwrap();
        let a = BlobConfig::from_url(url.as_str(), "namespace-a")
            .unwrap()
            .build()
            .await
            .unwrap();
        let b = BlobConfig::from_url(url.as_str(), "namespace-b")
            .unwrap()
            .build()
            .await
            .unwrap();
        let id = AttachmentId::new();
        a.put(
            id,
            Box::pin(stream::iter([Ok(Bytes::from_static(b"isolated"))])),
            8,
        )
        .await
        .unwrap();
        assert!(b.get(id, None).await.unwrap().is_none());
        assert!(a.get(id, None).await.unwrap().is_some());
        a.delete(id).await.unwrap();
    }
}

#[tokio::test]
async fn lookup_captures_configuration_without_reading_process_environment() {
    let values = [
        ("PUSH_ATTACHMENT_STORE_URL", "s3://bucket"),
        ("PUSH_ATTACHMENT_STORE_PREFIX", "service/private"),
        ("PUSH_ATTACHMENT_S3_REGION", "us-east-1"),
        ("PUSH_ATTACHMENT_S3_ENDPOINT", "http://minio.namespace.svc"),
        ("PUSH_ATTACHMENT_S3_ALLOW_HTTP", "true"),
        ("PUSH_ATTACHMENT_S3_PATH_STYLE", "true"),
    ];
    let lookup = |key: &str| {
        values
            .iter()
            .find(|(name, _)| *name == key)
            .map(|(_, value)| value.to_string())
    };
    BlobConfig::from_lookup(&lookup)
        .unwrap()
        .build()
        .await
        .unwrap();
    let bad_required_flag = |key: &str| {
        if key == "PUSH_ATTACHMENT_STORE_ALLOW_HTTP" {
            Some("typo".into())
        } else {
            lookup(key)
        }
    };
    assert!(BlobConfig::from_lookup(&bad_required_flag).is_err());
    let incomplete_files = |key: &str| {
        if key == "PUSH_ATTACHMENT_STORE_S3_ACCESS_KEY_FILE" {
            Some("private-mounted-file".into())
        } else {
            lookup(key)
        }
    };
    assert!(BlobConfig::from_lookup(&incomplete_files).is_err());
    assert!(BlobConfig::from_lookup(&|_| None).is_err());
    let bad = |key: &str| {
        if key == "PUSH_ATTACHMENT_S3_ALLOW_HTTP" {
            Some("typo".into())
        } else {
            lookup(key)
        }
    };
    assert!(BlobConfig::from_lookup(&bad).is_err());
    let incomplete_identity = |key: &str| {
        if key == "AWS_WEB_IDENTITY_TOKEN_FILE" {
            Some("token-path".into())
        } else {
            lookup(key)
        }
    };
    assert!(
        BlobConfig::from_lookup(&incomplete_identity)
            .unwrap()
            .build()
            .await
            .is_err()
    );
}

#[tokio::test]
async fn lookup_azure_workload_and_endpoint_are_explicit() {
    let values = [
        ("PUSH_ATTACHMENT_STORE_URL", "az://container"),
        ("PUSH_ATTACHMENT_AZURE_ACCOUNT", "account"),
        (
            "PUSH_ATTACHMENT_AZURE_ENDPOINT",
            "https://private.example.invalid",
        ),
        ("AZURE_CLIENT_ID", "client"),
        ("AZURE_TENANT_ID", "tenant"),
        ("AZURE_FEDERATED_TOKEN_FILE", "workload-token"),
    ];
    let lookup = |key: &str| {
        values
            .iter()
            .find(|(name, _)| *name == key)
            .map(|(_, value)| value.to_string())
    };
    BlobConfig::from_lookup(&lookup)
        .unwrap()
        .build()
        .await
        .unwrap();
}

#[tokio::test]
async fn azure_workload_uses_the_configured_authority() {
    use axum::{Json, extract::State, http::StatusCode, routing::post};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let tokens = Arc::new(AtomicUsize::new(0));
    async fn token(State(tokens): State<Arc<AtomicUsize>>) -> Json<serde_json::Value> {
        tokens.fetch_add(1, Ordering::SeqCst);
        Json(serde_json::json!({"access_token":"synthetic-token","expires_in":3600}))
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let app = axum::Router::new()
        .route("/tenant/oauth2/v2.0/token", post(token))
        .fallback(|| async { StatusCode::NOT_FOUND })
        .with_state(tokens.clone());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    struct Stop(tokio::task::JoinHandle<()>);
    impl Drop for Stop {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let _stop = Stop(task);
    let root = Scratch::new();
    let assertion = root.0.join("assertion");
    std::fs::write(&assertion, "synthetic-federated-assertion").unwrap();
    let values = [
        ("PUSH_ATTACHMENT_STORE_URL", "az://container".to_owned()),
        ("PUSH_ATTACHMENT_STORE_AZURE_ACCOUNT", "account".to_owned()),
        ("PUSH_ATTACHMENT_STORE_AZURE_ENDPOINT", endpoint.clone()),
        ("PUSH_ATTACHMENT_STORE_ALLOW_HTTP", "true".to_owned()),
        ("AZURE_AUTHORITY_HOST", format!("{endpoint}/")),
        ("AZURE_CLIENT_ID", "client".to_owned()),
        ("AZURE_TENANT_ID", "tenant".to_owned()),
        (
            "AZURE_FEDERATED_TOKEN_FILE",
            assertion.to_str().unwrap().to_owned(),
        ),
    ];
    let lookup = |key: &str| {
        values
            .iter()
            .find(|(name, _)| *name == key)
            .map(|(_, value)| value.clone())
    };
    let store = BlobConfig::from_lookup(&lookup)
        .unwrap()
        .build()
        .await
        .unwrap();
    let read = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        store.get(AttachmentId::new(), None),
    )
    .await;
    assert_eq!(
        tokens.load(Ordering::SeqCst),
        1,
        "token exchange must use the configured authority"
    );
    assert!(read.unwrap().unwrap().is_none());
}

#[tokio::test]
async fn required_store_env_names_and_embedded_prefixes_are_supported() {
    let values = [
        ("PUSH_ATTACHMENT_STORE_URL", "s3://bucket/nested/root"),
        ("PUSH_ATTACHMENT_STORE_PREFIX", "nested/root"),
        ("PUSH_ATTACHMENT_STORE_S3_REGION", "us-east-1"),
        (
            "PUSH_ATTACHMENT_STORE_S3_ENDPOINT",
            "http://minio.namespace.svc",
        ),
        ("PUSH_ATTACHMENT_STORE_ALLOW_HTTP", "true"),
        ("PUSH_ATTACHMENT_STORE_S3_PATH_STYLE", "true"),
    ];
    let lookup = |key: &str| {
        values
            .iter()
            .find(|(name, _)| *name == key)
            .map(|(_, value)| value.to_string())
    };
    BlobConfig::from_lookup(&lookup)
        .unwrap()
        .build()
        .await
        .unwrap();
    assert!(BlobConfig::from_url("s3://bucket/nested/root", "inconsistent").is_err());
    BlobConfig::from_url("s3://bucket/nested/root", "")
        .unwrap()
        .build()
        .await
        .unwrap();
    let azure = |key: &str| match key {
        "PUSH_ATTACHMENT_STORE_URL" => Some("azure://container/nested/root".into()),
        "PUSH_ATTACHMENT_STORE_AZURE_ACCOUNT" => Some("account".into()),
        "PUSH_ATTACHMENT_STORE_AZURE_ENDPOINT" => Some("https://private.example.invalid".into()),
        _ => None,
    };
    BlobConfig::from_lookup(&azure)
        .unwrap()
        .build()
        .await
        .unwrap();
}

#[tokio::test]
async fn dyn_blob_store_can_repair_abandoned_staging() {
    use bytes::Bytes;
    use chrono::{Duration, Utc};
    use object_store::{ObjectStoreExt, memory::InMemory, path::Path};
    use push_blob::provider::{ObjectBlobStore, STAGING_PREFIX};
    use std::sync::Arc;
    let backend = Arc::new(InMemory::new());
    let staged = Path::from(format!("{STAGING_PREFIX}/{}", uuid::Uuid::new_v4()));
    backend
        .put(&staged, Bytes::from_static(b"orphan").into())
        .await
        .unwrap();
    let store: Arc<dyn BlobStore> = Arc::new(ObjectBlobStore::new(backend.clone()));
    assert_eq!(
        store
            .cleanup_staging(Utc::now() + Duration::seconds(1), 1)
            .await
            .unwrap(),
        1
    );
    assert!(backend.head(&staged).await.is_err());
}

#[tokio::test]
async fn gcp_workload_identity_file_discovery_is_lazy() {
    let lookup = |key: &str| match key {
        "PUSH_ATTACHMENT_STORE_URL" => Some("gs://bucket/prefix".into()),
        "GOOGLE_APPLICATION_CREDENTIALS" => {
            Some("mounted-only-in-runtime-external-account.json".into())
        }
        _ => None,
    };
    let builder = BlobConfig::from_lookup(&lookup).unwrap();
    assert!(!format!("{builder:?}").contains("mounted"));
    // Building must not open the ADC file or perform metadata/token HTTP requests.
    builder.build().await.unwrap();
}
