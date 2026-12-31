use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use push_proto::internal::v1::directory_server::{self, DirectoryServer};
use push_proto::internal::v1::{VisibleUsersRequest, VisibleUsersResponse};
use sqlx::PgPool;
use tokio::net::TcpListener;
use tokio_stream::wrappers::TcpListenerStream;
use tower::ServiceExt;
use uuid::Uuid;

use super::*;
use crate::admin::{AdminApi, admin_router};
use crate::directory::{Directory, GrpcDirectory, message_svc_with_bearer};
use crate::error::AuthError;
use crate::limits::{Limits, MemoryCounter};
use crate::links::{LinkClaims, Purpose};
use crate::service::{Auth, SignIn, unix_now};
use crate::turn::{IceServer, IceServers, Turn, rest_credential};

/// base64 of 32 bytes of 0x07 and 0x0b (signing), 0x09 and 0x0d (links).
const SIGNING_A: &str = "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc=";
const SIGNING_B: &str = "CwsLCwsLCwsLCwsLCwsLCwsLCwsLCwsLCwsLCwsLCws=";
const LINK_A: &str = "CQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQk=";
const LINK_B: &str = "DQ0NDQ0NDQ0NDQ0NDQ0NDQ0NDQ0NDQ0NDQ0NDQ0NDQ0=";
const ADMIN_A: &str = "admin-token-a-0123456789-abcdefghijklmn";
const ADMIN_B: &str = "admin-token-b-0123456789-abcdefghijklmn";
const ADMIN_C: &str = "admin-token-c-0123456789-abcdefghijklmn";
const ADMIN_D: &str = "admin-token-d-0123456789-abcdefghijklmn";
const DIRECTORY_A: &str = "directory-token-a-0123456789-abcdefghij";
const DIRECTORY_B: &str = "directory-token-b-0123456789-abcdefghij";
const TURN_A: &str = "turn-shared-secret-a-0123456789";
const TURN_B: &str = "turn-shared-secret-b-0123456789";
const AUDIENCE: &str = "wss://api.example.com/v1/socket";

/// Secret files in a directory of the test's own under `target/`, removed on drop.
struct Files {
    directory: PathBuf,
}

impl Files {
    fn new(test: &str) -> Self {
        let directory =
            PathBuf::from("target").join(format!("auth-reload-{test}-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        Self { directory }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.directory.join(name)
    }

    /// Writes `value` with the line break a mounted file may end with.
    fn write(&self, name: &str, value: &str) {
        std::fs::write(self.path(name), format!("{value}\n")).unwrap();
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

/// A reload configuration: `secrets` written to their files, `extra` set directly.
fn configure(files: &Files, secrets: &[(&str, &str)], extra: &[(&str, &str)]) -> Config {
    let mut variables: HashMap<String, String> = [
        ("PUSH_DATABASE_URL", "postgres://user:hunter2@db/push_auth"),
        ("PUSH_REDIS_URL", "redis://:hunter2@redis:6379"),
        ("PUSH_AUTH_PUBLIC_URL", "https://api.example.com"),
        ("PUSH_AUTH_TOKEN_AUDIENCE", AUDIENCE),
        ("PUSH_SECRET_RELOAD", "true"),
    ]
    .iter()
    .chain(extra)
    .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
    .collect();
    for (name, value) in secrets {
        files.write(name, value);
        variables.insert(
            format!("{name}_FILE"),
            files.path(name).to_str().unwrap().to_owned(),
        );
    }
    Config::from_lookup(|name| variables.get(name).cloned()).unwrap()
}

/// The signing, link and admin pairs, with overlap.
const OVERLAP: [(&str, &str); 6] = [
    ("PUSH_AUTH_SIGNING_KEY", SIGNING_A),
    ("PUSH_AUTH_SIGNING_KEY_SECONDARY", SIGNING_B),
    ("PUSH_AUTH_LINK_KEY", LINK_A),
    ("PUSH_AUTH_LINK_KEY_SECONDARY", LINK_B),
    ("PUSH_AUTH_ADMIN_TOKEN", ADMIN_A),
    ("PUSH_AUTH_ADMIN_TOKEN_SECONDARY", ADMIN_B),
];

fn watched(config: &Config) -> (SecretReloader, Secrets) {
    let reloader = SecretReloader::new(config.reload.clone());
    let secrets = Secrets::watch(config, &reloader).unwrap();
    (reloader, secrets)
}

/// A pool that is never connected.
fn no_database() -> PgPool {
    PgPool::connect_lazy("postgres://nobody:nothing@127.0.0.1:1/none").unwrap()
}

fn kid(seed: u8) -> String {
    AccessTokens::from_seed(&[seed; 32], AUDIENCE)
        .unwrap()
        .kid()
        .to_owned()
}

fn published_kids(auth: &Auth) -> Vec<String> {
    auth.tokens().jwks()["keys"]
        .as_array()
        .unwrap()
        .iter()
        .map(|key| key["kid"].as_str().unwrap().to_owned())
        .collect()
}

fn link_claims(user: Uuid) -> LinkClaims {
    LinkClaims {
        sub: user,
        purpose: Purpose::Verify,
        exp: unix_now() + 600,
        email: Some("alice@example.com".to_owned()),
        pw: None,
        xid: None,
        sx: None,
        so: None,
    }
}

#[tokio::test]
async fn auth_signs_with_the_new_key_after_the_files_flip() {
    let files = Files::new("signing");
    let config = configure(&files, &OVERLAP, &[("PUSH_SECRET_OVERLAP", "true")]);
    let (reloader, secrets) = watched(&config);
    let auth = crate::tests::service(no_database(), SignIn::default())
        .with_reloadable_tokens(secrets.tokens.clone())
        .with_reloadable_links(secrets.links.clone());
    let (user, device, now) = (Uuid::now_v7(), Uuid::now_v7(), unix_now());
    assert_eq!(auth.tokens().kid(), kid(7));
    assert_eq!(published_kids(&auth), [kid(7), kid(0x0b)]);
    let (from_a, _) = auth.tokens().issue(user, device, now);
    let link_from_a = auth.link_signer().sign(&link_claims(user));

    // The rotation promotes the standby: B signs, A stands by.
    files.write("PUSH_AUTH_SIGNING_KEY", SIGNING_B);
    files.write("PUSH_AUTH_SIGNING_KEY_SECONDARY", SIGNING_A);
    files.write("PUSH_AUTH_LINK_KEY", LINK_B);
    files.write("PUSH_AUTH_LINK_KEY_SECONDARY", LINK_A);
    reloader.poll();
    let (from_b, _) = auth.tokens().issue(user, device, now);
    let header = jsonwebtoken::decode_header(&from_b).unwrap();
    assert_eq!(header.kid, Some(kid(0x0b)));
    assert_eq!(auth.tokens().verify(&from_a).unwrap().sub, user);
    assert_eq!(auth.tokens().verify(&from_b).unwrap().sub, user);
    assert_eq!(published_kids(&auth), [kid(0x0b), kid(7)]);
    let signer = auth.link_signer();
    assert!(signer.verify(&link_from_a, Purpose::Verify, now).is_ok());
    let link_from_b = signer.sign(&link_claims(user));
    let only_b = crate::links::LinkSigner::new(vec![0x0d; 32]).unwrap();
    assert!(only_b.verify(&link_from_b, Purpose::Verify, now).is_ok());

    // Invalid files keep the previous pair: bad base64, then a standby equal to the primary.
    files.write("PUSH_AUTH_SIGNING_KEY", "not base64!");
    reloader.poll();
    assert_eq!(auth.tokens().kid(), kid(0x0b));
    files.write("PUSH_AUTH_SIGNING_KEY", SIGNING_A);
    reloader.poll();
    assert_eq!(auth.tokens().kid(), kid(0x0b));
    assert_eq!(published_kids(&auth), [kid(0x0b), kid(7)]);
}

fn admin(secrets: &Secrets) -> Router {
    let admin = AdminApi::new(
        crate::tests::service(no_database(), SignIn::default()),
        Limits::new(Arc::new(MemoryCounter::default())),
        ADMIN_A,
    )
    .with_reloadable_tokens(secrets.admin.clone().unwrap());
    admin_router(admin)
}

/// The status of an admin call presenting `token`: 503 when admitted (no template
/// registry here), 401 when refused.
async fn admin_status(router: &Router, token: &str) -> StatusCode {
    let request = Request::builder()
        .method(Method::GET)
        .uri("/v1/admin/templates")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    router.clone().oneshot(request).await.unwrap().status()
}

#[tokio::test]
async fn a_rotated_admin_token_is_accepted_without_a_restart() {
    let files = Files::new("admin");
    let config = configure(&files, &OVERLAP, &[("PUSH_SECRET_OVERLAP", "true")]);
    let (reloader, secrets) = watched(&config);
    let router = admin(&secrets);
    let admitted = StatusCode::SERVICE_UNAVAILABLE;
    let refused = StatusCode::UNAUTHORIZED;
    assert_eq!(admin_status(&router, ADMIN_A).await, admitted);
    assert_eq!(admin_status(&router, ADMIN_B).await, admitted);
    assert_eq!(admin_status(&router, ADMIN_C).await, refused);

    files.write("PUSH_AUTH_ADMIN_TOKEN", ADMIN_C);
    files.write("PUSH_AUTH_ADMIN_TOKEN_SECONDARY", ADMIN_A);
    reloader.poll();
    assert_eq!(admin_status(&router, ADMIN_C).await, admitted);
    assert_eq!(admin_status(&router, ADMIN_A).await, admitted);
    assert_eq!(admin_status(&router, ADMIN_B).await, refused);

    // Removed from both slots, the old token is refused.
    files.write("PUSH_AUTH_ADMIN_TOKEN_SECONDARY", ADMIN_D);
    reloader.poll();
    assert_eq!(admin_status(&router, ADMIN_D).await, admitted);
    assert_eq!(admin_status(&router, ADMIN_A).await, refused);
}

fn relay(servers: IceServers) -> IceServer {
    servers.servers.last().unwrap().clone()
}

/// The credential `secret` gives the username of `relay`.
fn credential_of(secret: &str, relay: &IceServer) -> Option<String> {
    Some(rest_credential(secret, relay.username.as_deref().unwrap()))
}

#[tokio::test]
async fn turn_credentials_are_minted_with_the_new_shared_secret() {
    let files = Files::new("turn");
    let config = configure(
        &files,
        &[
            ("PUSH_AUTH_SIGNING_KEY", SIGNING_A),
            ("PUSH_AUTH_LINK_KEY", LINK_A),
            ("PUSH_TURN_SHARED_SECRET", TURN_A),
        ],
        &[
            ("PUSH_TURN_MODE", "internal"),
            ("PUSH_TURN_URLS", "turn:turn.example.com:3478"),
        ],
    );
    let (reloader, secrets) = watched(&config);
    let turn = Turn::new(config.turn.clone())
        .unwrap()
        .with_shared_secret(secrets.turn.clone().unwrap());
    let user = Uuid::now_v7();
    let before = relay(turn.ice_servers(user).await.unwrap());
    assert_eq!(before.credential, credential_of(TURN_A, &before));

    files.write("PUSH_TURN_SHARED_SECRET", TURN_B);
    reloader.poll();
    let after = relay(turn.ice_servers(user).await.unwrap());
    assert_eq!(after.credential, credential_of(TURN_B, &after));
    // A secret that breaks the rules keeps the previous one.
    files.write("PUSH_TURN_SHARED_SECRET", "too short");
    reloader.poll();
    let kept = relay(turn.ice_servers(user).await.unwrap());
    assert_eq!(kept.credential, credential_of(TURN_B, &kept));
}

/// A message-svc that answers only calls presenting the token it currently expects.
struct Expecting(Arc<Mutex<String>>);

#[tonic::async_trait]
impl directory_server::Directory for Expecting {
    async fn visible_users(
        &self,
        request: tonic::Request<VisibleUsersRequest>,
    ) -> Result<tonic::Response<VisibleUsersResponse>, tonic::Status> {
        let expected = format!("Bearer {}", self.0.lock().unwrap());
        let presented = request.metadata().get("authorization").cloned();
        if presented.as_ref().and_then(|value| value.to_str().ok()) != Some(expected.as_str()) {
            return Err(tonic::Status::unauthenticated("wrong token"));
        }
        Ok(tonic::Response::new(VisibleUsersResponse {
            user_ids: request.into_inner().user_ids,
        }))
    }

    async fn written_since(
        &self,
        _: tonic::Request<push_proto::internal::v1::WrittenSinceRequest>,
    ) -> Result<tonic::Response<push_proto::internal::v1::WrittenSinceResponse>, tonic::Status>
    {
        Err(tonic::Status::unimplemented("not asked here"))
    }
}

#[tokio::test]
async fn the_directory_presents_the_rotated_token() {
    let expected = Arc::new(Mutex::new(DIRECTORY_A.to_owned()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(
        tonic::transport::Server::builder()
            .add_service(DirectoryServer::new(Expecting(Arc::clone(&expected))))
            .serve_with_incoming(TcpListenerStream::new(listener)),
    );
    let files = Files::new("directory");
    let config = configure(
        &files,
        &[
            ("PUSH_AUTH_SIGNING_KEY", SIGNING_A),
            ("PUSH_AUTH_LINK_KEY", LINK_A),
            ("PUSH_DIRECTORY_TOKEN", DIRECTORY_A),
        ],
        &[("PUSH_MESSAGE_SVC_URL", &url)],
    );
    let (reloader, secrets) = watched(&config);
    let channel = message_svc_with_bearer(&url, secrets.directory.clone().unwrap()).unwrap();
    let directory = GrpcDirectory::over(channel);
    let (caller, user) = (Uuid::now_v7(), Uuid::now_v7());
    assert_eq!(
        directory.visible_users(caller, &[user]).await,
        Ok(vec![user])
    );

    *expected.lock().unwrap() = DIRECTORY_B.to_owned();
    files.write("PUSH_DIRECTORY_TOKEN", DIRECTORY_B);
    assert_eq!(
        directory.visible_users(caller, &[user]).await,
        Err(AuthError::Unavailable)
    );
    reloader.poll();
    assert_eq!(
        directory.visible_users(caller, &[user]).await,
        Ok(vec![user])
    );
    assert!(!format!("{directory:?} {secrets:?}").contains(DIRECTORY_B));
}

#[test]
fn reload_metrics_name_every_variable_and_never_a_value() {
    let files = Files::new("metrics");
    let mut secrets = OVERLAP.to_vec();
    secrets.extend([
        ("PUSH_DIRECTORY_TOKEN", DIRECTORY_A),
        ("PUSH_TURN_SHARED_SECRET", TURN_A),
    ]);
    let config = configure(
        &files,
        &secrets,
        &[
            ("PUSH_SECRET_OVERLAP", "true"),
            ("PUSH_MESSAGE_SVC_URL", "http://message:50053"),
            ("PUSH_TURN_MODE", "internal"),
            ("PUSH_TURN_URLS", "turn:turn.example.com:3478"),
        ],
    );
    let (reloader, _secrets) = watched(&config);
    files.write("PUSH_AUTH_ADMIN_TOKEN", ADMIN_C);
    reloader.poll();
    let metrics = reloader.render_metrics();
    for name in RELOADABLE {
        for result in ["changed", "unchanged", "invalid"] {
            let sample =
                format!("push_secret_reload_total{{secret=\"{name}\",result=\"{result}\"}}");
            assert!(metrics.contains(&sample), "{sample} in {metrics}");
        }
    }
    let admin_changed =
        "push_secret_reload_total{secret=\"PUSH_AUTH_ADMIN_TOKEN\",result=\"changed\"} 1\n";
    assert!(metrics.contains(admin_changed), "{metrics}");
    for value in [
        SIGNING_A,
        SIGNING_B,
        LINK_A,
        LINK_B,
        ADMIN_A,
        ADMIN_B,
        ADMIN_C,
        DIRECTORY_A,
        TURN_A,
    ] {
        assert!(!metrics.contains(value), "{metrics}");
    }
}

#[test]
fn without_reload_every_secret_is_fixed() {
    let variables: HashMap<&str, &str> = [
        ("PUSH_DATABASE_URL", "postgres://user:hunter2@db/push_auth"),
        ("PUSH_REDIS_URL", "redis://:hunter2@redis:6379"),
        ("PUSH_AUTH_PUBLIC_URL", "https://api.example.com"),
        ("PUSH_AUTH_TOKEN_AUDIENCE", AUDIENCE),
        ("PUSH_AUTH_SIGNING_KEY", SIGNING_A),
        ("PUSH_AUTH_LINK_KEY", LINK_A),
        ("PUSH_AUTH_ADMIN_TOKEN", ADMIN_A),
    ]
    .into_iter()
    .collect();
    let config =
        Config::from_lookup(|name| variables.get(name).map(|value| (*value).to_owned())).unwrap();
    let (reloader, secrets) = watched(&config);
    assert!(!reloader.enabled());
    assert_eq!(reloader.render_metrics(), "");
    assert_eq!(secrets.tokens.current().kid(), kid(7));
    assert!(secrets.admin.is_some());
    assert!(secrets.directory.is_none() && secrets.turn.is_none());
}
