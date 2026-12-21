use tokio_util::sync::CancellationToken;

/// Runs push-audit until Ctrl-C or SIGTERM. With audit off it exits at once. With the
/// argument `migrate` it migrates the hot database and returns. With `ledger rebuild` it adds
/// the finalized days that the ledger lost. With `lifecycle-policy` it prints the storage
/// account's lifecycle policy for the archive and returns.
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(filter)
        .init();
    let lookup = |name: &str| std::env::var(name).ok();
    if std::env::args().nth(1).as_deref() == Some("migrate") {
        return push_audit_svc::hot::schema::migrate(&lookup).await;
    }
    if std::env::args().nth(1).as_deref() == Some("lifecycle-policy") {
        print!("{}", push_audit_svc::lifecycle::command(&lookup)?);
        return Ok(());
    }
    if std::env::args().nth(1).as_deref() == Some("ledger") {
        let args: Vec<String> = std::env::args().skip(2).collect();
        let report = push_audit_svc::ledger_rebuild::command(&args, &lookup).await?;
        print!("{report}");
        return Ok(());
    }
    let shutdown = CancellationToken::new();
    let signal = shutdown.clone();
    tokio::spawn(async move {
        terminated().await;
        tracing::info!("shutting down");
        signal.cancel();
    });
    push_audit_svc::run(&lookup, shutdown).await
}

/// Resolves on Ctrl-C, or on SIGTERM where there is one.
async fn terminated() {
    #[cfg(unix)]
    if let Ok(mut terminate) =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = terminate.recv() => {}
        }
        return;
    }
    if tokio::signal::ctrl_c().await.is_err() {
        std::future::pending::<()>().await;
    }
}
