//! The audit trail settings of message-svc (docs/audit-trail.md).
//!
//! The settings come from the mounted JSON file that `PUSH_AUDIT_CONFIG_FILE` names. They are
//! checked and logged once at startup. Without the variable, audit is off.
//!
//! Audit is a preview: turning it on also needs `PUSH_AUDIT_PREVIEW=1`. With `attachments:
//! bytes`, a send queues the copy of the attachment's encrypted bytes, which push-audit makes.
//! With `onSinkFailure: failClosed`, a send in a recorded conversation fails while the sink
//! writer's heartbeat is stale or the outbox is full.

use push_audit::{AuditConfig, ConfigError};
use push_domain::audit::AuditSettings;
use push_domain::{Messaging, Notifier, Store, SystemClock};

use crate::attachment_settings::AttachmentSettings;
use crate::config::AgentsConfig;

/// The variable that acknowledges audit as a preview, for staging only.
pub(crate) const PREVIEW_VARIABLE: &str = "PUSH_AUDIT_PREVIEW";

/// Why message-svc refuses its audit settings at startup. No message repeats a value of the
/// settings: it names the setting or the place in the file.
#[derive(Debug, thiserror::Error)]
pub(crate) enum AuditStartupError {
    #[error("the audit configuration cannot be read{0}; check its syntax, keys and values")]
    Unreadable(String),
    #[error(transparent)]
    Refused(ConfigError),
    #[error(
        "audit is a preview until its sink writer ships: set {PREVIEW_VARIABLE}=1 to turn it \
         on, in staging only"
    )]
    Preview,
}

/// The messaging core with the limits of contact requests and of agents' chats, attachments and their file limit when
/// `attachments` is set, and the audit settings from the environment. With audit off, it watches in the background for
/// conversations to tell that they are no longer recorded ([`crate::audit_run::watch`]).
pub(crate) fn messaging<S, N>(
    store: S,
    notifier: N,
    agents: &AgentsConfig,
    attachments: Option<&AttachmentSettings>,
) -> Result<Messaging<S, SystemClock, N>, AuditStartupError>
where
    S: Store + Clone + 'static,
    N: Notifier + Clone + 'static,
{
    let audit = load(|name| std::env::var(name).ok())?;
    if !audit.config().enabled {
        let off = Messaging::new(store.clone(), SystemClock, notifier.clone());
        tokio::spawn(crate::audit_run::watch(off, crate::audit_run::WATCH));
    }
    Ok(Messaging::new(store, SystemClock, notifier)
        .with_contact_request_limits(agents.contact_requests)
        .with_agent_chat_limits(agents.chat_limits)
        .with_session_chat_limits(agents.session_chat_limits)
        .with_attachments(attachments.is_some())
        .with_max_files_per_message(
            attachments.map_or(0, AttachmentSettings::max_files_per_message),
        )
        .with_audit(audit))
}

/// Reads and checks the audit settings that `lookup` names, and logs them without secrets.
/// Settings the checks refuse stop the service.
pub(crate) fn load(
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<AuditSettings, AuditStartupError> {
    let config = AuditConfig::from_lookup(&lookup).map_err(without_values)?;
    let warnings = config.validate().map_err(without_values)?;
    if config.enabled {
        check_preview(&lookup)?;
    }
    tracing::info!(enabled = config.enabled, "{}", config.redacted());
    for warning in warnings {
        tracing::warn!("{warning}");
    }
    Ok(AuditSettings::new(config))
}

/// Refuses audit turned on without the preview acknowledgement.
fn check_preview(lookup: impl Fn(&str) -> Option<String>) -> Result<(), AuditStartupError> {
    match lookup(PREVIEW_VARIABLE).as_deref() {
        Some("1") => Ok(()),
        _ => Err(AuditStartupError::Preview),
    }
}

/// The error without the values that a parse error quotes. The checks name paths only, so
/// their problems stay as they are.
fn without_values(error: ConfigError) -> AuditStartupError {
    match error {
        ConfigError::Parse(message) => AuditStartupError::Unreadable(location(&message)),
        other => AuditStartupError::Refused(other),
    }
}

/// Where a parse error happened: the setting, when the message starts with its path, and the
/// line and column.
fn location(message: &str) -> String {
    let path = message
        .split_once(':')
        .map(|(head, _)| head)
        .filter(|head| head.starts_with("audit.") && !head.contains(' '));
    let position = message
        .rfind(" at line ")
        .map_or("", |start| &message[start..]);
    match path {
        Some(path) => format!(" at {path}{position}"),
        None => position.to_string(),
    }
}

#[cfg(test)]
mod tests;
