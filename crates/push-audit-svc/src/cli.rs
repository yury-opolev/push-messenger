//! The commands of the `push-audit` binary: the service itself, and the one-off tasks that
//! share its settings. The binary only starts logging and hands over, so this is tested.

use std::io::Write;

use tokio_util::sync::CancellationToken;

type Lookup<'env> = &'env (dyn Fn(&str) -> Option<String> + Sync);

/// Runs what `args` ask for. With the argument `migrate` it migrates the hot database and
/// returns. With `ledger rebuild` it adds the finalized days that the ledger lost. With
/// `lifecycle-policy` it prints the storage account's lifecycle policy for the archive and
/// returns. Without arguments it runs push-audit until Ctrl-C or SIGTERM, or at once with
/// audit off.
pub async fn execute(
    args: &[String],
    lookup: Lookup<'_>,
    out: &mut dyn Write,
    shutdown: CancellationToken,
) -> anyhow::Result<()> {
    let printed = match args.first().map(String::as_str) {
        Some("migrate") => {
            crate::hot::schema::migrate(lookup).await?;
            String::new()
        }
        Some("lifecycle-policy") => crate::lifecycle::command(lookup)?,
        Some("ledger") => crate::ledger_rebuild::command(&args[1..], lookup).await?,
        _ => {
            stop_when(&shutdown, terminated());
            return crate::run(lookup, shutdown).await;
        }
    };
    write!(out, "{printed}")?;
    Ok(())
}

/// Cancels `shutdown` once `signal` resolves.
fn stop_when(shutdown: &CancellationToken, signal: impl Future<Output = ()> + Send + 'static) {
    let shutdown = shutdown.clone();
    tokio::spawn(async move {
        signal.await;
        tracing::info!("shutting down");
        shutdown.cancel();
    });
}

/// Resolves on Ctrl-C, or on SIGTERM where there is one.
async fn terminated() {
    tokio::select! {
        _ = interrupt() => {}
        _ = terminate() => {}
    }
}

/// Ctrl-C. Never resolves if it cannot be waited for.
async fn interrupt() {
    if tokio::signal::ctrl_c().await.is_err() {
        std::future::pending::<()>().await;
    }
}

#[cfg(unix)]
async fn terminate() {
    match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
        Ok(mut signal) => {
            signal.recv().await;
        }
        Err(_) => std::future::pending::<()>().await,
    }
}

#[cfg(not(unix))]
async fn terminate() {
    std::future::pending::<()>().await
}

#[cfg(test)]
mod tests;
