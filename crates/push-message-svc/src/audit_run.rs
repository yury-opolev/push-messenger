//! The runs of message-svc and audit turned off (C14, docs/audit-trail.md).
//!
//! A run with audit on starts a new generation before it serves. A run with audit off
//! checks for recorded conversations at startup and, for a while after, for replicas of a
//! rolling update that still have audit on, or that restarted with it. Then it stops
//! reading.

use std::time::Duration;

use push_domain::audit::OffCheck;
use push_domain::{DomainResult, Messaging, Notifier, Store, SystemClock};
use tokio::time::Instant;

use crate::templates::seed_builtins;

/// How often, and for how long after it starts, a run with audit off checks.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Watch {
    pub every: Duration,
    pub during: Duration,
}

/// Every 30 seconds for 15 minutes: long enough for a rolling update to drain.
pub(crate) const WATCH: Watch = Watch {
    every: Duration::from_secs(30),
    during: Duration::from_secs(15 * 60),
};

/// What runs before message-svc serves: the built-in templates, and with audit on, a new
/// generation that stops the sweep of any replica with audit off.
pub(crate) async fn prepare<S: Store, N: Notifier>(
    messaging: &Messaging<S, SystemClock, N>,
) -> DomainResult<usize> {
    let seeded = seed_builtins(messaging).await?;
    messaging.register_audit_on().await?;
    Ok(seeded)
}

/// Checks as `watch` says and sweeps when conversations are recorded. Stops when audit was
/// never on and when the watch ends. While a newer run with audit on is the latest, it
/// skips its checks, and it sweeps again once a later run with audit off claimed that
/// generation. Logs what happened; a failure is tried again at the next check.
pub(crate) async fn watch<S: Store, N: Notifier>(
    messaging: Messaging<S, SystemClock, N>,
    watch: Watch,
) {
    let started = Instant::now();
    let mut known = None;
    loop {
        match check(&messaging, known).await {
            Some(generation) => known = generation,
            None => return,
        }
        if started.elapsed() >= watch.during {
            return;
        }
        tokio::time::sleep(watch.every).await;
    }
}

/// One check, and the sweep it claims. The generation to check against next; `None` to
/// stop. A sweep that a run with audit on stopped is taken up at a later check.
async fn check<S: Store, N: Notifier>(
    messaging: &Messaging<S, SystemClock, N>,
    known: Option<i64>,
) -> Option<Option<i64>> {
    let sweep = match messaging.check_audit_off(known).await {
        Ok(OffCheck::Sweep(sweep)) => sweep,
        Ok(OffCheck::Clear(generation)) => return Some(Some(generation)),
        Ok(OffCheck::AuditOn) => return Some(known),
        Ok(OffCheck::Never) => return None,
        Err(error) => {
            tracing::warn!(%error, "audit is off: the check failed");
            return Some(known);
        }
    };
    match messaging.reconcile_audit_off(sweep).await {
        Ok(swept) => {
            tracing::info!(?swept, "audit is off: the sweep ended");
            Some(Some(sweep.generation()))
        }
        Err(error) => {
            tracing::warn!(%error, "audit is off: the sweep failed");
            Some(known)
        }
    }
}

#[cfg(test)]
mod tests;
