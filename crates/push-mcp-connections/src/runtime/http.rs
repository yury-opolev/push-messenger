use super::diagnostics::{self, Details, Outcome, Stage};
use std::time::Duration;
use tokio::time::Instant;

/// The client for upstream MCP servers: no redirects, no proxy.
pub(super) fn upstream_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(Duration::from_secs(5))
        .read_timeout(super::STREAM_IDLE)
        .build()
        .map_err(|_| "cannot create HTTP client".into())
}

pub(super) fn chunk_error(error: reqwest::Error) -> &'static str {
    if error.is_timeout() {
        "MCP stream idle"
    } else {
        "MCP stream failed"
    }
}

pub(super) fn elapsed(started: Instant, timed_out: bool) -> Details {
    Details {
        elapsed_ms: started.elapsed().as_millis().try_into().ok(),
        timed_out: Some(timed_out),
        ..Details::default()
    }
}

/// Reports how an upstream request ended: its body was read to the end, or it failed or timed out.
pub(super) fn stream_done(started: Instant, result: &Result<(), String>) {
    let outcome = if result.is_ok() {
        Outcome::Ok
    } else {
        Outcome::Failed
    };
    let expired = result
        .as_ref()
        .is_err_and(|error| error == "MCP stream expired" || error == "MCP stream idle");
    diagnostics::emit(Stage::UpstreamRequest, outcome, elapsed(started, expired));
}

pub(super) fn stream_elapsed(
    started: Instant,
    result: &Result<Result<(), String>, tokio::time::error::Elapsed>,
) -> Details {
    let timed_out = result.as_ref().map_or(true, |result| {
        result
            .as_ref()
            .is_err_and(|error| error == "MCP stream idle")
    });
    elapsed(started, timed_out)
}

pub(super) async fn send(
    stage: Stage,
    request: reqwest::RequestBuilder,
    deadline: Duration,
    failure: &'static str,
    timeout: &'static str,
) -> Result<reqwest::Response, String> {
    let started = Instant::now();
    match tokio::time::timeout(deadline, request.send()).await {
        Ok(Ok(response)) => Ok(response),
        Ok(Err(error)) => {
            let mut detail = elapsed(started, error.is_timeout());
            detail.error = Some(diagnostics::ErrorKind::Transport);
            diagnostics::emit(stage, Outcome::Failed, detail);
            Err(if error.is_timeout() { timeout } else { failure }.into())
        }
        Err(_) => {
            let mut detail = elapsed(started, true);
            detail.error = Some(diagnostics::ErrorKind::Transport);
            diagnostics::emit(stage, Outcome::Failed, detail);
            Err(timeout.into())
        }
    }
}
