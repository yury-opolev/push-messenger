//! The audit line in Coda's system context (docs/audit-trail.md). A Coda that advertises
//! `session.systemContext` gets one line there while a conversation it serves is recorded,
//! so the agent knows what it writes is kept. Older Coda versions get nothing.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};

use super::{CALL_TIMEOUT, CodaBackend, Session, lock};

const CAPABILITY: &str = "session.systemContext";
const KEY: &str = "push.audit";

/// The line Coda gets while only the owner's chat is recorded.
pub(super) const AUDIT_LINE: &str = "Messages in your Push conversation with your owner are recorded by the server's audit trail. Treat what you write there as retained.";
/// The line once a contact's chat is recorded too.
pub(super) const SOME_RECORDED_LINE: &str = "Some of your Push conversations are recorded by the server's audit trail, and their messages say so. Treat what you write there as retained.";

/// What decides the line: the owner's flag, and whether a contact's recorded chat came.
#[derive(Default)]
pub(super) struct AuditFlags {
    owner: AtomicBool,
    contacts: AtomicBool,
}

impl AuditFlags {
    pub(super) fn owner(&self) -> bool {
        self.owner.load(Ordering::SeqCst)
    }

    pub(super) fn set_owner(&self, recorded: bool) {
        self.owner.store(recorded, Ordering::SeqCst);
    }

    /// A new start: the owner's flag, and no contact seen yet.
    pub(super) fn restart(&self, owner: bool) {
        self.set_owner(owner);
        self.contacts.store(false, Ordering::SeqCst);
    }

    /// Whether a contact's text with `recorded` is the first recorded one.
    fn first_contact(&self, recorded: bool) -> bool {
        recorded && !self.contacts.swap(true, Ordering::SeqCst)
    }

    fn line(&self) -> Option<&'static str> {
        if self.contacts.load(Ordering::SeqCst) {
            return Some(SOME_RECORDED_LINE);
        }
        owner_line(self.owner())
    }
}

/// Whether `initialize`'s `result` advertises the capability `name`.
fn supported(result: &Value, name: &str) -> bool {
    let pointer = format!("/capabilities/{name}/supported");
    result.pointer(&pointer).and_then(Value::as_bool) == Some(true)
}

fn owner_line(recorded: bool) -> Option<&'static str> {
    recorded.then_some(AUDIT_LINE)
}

/// What a process's `initialize` said about the system context, kept for the next one.
#[derive(Default)]
pub(super) struct Context {
    supported: bool,
    session_id: String,
}

impl Context {
    /// Adds the owner's line to `initialize`'s `params` when this process is known to take
    /// it: a resumed session's saved lines are replaced.
    pub(super) fn offer(&self, params: &mut Value, recorded: bool) {
        if self.supported {
            let entries = owner_line(recorded).map(|text| json!({ "key": KEY, "text": text }));
            params["systemContext"] = json!(entries.into_iter().collect::<Vec<_>>());
        }
    }
}

impl Session {
    /// Remembers what `initialize`'s `result` advertises: state events, image steering,
    /// and the system context. A process that took no line in `initialize` gets it now.
    pub(super) async fn note_capabilities(
        &self,
        result: &Value,
        session_id: &str,
        context: &mut Context,
        recorded: bool,
    ) {
        if supported(result, "state.turnEvents") {
            lock(&self.tracker).state_events = true;
        }
        let steering_images = supported(result, "steering.images");
        self.steering_images
            .store(steering_images, Ordering::SeqCst);
        let advertised = supported(result, CAPABILITY);
        let carried = context.supported && advertised;
        context.supported = advertised;
        context.session_id = session_id.to_owned();
        if !advertised {
            tracing::info!(event = "system_context_unsupported");
        } else if !carried {
            self.send_line(session_id, owner_line(recorded)).await;
        }
    }

    /// Sets the audit line to what the flags say now. It waits for an `initialize` in
    /// flight, so it never names a session that `initialize` is leaving.
    pub(super) async fn sync_audit_line(&self, flags: &AuditFlags) {
        let context = self.system_context.lock().await;
        if context.supported {
            self.send_line(&context.session_id, flags.line()).await;
        }
    }

    /// Sets the line to `text`, or removes it. A failure is logged by its code and leaves
    /// the session as it is.
    async fn send_line(&self, session_id: &str, text: Option<&str>) {
        let params = json!({ "sessionId": session_id, "key": KEY, "text": text });
        match self
            .call("session/setSystemContext", params, Some(CALL_TIMEOUT))
            .await
        {
            Ok(_) => tracing::info!(event = "system_context_set", set = text.is_some()),
            Err(error) => {
                tracing::warn!(event = "system_context_failed", code = error.code.as_str());
            }
        }
    }
}

impl CodaBackend {
    /// Tells the running Coda the flags changed; a Coda started later gets them when its
    /// session opens.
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
        let flags = Arc::clone(&self.recorded);
        runtime.spawn(async move { session.sync_audit_line(&flags).await });
    }

    /// A contact's text: the first one from a recorded chat widens the line.
    pub(super) fn note_contact_recorded(&self, recorded: bool) {
        if self.recorded.first_contact(recorded) {
            self.push_audit_line();
        }
    }
}

#[cfg(test)]
mod tests;
