use super::*;

impl Manager {
    pub(super) async fn revoke(&self, c: &Connection) -> Result<(), String> {
        let epoch = {
            let mut session = lock(&c.session);
            session.epoch.cancel.cancel();
            session.epoch = Epoch {
                number: session.epoch.number + 1,
                cancel: CancellationToken::new(),
            };
            session.tokens = None;
            session.revoking = true;
            session.pending = None;
            session.status.state = State::SignedOut;
            session.status.account = None;
            session.status.expires_at = None;
            session.status.error = None;
            session.epoch.clone()
        };
        let (done, receiver) = oneshot::channel();
        c.writes
            .send(Write::Clear {
                span: diagnostics::span(&c.config.name, epoch.number),
                done,
            })
            .map_err(|_| "secure store worker unavailable")?;
        let result = receiver
            .await
            .map_err(|_| "secure store worker unavailable")?;
        let mut session = lock(&c.session);
        if session.epoch.number == epoch.number {
            session.revoking = false;
            if let Err(error) = &result {
                session.status.error = Some(
                    store::public_error(error)
                        .unwrap_or("OS secure store could not clear credential")
                        .into(),
                );
            }
        }
        result
    }
}
