//! `set-mode`: changes how Coda asks before it uses a tool, in `config.json`. A program on
//! this computer, such as a control client, gives it one JSON object on standard input. There is no
//! way to it from the chat, so a stolen messenger session cannot switch approvals off for
//! good.

use std::io::{BufRead, Read};
use std::path::Path;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::backend::PermissionMode;
use crate::config::{BackendKind, Config, FILE_NAME};
use crate::setup::write_config;

/// The most that is read from standard input.
const MAX_REQUEST_BYTES: u64 = 4 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModeSetting {
    pub default_permission_mode: PermissionMode,
    pub own_agents_in_bypass: bool,
}

/// Why nothing was changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModeProblem {
    BadRequest,
    /// `config.json` is missing, cannot be read or is not valid.
    BadConfig,
    /// Only Coda takes its mode from the bridge.
    NotCoda,
    /// Only Claude has a setting for its tools.
    NotClaude,
    /// `config.json` could not be written.
    Failed,
}

/// Writes the setting on `input` to the `config.json` of `dir`. A running bridge reads it at
/// its next start.
pub fn run(dir: &Path, input: &mut dyn BufRead) -> Result<(), ModeProblem> {
    let setting: ModeSetting = read(input).ok_or(ModeProblem::BadRequest)?;
    let loaded = Config::load(&dir.join(FILE_NAME));
    let mut config = loaded.map_err(|_| ModeProblem::BadConfig)?;
    if config.backend != BackendKind::Coda {
        return Err(ModeProblem::NotCoda);
    }
    config.default_permission_mode = setting.default_permission_mode;
    config.own_agents_in_bypass = setting.own_agents_in_bypass;
    config.validate().map_err(|_| ModeProblem::BadConfig)?;
    write_config(dir, &config).map_err(|_| ModeProblem::Failed)
}

/// The one JSON object on `input`.
pub(crate) fn read<T: DeserializeOwned>(input: &mut dyn BufRead) -> Option<T> {
    let mut text = String::new();
    input
        .take(MAX_REQUEST_BYTES)
        .read_to_string(&mut text)
        .ok()?;
    serde_json::from_str(&text).ok()
}

/// The one line for the caller.
pub fn answer(result: Result<(), ModeProblem>) -> String {
    match result {
        Ok(()) => json!({"ok": true}),
        Err(problem) => json!({"ok": false, "code": problem}),
    }
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;

    const YOLO: &str =
        r#"{"default_permission_mode":"bypassPermissions","own_agents_in_bypass":true}"#;

    fn folder(backend: &str) -> TestDir {
        let dir = TestDir::new();
        dir.mkdir("root");
        let config = json!({
            "api_url": "https://push.example",
            "key": {"name": "agent"},
            "backend": backend,
            "coda": {"exe": "coda"},
            "roots": [dir.path().join("root")],
            "default_folder": dir.path().join("root"),
            "loop_guard_turns": 7,
        });
        std::fs::write(dir.path().join(FILE_NAME), config.to_string()).unwrap();
        dir
    }

    fn set(dir: &TestDir, text: &str) -> Result<(), ModeProblem> {
        run(dir.path(), &mut text.as_bytes())
    }

    fn config(dir: &TestDir) -> Config {
        Config::load(&dir.path().join(FILE_NAME)).unwrap()
    }

    #[test]
    fn the_mode_changes_and_everything_else_stays() {
        let dir = folder("coda");
        let mut expected = config(&dir);
        // A key that does nothing any more is not written again.
        expected.loop_guard_turns = None;
        assert_eq!(set(&dir, YOLO), Ok(()));
        expected.default_permission_mode = PermissionMode::BypassPermissions;
        expected.own_agents_in_bypass = true;
        assert_eq!(config(&dir), expected);
        let back = r#"{"default_permission_mode":"plan","own_agents_in_bypass":false}"#;
        assert_eq!(set(&dir, back), Ok(()));
        assert_eq!(config(&dir).default_permission_mode, PermissionMode::Plan);
        assert!(!config(&dir).own_agents_in_bypass);
        let text = std::fs::read_to_string(dir.path().join(FILE_NAME)).unwrap();
        assert!(!text.contains("own_agents"), "an older bridge reads it");
    }

    #[test]
    fn a_bad_request_changes_nothing() {
        let dir = folder("coda");
        let before = std::fs::read(dir.path().join(FILE_NAME)).unwrap();
        let unknown = YOLO.replace("bypassPermissions", "yolo");
        let extra = YOLO.replace('}', r#","api_url":"https://other.example"}"#);
        let long = format!("{}{YOLO}", " ".repeat(5_000));
        for text in ["", "{}", &unknown, &extra, &long] {
            assert_eq!(set(&dir, text), Err(ModeProblem::BadRequest), "{text}");
        }
        assert_eq!(std::fs::read(dir.path().join(FILE_NAME)).unwrap(), before);
    }

    #[test]
    fn only_a_valid_configuration_of_coda_is_changed() {
        assert_eq!(set(&folder("claude"), YOLO), Err(ModeProblem::NotCoda));
        assert_eq!(set(&TestDir::new(), YOLO), Err(ModeProblem::BadConfig));
        let dir = folder("coda");
        std::fs::remove_dir(dir.path().join("root")).unwrap();
        assert_eq!(set(&dir, YOLO), Err(ModeProblem::BadConfig));
    }

    #[test]
    fn the_answer_is_one_line_of_json() {
        assert_eq!(answer(Ok(())), r#"{"ok":true}"#);
        let refused = answer(Err(ModeProblem::NotCoda));
        assert_eq!(refused, r#"{"code":"not_coda","ok":false}"#);
    }
}
