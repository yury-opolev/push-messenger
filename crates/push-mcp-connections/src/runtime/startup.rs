use super::*;

pub(super) async fn cleanup_store(
    configs: &[ConnectionConfig],
    store: &dyn TokenStore,
) -> Result<(), String> {
    if configs.is_empty() {
        return Ok(());
    }
    async { store::store_result(diagnostics::Stage::Cleanup, store.cleanup().await) }
        .instrument(diagnostics::span("", 0))
        .await
}

impl Manager {
    pub(super) fn start_connection(
        self: &Arc<Self>,
        c: Arc<Connection>,
        receiver: mpsc::UnboundedReceiver<Write>,
        cleanup: &Result<(), String>,
    ) {
        let store = self.store.clone();
        let weak = Arc::downgrade(&c);
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        lock(&self.tasks).push(tokio::spawn(
            async move { store_worker(weak, store, receiver).await }
                .with_subscriber(dispatch.clone()),
        ));
        if let Err(error) = cleanup {
            let mut session = lock(&c.session);
            session.status.state = State::NeedsSignIn;
            session.status.error = Some(
                store::public_error(error)
                    .unwrap_or("Secure credential storage unavailable")
                    .into(),
            );
        } else {
            let manager = self.clone();
            let epoch = lock(&c.session).epoch.clone();
            let span = diagnostics::span(&c.config.name, epoch.number);
            lock(&self.tasks).push(tokio::spawn(
                async move { manager.initialize(c, epoch).await }
                    .instrument(span)
                    .with_subscriber(dispatch),
            ));
        }
    }

    pub(super) fn start_periodic(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let cancel = self.cancel.clone();
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        lock(&self.tasks).push(tokio::spawn(
            async move {
                loop {
                    tokio::select! {
                        _=cancel.cancelled()=>break,
                        _=tokio::time::sleep(Duration::from_secs(30))=>{}
                    }
                    let Some(manager) = weak.upgrade() else { break };
                    for connection in manager.connections.values() {
                        if lock(&connection.session).status.state == State::Ready {
                            let epoch = lock(&connection.session).epoch.clone();
                            let span = diagnostics::span(&connection.config.name, epoch.number);
                            let _ = manager
                                .access(connection, &epoch, false)
                                .instrument(span)
                                .await;
                        }
                    }
                }
            }
            .with_subscriber(dispatch),
        ));
    }
}
