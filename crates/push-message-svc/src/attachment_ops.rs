use push_domain::AttachmentStore;
use push_store::{Connector, PgStore, StoreOptions, tokens_for};
use tokio_util::sync::CancellationToken;

/// Run against the same target configuration as message-svc. No Redis or application tokens needed.
pub async fn attachment_operation(args: &[String]) -> anyhow::Result<()> {
    let command = args.first().map(String::as_str).unwrap_or("");
    anyhow::ensure!(
        matches!(command, "migrate-store" | "rewrap"),
        "usage: push-message-svc attachments <migrate-store|rewrap> [--to postgres|object-store]"
    );
    anyhow::ensure!(
        args.len() == 1 || (args.len() == 3 && args[1] == "--to"),
        "invalid attachment operation arguments"
    );
    let target = std::env::var("PUSH_ATTACHMENT_STORE").unwrap_or_else(|_| "postgres".into());
    if args.len() == 3 {
        anyhow::ensure!(args[2] == target, "--to must match PUSH_ATTACHMENT_STORE");
    }
    push_credentials::install_crypto_provider();
    let config = crate::MigrateConfig::from_env()?;
    let bytes = crate::ByteConfig::from_lookup(&|name| std::env::var(name).ok())?;
    let shutdown = CancellationToken::new();
    let source = config
        .azure
        .as_ref()
        .map(push_credentials::AzureConfig::source)
        .transpose()?;
    let tokens = tokens_for(&config.database, source.as_ref(), shutdown.clone()).await?;
    let connector = Connector::for_target(&config.database, tokens.as_ref())?;
    let metadata = PgStore::new(connector.pool(&StoreOptions::default()).await?);
    let result = async {
        let bytes = bytes.build(metadata.clone()).await?;
        let mut after = None;
        let (mut changed, mut checked, mut total_bytes) = (0u64, 0u64, 0u64);
        loop {
            let batch = metadata.scan_attachments(after, 100).await?;
            if batch.is_empty() {
                break;
            }
            for attachment in batch {
                let updated = if command == "rewrap" {
                    bytes.rewrap_one(&metadata, attachment.id).await?
                } else {
                    bytes.migrate_one(&metadata, &attachment).await?
                };
                checked += 1;
                changed += u64::from(updated);
                total_bytes = total_bytes.saturating_add(attachment.size);
                after = Some(attachment.id);
            }
            tracing::info!(
                checked,
                changed,
                bytes = total_bytes,
                "attachment operation progress"
            );
        }
        tracing::info!(
            checked,
            changed,
            bytes = total_bytes,
            "attachment operation complete"
        );
        anyhow::Ok(())
    }
    .await;
    shutdown.cancel();
    metadata.close().await;
    result
}
