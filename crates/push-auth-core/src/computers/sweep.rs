//! The regular look for computers that were not used for too long. The rule holds without it;
//! it frees their keys and tells the security log.

use std::time::Duration;

use tokio_util::sync::CancellationToken;

use crate::Auth;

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
        if let Err(error) = auth.end_unused_computers().await {
            tracing::warn!(%error, "ending unused computers failed; trying again later");
        }
        if let Err(error) = auth.sign_out_stale_sessions().await {
            tracing::warn!(%error, "signing out sessions failed; trying again later");
        }
        if let Err(error) = auth.archive_idle_sessions().await {
            tracing::warn!(%error, "archiving sessions failed; trying again later");
        }
        tokio::select! {
            () = shutdown.cancelled() => return,
            () = tokio::time::sleep(pause) => {}
        }
    }
}
