//! The pieces of start-up that stand alone: the health server's routes and the line that
//! names the sign-in mode.

use std::sync::{Arc, OnceLock};

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use push_credentials::SecretReloader;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;

use crate::entra::Providers;
use crate::turn::Turn;

/// Says in the log which sign-in ways are off when email and password sign-in is.
pub(crate) fn log_sign_in_mode(providers: &Providers, has_configured: bool) {
    if let Some(line) = sign_in_mode(providers, has_configured) {
        tracing::info!("{line}");
    }
}

/// The line of [`log_sign_in_mode`]; none while email and password sign-in is on.
/// `has_configured` says whether an OpenID provider is configured.
fn sign_in_mode(providers: &Providers, has_configured: bool) -> Option<&'static str> {
    if providers.password {
        None
    } else if providers.external || providers.agent_key || has_configured {
        Some("email and password sign-in is off: only sign-in by token is served")
    } else {
        Some("email and password sign-in is off: only Microsoft Entra ID sign-in is served")
    }
}

/// What the health endpoints read.
#[derive(Clone)]
pub(crate) struct Health {
    pub(crate) pool: Arc<OnceLock<PgPool>>,
    pub(crate) shutdown: CancellationToken,
    pub(crate) turn: Arc<Turn>,
    pub(crate) reloader: SecretReloader,
}

/// The health server's routes: `/healthz`, `/readyz` and `/metrics`.
pub(crate) fn health_router(health: Health) -> Router {
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/readyz", get(readyz))
        .route("/metrics", get(metrics))
        .with_state(health)
}

/// The TURN credential counters and, with `PUSH_SECRET_RELOAD`, the secret reload counters
/// in the Prometheus text format 0.0.4; empty without either.
async fn metrics(State(health): State<Health>) -> impl axum::response::IntoResponse {
    let mut body = health.turn.render_metrics();
    body.push_str(&health.reloader.render_metrics());
    (
        [(
            axum::http::header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        body,
    )
}

/// Ready once the database is migrated and answers. Start-up waits for the first Redis
/// connection, but Redis is not checked afterwards: without it only
/// the rate-limited endpoints refuse (with a retryable `unavailable`, see `limits`), while
/// refresh, devices and profiles keep working.
async fn readyz(State(health): State<Health>) -> (StatusCode, &'static str) {
    if health.shutdown.is_cancelled() {
        return (StatusCode::SERVICE_UNAVAILABLE, "shutting down");
    }
    match health.pool.get() {
        None => (StatusCode::SERVICE_UNAVAILABLE, "starting"),
        Some(pool) => match sqlx::query("SELECT 1").execute(pool).await {
            Ok(_) => (StatusCode::OK, "ready"),
            Err(_) => (StatusCode::SERVICE_UNAVAILABLE, "database unreachable"),
        },
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    async fn metrics_body(reloader: SecretReloader) -> String {
        use http_body_util::BodyExt;
        use tower::ServiceExt;
        let health = Health {
            pool: Arc::new(OnceLock::new()),
            shutdown: CancellationToken::new(),
            turn: Arc::new(Turn::disabled()),
            reloader,
        };
        let request = axum::http::Request::get("/metrics")
            .body(axum::body::Body::empty())
            .unwrap();
        let response = health_router(health).oneshot(request).await.unwrap();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        String::from_utf8(body.to_vec()).unwrap()
    }

    #[test]
    fn the_sign_in_mode_does_not_name_entra_alone_beside_an_openid_provider() {
        let entra = Providers::parse(Some("entra")).unwrap();
        let alone = sign_in_mode(&entra, false).unwrap();
        assert!(alone.contains("only Microsoft Entra ID"), "{alone}");
        let beside = sign_in_mode(&entra, true).unwrap();
        assert!(beside.contains("only sign-in by token"), "{beside}");
        assert_eq!(sign_in_mode(&Providers::default(), true), None);
    }

    #[tokio::test]
    async fn metrics_carry_the_reload_counters_only_with_reload() {
        assert_eq!(metrics_body(SecretReloader::new(None)).await, "");
        let reloader = SecretReloader::new(Some(push_credentials::ReloadSettings {
            interval: Duration::from_secs(30),
            files: [(
                "PUSH_AUTH_ADMIN_TOKEN",
                std::path::PathBuf::from("target").join("never-read"),
            )]
            .into_iter()
            .collect(),
        }));
        let _admin = reloader
            .watch(
                ("PUSH_AUTH_ADMIN_TOKEN", "the-admin-token-value"),
                None,
                |primary, _| Ok(primary.to_owned()),
            )
            .unwrap();
        let body = metrics_body(reloader).await;
        assert!(
            body.contains("push_secret_reload_total{secret=\"PUSH_AUTH_ADMIN_TOKEN\""),
            "{body}"
        );
        assert!(!body.contains("the-admin-token-value"), "{body}");
    }
}
