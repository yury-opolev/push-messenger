//! MinIO with S3 Object Lock: a bucket whose default retention is in compliance mode takes the
//! objects that push-audit writes, each with its SHA-256, and passes the lock check. Buckets
//! without that lock fail it. The image `push-minio-smoke` is built from
//! `deploy/docker/minio-smoke.Dockerfile`. Without it, or without Docker, the test says so and
//! passes, unless `PUSH_TEST_REQUIRE_MINIO=1` asks for MinIO, as CI does. MinIO shows only the
//! S3 interface; it proves no provider's WORM storage.

use std::time::{Duration, SystemTime};

use aws_credential_types::Credentials;
use aws_sigv4::http_request::{
    PayloadChecksumKind, SignableBody, SignableRequest, SigningSettings, sign,
};
use aws_sigv4::sign::v4;
use base64::Engine;
use md5::Md5;
use push_audit::record::Timestamp;
use push_audit_svc::lock_probe::canary::Shortfall;
use push_audit_svc::lock_probe::{self, Backend, Demand, LockError};
use push_audit_svc::sink::{self, S3Options, SinkError};
use sha2::{Digest, Sha256};
use testcontainers_modules::testcontainers::core::{IntoContainerPort, Mount, WaitFor};
use testcontainers_modules::testcontainers::runners::AsyncRunner;
use testcontainers_modules::testcontainers::{ContainerAsync, GenericImage, ImageExt};

use crate::s3_store::credential_files;

/// Set to `1` where MinIO must run, so a failed start fails the test.
const REQUIRE_MINIO: &str = "PUSH_TEST_REQUIRE_MINIO";
const ACCESS: &str = "audit-access";
const SECRET: &str = "audit-secret-key";

/// The Object Lock settings of a bucket whose default retention is `days` in `mode`.
fn lock(mode: &str, days: u32) -> String {
    format!(
        "<ObjectLockConfiguration xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">\
         <ObjectLockEnabled>Enabled</ObjectLockEnabled><Rule><DefaultRetention>\
         <Mode>{mode}</Mode><Days>{days}</Days></DefaultRetention></Rule></ObjectLockConfiguration>"
    )
}

/// MinIO on a free port, or `None` when Docker or the image is not at hand.
async fn minio() -> Option<(ContainerAsync<GenericImage>, String)> {
    let started = GenericImage::new("push-minio-smoke", "latest")
        .with_exposed_port(9000.tcp())
        .with_wait_for(WaitFor::Nothing)
        .with_mount(Mount::tmpfs_mount("/data"))
        .with_env_var("MINIO_ROOT_USER", ACCESS)
        .with_env_var("MINIO_ROOT_PASSWORD", SECRET)
        .with_cmd(["server", "/data"])
        .start()
        .await;
    let container = match started {
        Ok(container) => container,
        Err(error) if std::env::var(REQUIRE_MINIO).as_deref() == Ok("1") => {
            panic!("{REQUIRE_MINIO}=1, but MinIO (push-minio-smoke) cannot start: {error}")
        }
        Err(error) => {
            eprintln!("skipped: MinIO (push-minio-smoke) cannot start here: {error}");
            return None;
        }
    };
    let port = container.get_host_port_ipv4(9000).await.unwrap();
    let endpoint = format!("http://127.0.0.1:{port}");
    for _ in 0..100 {
        let health = reqwest::get(format!("{endpoint}/minio/health/ready")).await;
        if health.is_ok_and(|response| response.status().is_success()) {
            return Some((container, endpoint));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    panic!("MinIO did not become ready");
}

/// A request signed with MinIO's root credentials.
async fn signed(
    endpoint: &str,
    method: &str,
    path: &str,
    headers: &[(&str, String)],
    body: &[u8],
) -> reqwest::Response {
    let url = format!("{endpoint}{path}");
    let identity = Credentials::new(ACCESS, SECRET, None, None, "minio").into();
    let mut settings = SigningSettings::default();
    settings.payload_checksum_kind = PayloadChecksumKind::XAmzSha256;
    let params = v4::SigningParams::builder()
        .identity(&identity)
        .region("us-east-1")
        .name("s3")
        .time(SystemTime::now())
        .settings(settings)
        .build()
        .unwrap()
        .into();
    let pairs = headers.iter().map(|(name, value)| (*name, value.as_str()));
    let signable = SignableRequest::new(method, &url, pairs, SignableBody::Bytes(body)).unwrap();
    let (instructions, _) = sign(signable, &params).unwrap().into_parts();
    let mut request = reqwest::Client::new()
        .request(method.parse().unwrap(), &url)
        .body(body.to_vec());
    for (name, value) in headers {
        request = request.header(*name, value);
    }
    for (name, value) in instructions.headers() {
        request = request.header(name, value);
    }
    request.send().await.unwrap()
}

/// Creates `bucket`, with Object Lock and the default retention `rule` when there is one.
async fn bucket(endpoint: &str, bucket: &str, rule: Option<String>) {
    let lock = [("x-amz-bucket-object-lock-enabled", "true".into())];
    let headers = if rule.is_some() { &lock[..] } else { &[] };
    let created = signed(endpoint, "PUT", &format!("/{bucket}"), headers, b"").await;
    assert!(created.status().is_success(), "{}", created.status());
    let Some(rule) = rule else {
        return;
    };
    let md5 = base64::engine::general_purpose::STANDARD.encode(Md5::digest(&rule));
    let path = format!("/{bucket}?object-lock");
    let locked = signed(
        endpoint,
        "PUT",
        &path,
        &[("content-md5", md5)],
        rule.as_bytes(),
    )
    .await;
    assert!(locked.status().is_success(), "{}", locked.status());
}

async fn locked_bucket(endpoint: &str) {
    bucket(endpoint, "trail", Some(lock("COMPLIANCE", 1))).await;
}

fn options(endpoint: &str, folder: &std::path::Path) -> S3Options {
    S3Options {
        endpoint: Some(endpoint.into()),
        credentials: credential_files(folder, ACCESS, SECRET),
        ..S3Options::default()
    }
}

/// The lock check of the archive at `url`, for a retention of `days`.
async fn verified(
    url: &str,
    options: &S3Options,
    days: i64,
) -> Result<(Backend, Option<String>), LockError> {
    let store = sink::open_archive(url, options).await.unwrap();
    let demand = Demand {
        unlocked_override: false,
        days,
        now: Timestamp(chrono::Utc::now()),
        legal_hold: false,
    };
    lock_probe::verify(&store, url, demand).await
}

#[tokio::test]
async fn a_bucket_with_object_lock_takes_objects_with_their_sha256() {
    let Some((_container, endpoint)) = minio().await else {
        return;
    };
    locked_bucket(&endpoint).await;
    let folder = tempfile::tempdir().unwrap();
    let options = options(&endpoint, folder.path());

    let store = sink::open("s3://trail/archive", &options).await.unwrap();
    store.create("days/0/a", b"kept".to_vec()).await.unwrap();
    let again = store.create("days/0/a", b"other".to_vec()).await;

    assert!(matches!(again, Err(SinkError::Exists(_))), "{again:?}");
    assert_eq!(
        store.read("days/0/a").await.unwrap().unwrap().as_ref(),
        b"kept"
    );
    let head = signed(
        &endpoint,
        "HEAD",
        "/trail/archive/days/0/a",
        &[("x-amz-checksum-mode", "ENABLED".into())],
        b"",
    )
    .await;
    let stored = head.headers().get("x-amz-checksum-sha256").unwrap();
    let expected = base64::engine::general_purpose::STANDARD.encode(Sha256::digest(b"kept"));
    assert_eq!(stored.to_str().unwrap(), expected);
    assert_eq!(
        head.headers().get("x-amz-object-lock-mode").unwrap(),
        "COMPLIANCE"
    );
    let archive = sink::open_archive("s3://trail/archive", &options)
        .await
        .unwrap();
    let required = archive.clone().requiring_lock(1).attempt();
    required.read("days/0/a").await.unwrap();
    required.sync("days/0/a").await.unwrap();
    let longer = archive.requiring_lock(2).attempt();
    longer.read("days/0/a").await.unwrap();
    longer.sync("days/0/a").await.unwrap();
    let head = signed(&endpoint, "HEAD", "/trail/archive/days/0/a", &[], b"").await;
    let until = head.headers()["x-amz-object-lock-retain-until-date"]
        .to_str()
        .unwrap();
    let until: chrono::DateTime<chrono::Utc> = until.parse().unwrap();
    assert!(
        until > chrono::Utc::now() + chrono::Duration::days(1),
        "{until}"
    );
}

#[tokio::test]
async fn only_a_bucket_locked_in_compliance_mode_for_the_retention_passes_the_lock_check() {
    let Some((_container, endpoint)) = minio().await else {
        return;
    };
    locked_bucket(&endpoint).await;
    bucket(&endpoint, "governed", Some(lock("GOVERNANCE", 1))).await;
    bucket(&endpoint, "plain", None).await;
    let folder = tempfile::tempdir().unwrap();
    let options = options(&endpoint, folder.path());

    let (backend, probe) = verified("s3://trail/archive", &options, 1).await.unwrap();
    let short = verified("s3://trail/archive", &options, 2)
        .await
        .unwrap_err();
    let governed = verified("s3://governed/archive", &options, 1)
        .await
        .unwrap_err();
    let plain = verified("s3://plain/archive", &options, 1)
        .await
        .unwrap_err();

    assert_eq!(backend, Backend::S3);
    assert!(probe.unwrap().starts_with("lock-probe/"));
    assert!(
        matches!(
            short,
            LockError::Shortfall(Shortfall::Short { kept: 1, needed: 2 }, _)
        ),
        "{short}"
    );
    assert!(
        matches!(governed, LockError::Shortfall(Shortfall::Mode(_), _)),
        "{governed}"
    );
    assert!(
        matches!(plain, LockError::Shortfall(Shortfall::NotEnabled, _)),
        "{plain}"
    );
}

#[tokio::test]
async fn a_delete_marker_does_not_hide_an_archive_object_from_the_reader() {
    let Some((_container, endpoint)) = minio().await else {
        return;
    };
    locked_bucket(&endpoint).await;
    let folder = tempfile::tempdir().unwrap();
    let store = sink::open_archive("s3://trail/archive", &options(&endpoint, folder.path()))
        .await
        .unwrap();
    store.create("days/0/a", b"kept".to_vec()).await.unwrap();
    store
        .create("days/0/b", b"also kept".to_vec())
        .await
        .unwrap();

    store.delete("days/0/a").await.unwrap();

    let hidden = store.read("days/0/a").await;
    assert!(matches!(hidden, Err(SinkError::Hidden(_))), "{hidden:?}");
    assert_eq!(
        store.read("days/0/b").await.unwrap().unwrap().as_ref(),
        b"also kept"
    );
    assert_eq!(
        store.list("days/0").await.unwrap(),
        ["days/0/a", "days/0/b"]
    );
}
