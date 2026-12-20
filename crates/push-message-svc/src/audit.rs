//! The audit trail settings of message-svc (docs/audit-trail.md).
//!
//! The settings come from the mounted JSON file that `PUSH_AUDIT_CONFIG_FILE` names. They are
//! checked and logged once at startup. Without the variable, audit is off.
//!
//! Until the sink writer ships, audit is a preview: turning it on also needs
//! `PUSH_AUDIT_PREVIEW=1`, and settings that need the writer are refused.

use push_audit::{AttachmentMode, AuditConfig, ConfigError, EventFamily, SinkFailure};
use push_domain::audit::AuditSettings;
use push_domain::{Messaging, Notifier, Store, SystemClock};

use crate::config::AgentsConfig;
use crate::server::delta;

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
    #[error("message-svc cannot honour these audit settings yet: {}", .0.join("; "))]
    Unsupported(Vec<String>),
}

/// The messaging core with the agents' refusal delay, attachments when `attachments`, and the
/// audit settings from the environment. With audit off, it watches in the background for
/// conversations to tell that they are no longer recorded ([`crate::audit_run::watch`]).
pub(crate) fn messaging<S, N>(
    store: S,
    notifier: N,
    agents: &AgentsConfig,
    attachments: bool,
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
        .with_refusal_delay(delta(agents.refusal_min), delta(agents.refusal_max))
        .with_attachments(attachments)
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
        check_preview(&config, &lookup)?;
    }
    tracing::info!(enabled = config.enabled, "{}", config.redacted());
    for warning in warnings {
        tracing::warn!("{warning}");
    }
    Ok(AuditSettings::new(config))
}

/// Refuses audit turned on without the preview acknowledgement, and settings that need the
/// sink writer or the copy of attachment bytes, which do not exist yet.
fn check_preview(
    config: &AuditConfig,
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<(), AuditStartupError> {
    if lookup(PREVIEW_VARIABLE).as_deref() != Some("1") {
        return Err(AuditStartupError::Preview);
    }
    let mut unsupported = Vec::new();
    if config.on_sink_failure == SinkFailure::FailClosed {
        unsupported.push("audit.onSinkFailure failClosed needs the sink writer; use buffer");
    }
    if config.attachments == AttachmentMode::Bytes
        && config.include.contains(&EventFamily::Attachments)
    {
        unsupported.push(
            "audit.attachments bytes needs the copy of attachment bytes; use hash or metadata",
        );
    }
    if unsupported.is_empty() {
        Ok(())
    } else {
        Err(AuditStartupError::Unsupported(
            unsupported.into_iter().map(String::from).collect(),
        ))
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
