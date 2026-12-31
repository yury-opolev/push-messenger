//! The regular look for computers that were not used for too long. The rule holds without it;
//! it frees their keys and tells the security log.

use std::time::Duration;

use tokio_util::sync::CancellationToken;

use crate::Auth;
use crate::error::AuthError;

const EVERY: Duration = Duration::from_secs(3600);

/// Looks now and then every hour until `shutdown`. Without computers there is nothing to do.
pub(crate) fn start_sweep(auth: Auth, shutdown: CancellationToken) {
    if auth.computers.is_none() {
        return;
    }
    tokio::spawn(sweep(auth, EVERY, shutdown));
}

/// Looks now and then after each `pause`. A look that fails is no reason to stop.
pub(crate) async fn sweep(auth: Auth, pause: Duration, shutdown: CancellationToken) {
    loop {
        log_failure("ending unused computers", auth.end_unused_computers().await);
        log_failure(
            "removing what nobody approved",
            auth.remove_unapproved().await,
        );
        log_failure("signing out sessions", auth.sign_out_stale_sessions().await);
        log_failure("archiving sessions", auth.archive_idle_sessions().await);
        tokio::select! {
            () = shutdown.cancelled() => return,
            () = tokio::time::sleep(pause) => {}
        }
    }
}

fn log_failure<T>(step: &str, result: Result<T, AuthError>) {
    if let Err(error) = result {
        tracing::warn!(%error, step, "a step of the look at computers failed; trying again later");
    }
}
