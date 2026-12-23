//! `PushSubscriptions` as the running service serves it, on real Postgres and Redis (Docker
//! must be running): behind auth-svc's token, and off until it is configured.

use std::time::Duration;

use push_message_svc::{Config, Listeners, serve};
use push_proto::internal::v1::PushDevice;
use push_proto::internal::v1::push_subscriptions_client::PushSubscriptionsClient;
use testcontainers_modules::postgres::Postgres;
use testcontainers_modules::redis::Redis;
use testcontainers_modules::testcontainers::ImageExt;
use testcontainers_modules::testcontainers::runners::AsyncRunner;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_util::sync::CancellationToken;
use tonic::{Code, Request};

const DIRECTORY_TOKEN: &str = "directory-token-for-the-push-tests-0123";
const ANY_PORT: &str = "127.0.0.1:0";

fn config(postgres: u16, redis: u16) -> Config {
    let database = format!("postgres://postgres:postgres@127.0.0.1:{postgres}/postgres");
    let redis = format!("redis://127.0.0.1:{redis}");
    Config::from_lookup(|name| {
        let value = match name {
            "PUSH_DATABASE_URL" => &database,
            "PUSH_REDIS_URL" => &redis,
            "PUSH_DIRECTORY_TOKEN" => DIRECTORY_TOKEN,
            name if name.ends_with("_ADDR") => ANY_PORT,
            _ => return None,
        };
        Some(value.to_owned())
    })
    .unwrap()
}

async fn is_ready(address: &str) -> bool {
    let Ok(mut stream) = TcpStream::connect(address).await else {
        return false;
    };
    let request = "GET /readyz HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n";
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).await.unwrap();
    answer.starts_with("HTTP/1.1 200")
}

async fn answer(url: &str, token: Option<&str>) -> Code {
    let mut client = PushSubscriptionsClient::connect(url.to_owned())
        .await
        .unwrap();
    let mut request = Request::new(PushDevice::default());
    if let Some(token) = token {
        let bearer = format!("Bearer {token}").parse().unwrap();
        request.metadata_mut().insert("authorization", bearer);
    }
    client.get(request).await.unwrap_err().code()
}

#[tokio::test]
async fn the_service_is_behind_the_directory_token_and_off_by_default() {
    let postgres = Postgres::default().with_tag("17-alpine").start();
    let postgres = postgres.await.expect("start Postgres (is Docker running?)");
    let redis = Redis::default().with_tag("7-alpine").start();
    let redis = redis.await.expect("start Redis");
    let config = config(
        postgres.get_host_port_ipv4(5432).await.unwrap(),
        redis.get_host_port_ipv4(6379).await.unwrap(),
    );
    let listeners = Listeners::bind(&config).await.unwrap();
    let health = listeners.health.local_addr().unwrap().to_string();
    let url = format!("http://{}", listeners.directory.local_addr().unwrap());
    let shutdown = CancellationToken::new();
    let server = tokio::spawn(serve(config, listeners, shutdown.clone()));
    while !is_ready(&health).await {
        assert!(!server.is_finished(), "the service stopped");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    assert_eq!(answer(&url, None).await, Code::Unauthenticated);
    assert_eq!(answer(&url, Some("wrong")).await, Code::Unauthenticated);
    assert_eq!(
        answer(&url, Some(DIRECTORY_TOKEN)).await,
        Code::Unimplemented
    );

    shutdown.cancel();
    server.await.unwrap().unwrap();
}
