use super::*;
use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::IntoResponse,
};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::json;
use std::{collections::VecDeque, sync::Mutex};

struct Expected {
    method: &'static str,
    path: String,
    body: Option<Value>,
    status: u16,
    response: Value,
    auth: &'static str,
}

struct Server {
    endpoint: String,
    queue: Arc<Mutex<VecDeque<Expected>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Server {
    async fn start() -> Self {
        async fn handler(
            State(queue): State<Arc<Mutex<VecDeque<Expected>>>>,
            method: Method,
            uri: Uri,
            headers: HeaderMap,
            body: Bytes,
        ) -> impl IntoResponse {
            let expected = queue
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected HTTP call");
            assert_eq!(method.as_str(), expected.method);
            assert_eq!(uri.to_string(), expected.path);
            let auth = headers["authorization"].to_str().unwrap();
            if expected.auth == "AWS4" {
                assert!(auth.starts_with("AWS4-HMAC-SHA256 Credential=test-access/"));
                assert!(auth.contains("/kms/aws4_request"));
                assert_eq!(headers["x-amz-security-token"], "test-session");
            } else {
                assert_eq!(auth, expected.auth);
            }
            if let Some(expected) = expected.body {
                assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), expected);
            }
            (
                StatusCode::from_u16(expected.status).unwrap(),
                axum::Json(expected.response),
            )
        }
        let queue = Arc::new(Mutex::new(VecDeque::new()));
        let app = axum::Router::new()
            .fallback(handler)
            .with_state(queue.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            endpoint,
            queue,
            task,
        }
    }

    fn push(
        &self,
        method: &'static str,
        path: &str,
        body: Option<Value>,
        status: u16,
        response: Value,
        auth: &'static str,
    ) {
        self.queue.lock().unwrap().push_back(Expected {
            method,
            path: path.into(),
            body,
            status,
            response,
            auth,
        });
    }

    fn done(&self) {
        assert!(
            self.queue.lock().unwrap().is_empty(),
            "expected requests not made"
        );
    }
}

struct AzureToken;
#[async_trait]
impl push_credentials::TokenSource for AzureToken {
    async fn fetch(
        &self,
        scope: &str,
    ) -> Result<push_credentials::AccessToken, push_credentials::TokenError> {
        assert_eq!(scope, "https://vault.azure.net/.default");
        Ok(push_credentials::AccessToken::new(
            "test-bearer-secret",
            Duration::from_secs(3600),
        ))
    }
}

fn azure_properties(id: &str, bits: usize, ops: &[&str]) -> Value {
    let mut modulus = vec![0; bits / 8];
    modulus[0] = 128;
    json!({"key": {"kid":id,"kty":"RSA","key_ops":ops,"n": URL_SAFE_NO_PAD.encode(modulus)}, "attributes":{"enabled":true}})
}

async fn azure_key(server: &Server, floor: usize) -> DomainResult<azure::Azure> {
    azure::Azure::new(
        format!("{}/keys/k", server.endpoint),
        Arc::new(AzureToken),
        floor,
        http_client()?,
    )
    .await
}

#[tokio::test]
async fn invalid_provider_and_rsa_floor_are_redacted_configuration_errors() {
    let bad_provider = build(&|name| match name {
        "PUSH_ATTACHMENT_KEY_PROVIDER" => Some("secret-invalid-provider".into()),
        _ => None,
    })
    .await;
    assert!(bad_provider.is_err());
    assert!(
        !bad_provider
            .err()
            .unwrap()
            .to_string()
            .contains("secret-invalid-provider")
    );
    let bad_floor = build(&|name| match name {
        "PUSH_ATTACHMENT_KEY_PROVIDER" => Some("azure".into()),
        "PUSH_ATTACHMENT_KEY_ID" => Some("https://example.vault.azure.net/keys/k".into()),
        "PUSH_ATTACHMENT_KEK_MIN_RSA_BITS" => Some("3072".into()),
        _ => None,
    })
    .await;
    assert!(bad_floor.is_err());
}

#[tokio::test]
async fn azure_rejects_small_rsa_and_missing_key_operations() {
    for (bits, ops) in [
        (2048, vec!["wrapKey", "unwrapKey"]),
        (3072, vec!["wrapKey", "unwrapKey"]),
        (4096, vec!["wrapKey"]),
    ] {
        let server = Server::start().await;
        server.push(
            "GET",
            "/keys/k?api-version=7.4",
            None,
            200,
            azure_properties(&format!("{}/keys/k/v1", server.endpoint), bits, &ops),
            "Bearer test-bearer-secret",
        );
        assert!(azure_key(&server, 4096).await.is_err());
        server.done();
    }
}

#[tokio::test]
async fn azure_validates_current_version_rotation_and_roundtrips_4096_rsa() {
    let server = Server::start().await;
    let id = |v| format!("{}/keys/k/{v}", server.endpoint);
    for v in ["v1", "v2"] {
        server.push(
            "GET",
            "/keys/k?api-version=7.4",
            None,
            200,
            azure_properties(&id(v), 4096, &["wrapKey", "unwrapKey"]),
            "Bearer test-bearer-secret",
        );
    }
    server.push(
        "POST",
        "/keys/k/v2/wrapkey?api-version=7.4",
        Some(json!({"alg":"RSA-OAEP-256","value":URL_SAFE_NO_PAD.encode([9;32])})),
        200,
        json!({"kid":id("v2"),"value":URL_SAFE_NO_PAD.encode([3;512])}),
        "Bearer test-bearer-secret",
    );
    server.push(
        "POST",
        "/keys/k/v2/unwrapkey?api-version=7.4",
        Some(json!({"alg":"RSA-OAEP-256","value":URL_SAFE_NO_PAD.encode([3;512])})),
        200,
        json!({"kid":id("v2"),"value":URL_SAFE_NO_PAD.encode([9;32])}),
        "Bearer test-bearer-secret",
    );
    server.push(
        "GET",
        "/keys/k?api-version=7.4",
        None,
        200,
        azure_properties(&id("v3"), 3072, &["wrapKey", "unwrapKey"]),
        "Bearer test-bearer-secret",
    );
    let wrapper = azure_key(&server, 4096).await.unwrap();
    let wrapped = wrapper.wrap(&Zeroizing::new([9; 32])).await.unwrap();
    assert_eq!(wrapped.key_id, id("v2"));
    assert_eq!(wrapped.algorithm, "RSA-OAEP-256");
    assert_eq!(*wrapper.unwrap(&wrapped).await.unwrap(), [9; 32]);
    assert!(wrapper.wrap(&Zeroizing::new([9; 32])).await.is_err());
    server.done();
}

#[tokio::test]
async fn azure_read_properties_permission_failure_is_clear_and_redacted() {
    let server = Server::start().await;
    server.push(
        "GET",
        "/keys/k?api-version=7.4",
        None,
        403,
        json!({"error":"sensitive-provider-body"}),
        "Bearer test-bearer-secret",
    );
    let error = azure_key(&server, 4096).await.err().unwrap().to_string();
    assert!(error.contains("read-properties"));
    assert!(!error.contains("sensitive-provider-body"));
    assert!(!error.contains("test-bearer-secret"));
    server.done();
}

const AWS_ARN: &str = "arn:aws:kms:eu-west-1:123456789012:key/12345678-1234-1234-1234-123456789012";

async fn aws_config_for(server: &Server) -> aws_types::SdkConfig {
    aws_config::defaults(aws_config::BehaviorVersion::latest())
        .region(aws_types::region::Region::new("eu-west-1"))
        .credentials_provider(aws_sdk_kms::config::Credentials::new(
            "test-access",
            "test-secret",
            Some("test-session".into()),
            None,
            "test",
        ))
        .endpoint_url(&server.endpoint)
        .retry_config(aws_sdk_kms::config::retry::RetryConfig::disabled())
        .load()
        .await
}

fn aws_metadata(spec: &str) -> Value {
    json!({"KeyMetadata":{"KeyId":"12345678-1234-1234-1234-123456789012","Arn":AWS_ARN,"Enabled":true,"KeyUsage":"ENCRYPT_DECRYPT","KeyState":"Enabled","KeySpec":spec,"EncryptionAlgorithms":["SYMMETRIC_DEFAULT"]}})
}

#[tokio::test]
async fn aws_sdk_signs_requests_pins_arn_and_redacts_service_errors() {
    let server = Server::start().await;
    server.push(
        "POST",
        "/",
        Some(json!({"KeyId":"alias/current"})),
        200,
        aws_metadata("SYMMETRIC_DEFAULT"),
        "AWS4",
    );
    server.push("POST","/",Some(json!({"KeyId":AWS_ARN,"Plaintext":STANDARD.encode([9;32]),"EncryptionAlgorithm":"SYMMETRIC_DEFAULT"})),200,
        json!({"KeyId":AWS_ARN,"CiphertextBlob":STANDARD.encode([3;64]),"EncryptionAlgorithm":"SYMMETRIC_DEFAULT"}),"AWS4");
    server.push("POST","/",Some(json!({"KeyId":AWS_ARN,"CiphertextBlob":STANDARD.encode([3;64]),"EncryptionAlgorithm":"SYMMETRIC_DEFAULT"})),200,
        json!({"KeyId":AWS_ARN,"Plaintext":STANDARD.encode([9;32]),"EncryptionAlgorithm":"SYMMETRIC_DEFAULT"}),"AWS4");
    server.push(
        "POST",
        "/",
        None,
        403,
        json!({"__type":"AccessDeniedException","message":"sensitive-provider-body"}),
        "AWS4",
    );
    let wrapper = aws::Aws::new("alias/current".into(), aws_config_for(&server).await)
        .await
        .unwrap();
    let wrapped = wrapper.wrap(&Zeroizing::new([9; 32])).await.unwrap();
    assert_eq!(wrapped.key_id, AWS_ARN);
    assert_eq!(*wrapper.unwrap(&wrapped).await.unwrap(), [9; 32]);
    let error = wrapper
        .wrap(&Zeroizing::new([9; 32]))
        .await
        .unwrap_err()
        .to_string();
    assert!(!error.contains("sensitive-provider-body"));
    let mut untrusted = wrapped;
    untrusted.key_id.push_str("evil");
    assert!(wrapper.unwrap(&untrusted).await.is_err());
    server.done();
}

#[tokio::test]
async fn aws_refuses_asymmetric_keys_at_startup() {
    let server = Server::start().await;
    server.push("POST", "/", None, 200, aws_metadata("RSA_4096"), "AWS4");
    assert!(
        aws::Aws::new("alias/current".into(), aws_config_for(&server).await)
            .await
            .is_err()
    );
    server.done();
}

#[derive(Debug)]
struct GoogleToken;
#[async_trait]
impl google_cloud_token::TokenSource for GoogleToken {
    async fn token(&self) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        Ok("Bearer test-google-secret".into())
    }
}

const GCP_KEY: &str = "projects/p/locations/l/keyRings/r/cryptoKeys/k";
fn gcp_version(version: &str) -> String {
    format!("{GCP_KEY}/cryptoKeyVersions/{version}")
}

#[tokio::test]
async fn gcp_adc_bearer_requests_persist_and_validate_rotated_symmetric_versions() {
    let server = Server::start().await;
    let key_path = format!("/v1/{GCP_KEY}");
    server.push(
        "GET",
        &key_path,
        None,
        200,
        json!({"name":GCP_KEY,"purpose":"ENCRYPT_DECRYPT","primary":{"name":gcp_version("1")}}),
        "Bearer test-google-secret",
    );
    server.push("GET",&format!("/v1/{}",gcp_version("1")),None,200,json!({"name":gcp_version("1"),"algorithm":"GOOGLE_SYMMETRIC_ENCRYPTION","state":"ENABLED"}),"Bearer test-google-secret");
    server.push(
        "GET",
        &key_path,
        None,
        200,
        json!({"name":GCP_KEY,"purpose":"ENCRYPT_DECRYPT","primary":{"name":gcp_version("2")}}),
        "Bearer test-google-secret",
    );
    server.push("GET",&format!("/v1/{}",gcp_version("2")),None,200,json!({"name":gcp_version("2"),"algorithm":"GOOGLE_SYMMETRIC_ENCRYPTION","state":"ENABLED"}),"Bearer test-google-secret");
    server.push("POST",&format!("/v1/{}:encrypt",gcp_version("2")),Some(json!({"plaintext":STANDARD.encode([9;32]),"additionalAuthenticatedData":STANDARD.encode(gcp_version("2"))})),200,
        json!({"name":gcp_version("2"),"ciphertext":STANDARD.encode([3;64])}),"Bearer test-google-secret");
    server.push("POST",&format!("{key_path}:decrypt"),Some(json!({"ciphertext":STANDARD.encode([3;64]),"additionalAuthenticatedData":STANDARD.encode(gcp_version("2"))})),200,
        json!({"plaintext":STANDARD.encode([9;32])}),"Bearer test-google-secret");
    let wrapper = gcp::Gcp::new_at(
        GCP_KEY.into(),
        Arc::new(GoogleToken),
        http_client().unwrap(),
        server.endpoint.clone(),
    )
    .await
    .unwrap();
    let wrapped = wrapper.wrap(&Zeroizing::new([9; 32])).await.unwrap();
    assert_eq!(wrapped.key_id, gcp_version("2"));
    assert_eq!(*wrapper.unwrap(&wrapped).await.unwrap(), [9; 32]);
    let mut untrusted = wrapped;
    untrusted.key_id = format!("{GCP_KEY}-evil/cryptoKeyVersions/2");
    assert!(wrapper.unwrap(&untrusted).await.is_err());
    server.done();
}

#[tokio::test]
async fn gcp_refuses_wrong_algorithm_and_redacts_permission_denial() {
    for denied in [false, true] {
        let server = Server::start().await;
        server.push("GET",&format!("/v1/{GCP_KEY}"),None,if denied {403} else {200},
            if denied {json!({"error":"sensitive-provider-body"})} else {json!({"name":GCP_KEY,"purpose":"ENCRYPT_DECRYPT","primary":{"name":gcp_version("1")}})},"Bearer test-google-secret");
        if !denied {
            server.push("GET",&format!("/v1/{}",gcp_version("1")),None,200,json!({"name":gcp_version("1"),"algorithm":"RSA_SIGN_PSS_4096_SHA256","state":"ENABLED"}),"Bearer test-google-secret");
        }
        let error = gcp::Gcp::new_at(
            GCP_KEY.into(),
            Arc::new(GoogleToken),
            http_client().unwrap(),
            server.endpoint.clone(),
        )
        .await
        .err()
        .unwrap()
        .to_string();
        assert!(!error.contains("sensitive-provider-body"));
        assert!(!error.contains("test-google-secret"));
        server.done();
    }
}

#[tokio::test]
async fn explicit_google_adc_file_errors_are_redacted() {
    let error = gcp_token_source_from_file(Some(std::path::Path::new(
        "missing-sensitive-adc-file.json",
    )))
    .await
    .err()
    .unwrap()
    .to_string();
    assert!(error.contains("application-default credentials"));
    assert!(!error.contains("missing-sensitive-adc-file"));
}
