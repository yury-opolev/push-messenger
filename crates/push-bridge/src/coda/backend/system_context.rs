//! The audit line in Coda's system context (docs/audit-trail.md). A Coda that advertises
//! `session.systemContext` gets one line there while the owner's chat is recorded, so
//! the agent knows what it writes is kept. Older Coda versions get nothing.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};

use super::{CALL_TIMEOUT, CodaBackend, Session, lock, supported};

const CAPABILITY: &str = "session.systemContext";
const KEY: &str = "push.audit";

/// The line Coda gets while the owner's chat is recorded.
pub(super) const AUDIT_LINE: &str = "Messages in your Push conversation with your owner are recorded by the server's audit trail. Treat what you write there as retained.";

impl Session {
    /// Remembers what `initialize`'s `result` advertises: state events, image steering,
    /// and the system context (with the session id for its calls).
    pub(super) async fn note_capabilities(&self, result: &Value, session_id: &str) {
        if supported(result, "state.turnEvents") {
            lock(&self.tracker).state_events = true;
        }
        let steering_images = supported(result, "steering.images");
        self.steering_images
            .store(steering_images, Ordering::SeqCst);
        let advertised = supported(result, CAPABILITY);
        if !advertised {
            tracing::info!(event = "system_context_unsupported");
        }
        *self.system_context.lock().await = advertised.then(|| session_id.to_owned());
    }

    /// Sets the audit line to what `recorded` says now: set while true, removed while
    /// false. A failure is logged by its code and leaves the session as it is.
    pub(super) async fn sync_audit_line(&self, recorded: &AtomicBool) {
        let held = self.system_context.lock().await;
        let Some(session_id) = held.as_deref() else {
            return;
        };
        let recorded = recorded.load(Ordering::SeqCst);
        let params = json!({
            "sessionId": session_id,
            "key": KEY,
            "text": recorded.then_some(AUDIT_LINE),
        });
        match self
            .call("session/setSystemContext", params, Some(CALL_TIMEOUT))
            .await
        {
            Ok(_) => tracing::info!(event = "system_context_set", recorded),
            Err(error) => {
                tracing::warn!(event = "system_context_failed", code = error.code.as_str());
            }
        }
    }
}

impl CodaBackend {
    /// Tells the running Coda the owner's flag changed; a Coda started later gets it when
    /// its session opens.
    pub(super) fn push_audit_line(&self) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let Some(session) = lock(&self.active)
            .clone()
            .filter(|session| session.is_running())
        else {
            return;
        };
        let recorded = Arc::clone(&self.recorded);
        runtime.spawn(async move { session.sync_audit_line(&recorded).await });
    }
}

#[cfg(test)]
mod tests;
