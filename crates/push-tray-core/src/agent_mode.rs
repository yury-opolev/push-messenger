//! How an agent asks before it uses a tool: read from the bridge's `config.json`, and
//! changed by the bridge's own `set-mode` command. The tray never writes that file.

#[cfg(test)]
mod tests;

use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agent_setup::run::run;
use crate::bridge_config;
use crate::supervisor::InstanceView;

const GENERAL: &str = "The mode could not be changed. Try again.";

/// The mode of each new session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DefaultMode {
    #[default]
    #[serde(rename = "default")]
    Ask,
    #[serde(rename = "acceptEdits")]
    AcceptEdits,
    #[serde(rename = "plan")]
    Plan,
    /// Every tool runs and nobody is asked.
    #[serde(rename = "bypassPermissions")]
    Yolo,
}

/// The setting as the page reads and sends it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ModeSetting {
    pub mode: DefaultMode,
    /// In [`DefaultMode::Yolo`], texts of the owner's own agents still reach the agent.
    pub own_agents: bool,
}

/// The setting as the bridge names it.
#[derive(Serialize)]
pub(crate) struct BridgeMode {
    default_permission_mode: DefaultMode,
    own_agents_in_bypass: bool,
}

impl From<ModeSetting> for BridgeMode {
    fn from(setting: ModeSetting) -> Self {
        Self {
            default_permission_mode: setting.mode,
            own_agents_in_bypass: setting.own_agents,
        }
    }
}

#[derive(Deserialize)]
struct Answer {
    ok: bool,
    code: Option<String>,
}

/// The setting of the agent in `dir`. `None` when it has none: only Coda takes its mode from
/// the bridge.
pub fn read(dir: &Path) -> Option<ModeSetting> {
    let config = bridge_config::read(dir)?;
    if config.get("backend")? != "coda" {
        return None;
    }
    let mode = config.get("default_permission_mode").cloned();
    Some(ModeSetting {
        mode: serde_json::from_value(mode.unwrap_or_else(|| "default".into())).ok()?,
        own_agents: config.get("own_agents_in_bypass") == Some(&Value::Bool(true)),
    })
}

/// `config.json` changed after the running bridge started, so the bridge does not use it yet.
pub fn is_restart_due(view: &InstanceView) -> bool {
    let started_at = match &view.status {
        Some(status) if view.connected && status.started_at > 0 => status.started_at,
        _ => return false,
    };
    std::fs::metadata(view.dir.join("config.json"))
        .and_then(|file| file.modified())
        .ok()
        .and_then(|changed| changed.duration_since(UNIX_EPOCH).ok())
        .is_some_and(|changed| changed.as_millis() > started_at.unsigned_abs().into())
}

/// The agent uses tools now and asks nobody, as its running bridge says. That can come from
/// the default or from the chat.
pub fn is_in_yolo(view: &InstanceView) -> bool {
    let status = view.status.as_ref().filter(|_| view.connected);
    status.is_some_and(|status| status.approvals_off)
}

/// The agent's name for the menu and the tooltip, with the sign of yolo.
pub fn signed_name(view: &InstanceView) -> String {
    let sign = if is_in_yolo(view) { " (yolo)" } else { "" };
    format!("{}{sign}", view.name)
}

/// Asks the bridge to write `setting` for the agent in `dir`. A running bridge uses it from
/// its next start on.
pub fn set(
    bridge_exe: &Path,
    dir: &Path,
    setting: ModeSetting,
    limit: Duration,
) -> Result<(), String> {
    let input = serde_json::to_vec(&BridgeMode::from(setting)).map_err(|_| GENERAL.to_owned())?;
    let line = run(bridge_exe, (dir, "set-mode"), input, limit);
    let answer: Option<Answer> = line.and_then(|line| serde_json::from_slice(&line).ok());
    match answer {
        Some(answer) if answer.ok => Ok(()),
        answer => Err(sentence_of(answer.and_then(|answer| answer.code).as_deref()).to_owned()),
    }
}

fn sentence_of(code: Option<&str>) -> &'static str {
    match code {
        Some("bad_config") => "The agent's config.json is not valid. Open it and correct it first.",
        Some("not_coda") => "Only Coda takes its mode from here.",
        _ => GENERAL,
    }
}
