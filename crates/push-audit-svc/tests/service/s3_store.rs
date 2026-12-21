//! S3 stores reached through their options: a fake S3 endpoint that records each request,
//! and MinIO with S3 Object Lock when its image is at hand.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::IntoResponse;
use base64::Engine;
use push_audit_svc::sink::{self, S3Options};
use sha2::{Digest, Sha256};

/// A request as the fake endpoint saw it.
#[derive(Clone, Debug)]
struct Seen {
    method: Method,
    path: String,
    headers: HeaderMap,
}

/// Serves every request with an empty success and keeps what it saw.
async fn fake_s3() -> (String, Arc<Mutex<Vec<Seen>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let kept = seen.clone();
    let app = Router::new().fallback(move |method: Method, uri: Uri, headers: HeaderMap| {
        let kept = kept.clone();
        async move {
            let path = uri.path().to_string();
            kept.lock().unwrap().push(Seen {
                method,
                path,
                headers,
            });
            (StatusCode::OK, [("etag", "\"fake\"")]).into_response()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    (format!("http://{address}"), seen)
}

/// Credential files of a disposable endpoint.
pub fn credential_files(
    folder: &std::path::Path,
    access: &str,
    secret: &str,
) -> Option<(
    std::path::PathBuf,
    std::path::PathBuf,
    Option<std::path::PathBuf>,
)> {
    let (access_file, secret_file) = (folder.join("access"), folder.join("secret"));
    std::fs::write(&access_file, access).unwrap();
    std::fs::write(&secret_file, secret).unwrap();
    Some((access_file, secret_file, None))
}

#[tokio::test]
async fn an_object_goes_path_style_to_the_endpoint_with_its_sha256_in_the_region() {
    let (endpoint, seen) = fake_s3().await;
    let folder = tempfile::tempdir().unwrap();
    let options = S3Options {
        endpoint: Some(endpoint),
        region: Some("eu-central-1".into()),
        credentials: credential_files(folder.path(), "fake-access", "fake-secret"),
        ..S3Options::default()
    };

    let store = sink::open("s3://trail/archive", &options).await.unwrap();
    store
        .create("days/0/object", b"sealed bytes".to_vec())
        .await
        .unwrap();

    let seen = seen.lock().unwrap().clone();
    let put = seen.iter().find(|seen| seen.method == Method::PUT).unwrap();
    assert_eq!(put.path, "/trail/archive/days/0/object");
    let header = |name: &str| put.headers.get(name).unwrap().to_str().unwrap().to_string();
    let digest = Sha256::digest(b"sealed bytes");
    assert_eq!(
        header("x-amz-checksum-sha256"),
        base64::engine::general_purpose::STANDARD.encode(digest)
    );
    assert_eq!(header("if-none-match"), "*");
    assert!(header("authorization").contains("/eu-central-1/s3/aws4_request"));
}

#[tokio::test]
async fn plain_http_to_another_host_needs_the_option() {
    let options = S3Options {
        endpoint: Some("http://minio.example.invalid".into()),
        ..S3Options::default()
    };
    assert!(sink::open("s3://trail/archive", &options).await.is_err());

    let allowed = S3Options {
        allow_http: true,
        ..options
    };
    assert!(sink::open("s3://trail/archive", &allowed).await.is_ok());
}
