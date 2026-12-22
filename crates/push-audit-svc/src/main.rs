use tokio_util::sync::CancellationToken;

/// Runs push-audit as its command line asks: see [`push_audit_svc::cli::execute`].
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(filter)
        .init();
    let lookup = |name: &str| std::env::var(name).ok();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut out = std::io::stdout();
    push_audit_svc::cli::execute(&args, &lookup, &mut out, CancellationToken::new()).await
}
