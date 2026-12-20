//! Startup backfill and hourly repair, through auth's bounded worker-only query.

use std::sync::Arc;
use std::time::Duration;

use sqlx::PgPool;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::accounts::{AccountEvent, Accounts};
use crate::queue::{Outcome, backoff};

pub(crate) struct Reconciliation {
    source: PgPool,
    accounts: Accounts,
}

impl Reconciliation {
    pub(crate) fn new(source: PgPool, accounts: Accounts) -> Self {
        Self { source, accounts }
    }

    pub(crate) async fn run(self, shutdown: CancellationToken) {
        let changed = Arc::new(Notify::new());
        let watcher = tokio::spawn(
            self.accounts
                .clone()
                .watch_boots(changed.clone(), shutdown.clone()),
        );
        self.run_sweeps(changed, shutdown).await;
        if let Err(error) = watcher.await {
            tracing::error!(%error, "Accounts boot watcher stopped");
        }
    }

    async fn run_sweeps(&self, changed: Arc<Notify>, shutdown: CancellationToken) {
        let mut attempts: i32 = 0;
        loop {
            attempts = attempts.saturating_add(1);
            let result = tokio::select! {
                () = shutdown.cancelled() => return,
                result = self.sweep(attempts) => result,
            };
            let delay = match result {
                Ok(accounts) => {
                    attempts = 0;
                    tracing::info!(accounts, "deleted-agent reconciliation completed");
                    Duration::from_secs(3600)
                }
                Err(error) => {
                    tracing::warn!(attempts, %error, "deleted-agent reconciliation failed; retrying");
                    backoff(attempts)
                }
            };
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = changed.notified() => attempts = 0,
                () = tokio::time::sleep(delay) => {}
            }
        }
    }

    async fn sweep(&self, attempts: i32) -> Result<usize, String> {
        let mut after = None;
        let mut count = 0;
        let mut failed = false;
        loop {
            let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(
                "SELECT user_id, owner_user_id FROM auth.deleted_agents_after($1, $2)",
            )
            .bind(after)
            .bind(100i32)
            .fetch_all(&self.source)
            .await
            .map_err(|error| format!("auth query failed: {error}"))?;
            if rows.is_empty() {
                return if failed {
                    Err("account applications failed".into())
                } else {
                    Ok(count)
                };
            }
            count += rows.len();
            failed |= !self.apply_batch(&rows, attempts).await;
            after = rows.last().map(|(user, _)| *user);
        }
    }

    async fn apply_batch(&self, rows: &[(Uuid, Uuid)], attempts: i32) -> bool {
        let mut succeeded = true;
        for (user, owner) in rows {
            // Re-enrollment restores only missing immutable ownership. UserDeleted
            // compares messaging's tombstone and view-application marker.
            if !self.apply(*user, *owner, attempts).await {
                succeeded = false;
            }
        }
        succeeded
    }

    async fn apply(&self, user: Uuid, owner: Uuid, attempts: i32) -> bool {
        for (kind, event) in [
            (
                "agent.enrolled",
                AccountEvent::AgentEnrolled { user, owner },
            ),
            ("user.deleted", AccountEvent::UserDeleted { user }),
        ] {
            match self.accounts.apply(event).await {
                Outcome::Done => {}
                Outcome::Failed { reason, .. } | Outcome::Poison(reason) => {
                    tracing::warn!(
                        event_id = %user, kind, attempts,
                        last_error_code = reason.strip_prefix("message-svc answered ").unwrap_or("InvalidPayload"),
                        "deleted-agent reconciliation application failed"
                    );
                    return false;
                }
                Outcome::RunAgain(_) => return false,
            }
        }
        true
    }
}
