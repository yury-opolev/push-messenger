//! The core's options from the configuration.

use std::path::{Path, PathBuf};

use crate::config::Config;
use crate::core::BridgeOptions;

/// Where the agent may work, how it starts and where the owner's files go. `dir` is the
/// bridge's folder; `folders` are the roots and the default folder (see [`Config::folders`]).
pub fn bridge_options(
    config: &Config,
    dir: &Path,
    folders: (Vec<PathBuf>, PathBuf),
) -> BridgeOptions {
    if config.loop_guard_turns.is_some() {
        tracing::info!(event = "setting_ignored", name = "loop_guard_turns");
    }
    if config.connections.as_ref().is_some_and(names_something) {
        tracing::warn!(event = "setting_ignored", name = "connections");
    }
    let (roots, default_folder) = folders;
    BridgeOptions {
        files: Some(
            config
                .files
                .setup(&default_folder, &dir.join("send-staging")),
        ),
        roots,
        default_folder,
        default_mode: config.default_permission_mode,
        own_agents_in_bypass: config.own_agents_in_bypass,
    }
}

fn names_something(old: &serde_json::Value) -> bool {
    !old.is_null() && old.as_array().is_none_or(|names| !names.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;

    fn config(dir: &TestDir, files: serde_json::Value) -> Config {
        let text = serde_json::json!({
            "api_url": "https://push.example",
            "key": {"name": "agent"},
            "backend": "echo",
            "roots": [dir.path().join("root")],
            "default_folder": "work",
            "files": files,
        });
        serde_json::from_value(text).unwrap()
    }

    fn options(config: &Config, dir: &TestDir) -> BridgeOptions {
        let folders = config.folders(dir.path()).unwrap();
        bridge_options(config, dir.path(), folders)
    }

    #[test]
    fn the_inbox_follows_the_configuration_inside_the_default_folder() {
        let dir = TestDir::new();
        dir.mkdir("root/work");
        let defaults = options(&config(&dir, serde_json::json!({})), &dir);
        let files = defaults.files.unwrap();
        assert!(files.inbox.ends_with(Path::new("work").join(".push-inbox")));
        assert_eq!(files.max_bytes, crate::files::config::DEFAULT_INBOX_BYTES);
        let said = serde_json::json!({"inbox": "in/box", "inbox_max_bytes": 5_000});
        let said = options(&config(&dir, said), &dir);
        let files = said.files.unwrap();
        assert!(
            files
                .inbox
                .ends_with(Path::new("work").join("in").join("box"))
        );
        assert_eq!(files.max_bytes, 5_000);
    }

    #[test]
    fn the_old_loop_guard_key_is_named_in_the_log_once() {
        let dir = TestDir::new();
        dir.mkdir("root/work");
        let mut config = config(&dir, serde_json::json!({}));
        let logs = crate::test_logs::CapturedLogs::start("info");
        options(&config, &dir);
        assert!(!logs.text().contains("loop_guard_turns"), "{}", logs.text());
        config.loop_guard_turns = serde_json::from_str("20").unwrap();
        options(&config, &dir);
        assert_eq!(logs.text().matches("loop_guard_turns").count(), 1);
    }

    #[test]
    fn the_old_connections_of_the_tray_are_named_in_the_log_when_there_were_some() {
        let dir = TestDir::new();
        dir.mkdir("root/work");
        let mut config = config(&dir, serde_json::json!({}));
        let logs = crate::test_logs::CapturedLogs::start("info");
        for none in ["null", "[]"] {
            config.connections = serde_json::from_str(none).unwrap();
            options(&config, &dir);
        }
        assert!(!logs.text().contains("connections"), "{}", logs.text());
        config.connections = serde_json::from_str(r#"["notes"]"#).unwrap();
        options(&config, &dir);
        assert_eq!(logs.text().matches("connections").count(), 1);
    }

    #[test]
    fn an_inbox_outside_the_roots_fails_the_validation_of_the_configuration() {
        let dir = TestDir::new();
        dir.mkdir("root/work");
        let inside = config(&dir, serde_json::json!({"inbox": "in"}));
        assert!(inside.validate().is_ok());
        let outside = config(&dir, serde_json::json!({"inbox": "../../elsewhere"}));
        let error = outside.validate().unwrap_err().to_string();
        assert!(
            error.contains("files.inbox is outside the roots"),
            "{error}"
        );
        let zero = config(&dir, serde_json::json!({"inbox_max_bytes": 0}));
        assert!(zero.validate().is_err());
    }
}
