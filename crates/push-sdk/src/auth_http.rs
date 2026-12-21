//! The HTTP client for auth-svc.

use crate::auth::REQUEST_TIMEOUT;
use crate::error::SdkError;

/// A client that goes to the given address only. It follows no redirect: a 307 or 308
/// would send the body, with a password, a code or a token, to another host or over plain
/// `http`. A redirect is an error of its own (`http_308`).
pub(crate) fn client() -> Result<reqwest::Client, SdkError> {
    reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|error| SdkError::Network(error.to_string()))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::Router;
    use axum::http::StatusCode;

    use crate::auth::AuthApi;

    async fn serve(router: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        format!("http://{address}")
    }

    #[tokio::test]
    async fn a_redirect_is_an_error_and_the_other_host_gets_nothing() {
        for status in [301, 302, 303, 307, 308] {
            let calls = Arc::new(AtomicUsize::new(0));
            let counter = calls.clone();
            let other = serve(Router::new().fallback(move || async move {
                counter.fetch_add(1, Ordering::SeqCst);
                "{}"
            }))
            .await;
            let status_code = StatusCode::from_u16(status).unwrap();
            let location = format!("{other}/v1/auth/agent-key");
            let first = serve(
                Router::new()
                    .fallback(move || async move { (status_code, [("location", location)]) }),
            )
            .await;

            let api = AuthApi::new(&first, None).unwrap();
            let error = api.agent_key("assertion", Some("CODE")).await.unwrap_err();

            assert_eq!(error.code(), format!("http_{status}"));
            assert!(error.to_string().contains(&format!("answered {status}")));
            assert!(!error.to_string().contains(&other));
            assert!(!error.is_retryable());
            assert_eq!(calls.load(Ordering::SeqCst), 0, "{status}");
        }
    }
}
