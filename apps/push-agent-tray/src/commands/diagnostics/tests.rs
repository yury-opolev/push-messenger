use super::*;
use push_tray_core::connections::push_mcp_connections::runtime::diagnostics::{
    PrivateDirectory, connection_hash,
};
use push_tray_core::tray_config::TrayConfig;
use std::path::PathBuf;

struct Directory(PathBuf);

impl Directory {
    fn new() -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::current_dir().unwrap().join(format!(
            ".diagnostic-toggle-test-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir(&root).unwrap();
        Self(root)
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

fn enabled_history() -> (
    Directory,
    push_tray_core::diagnostics::Handle,
    Config,
    String,
) {
    let directory = Directory::new();
    let root = directory.0.join("diagnostics");
    let config = Config {
        level: Level::Verbose,
        until: push_tray_core::connections::push_mcp_connections::runtime::now() + 3600,
    };
    let handle = push_tray_core::diagnostics::Handle::open(&root, Some(config.clone())).unwrap();
    let private = PrivateDirectory::open(&root).unwrap();
    for (name, epoch) in [("connections.1.jsonl", 1), ("connections.jsonl", 2)] {
        let record = serde_json::json!({
            "timestamp": 100, "identity": {"connection": connection_hash("notes"), "epoch": epoch,
            "attempt": "5de8e04c-23be-49c9-a17a-2421e8ea74f7"},
            "stage": "refresh", "outcome": "failed", "detail": {"http_status": 400}
        });
        private
            .write(name, format!("{record}\n").as_bytes())
            .unwrap();
    }
    let before = handle.copy("notes", 10).unwrap();
    assert_eq!(before.lines().count(), 2);
    (directory, handle, config, before)
}

#[test]
fn rejected_switch_keeps_diagnostic_history_and_runtime_enabled() {
    let (_directory, handle, previous, before) = enabled_history();
    let result = persist_diagnostics(&handle, None, |_| Err(crate::app::SWITCHING.to_owned()));
    assert_eq!(result.unwrap_err(), crate::app::SWITCHING);
    assert!(handle.status().unwrap().enabled);
    assert_eq!(handle.status().unwrap().until, Some(previous.until));
    assert_eq!(handle.copy("notes", 10).unwrap(), before);
}

#[test]
fn failed_config_save_keeps_diagnostic_history_and_runtime_consistent() {
    let (directory, handle, previous, before) = enabled_history();
    let mut stored = TrayConfig {
        diagnostics: Some(previous.clone()),
        ..TrayConfig::default()
    };
    let result = persist_diagnostics(&handle, None, |config| {
        let mut edited = stored.clone();
        edited.diagnostics = config;
        edited
            .save(&directory.0)
            .map_err(|_| "Synthetic config save failed.".to_owned())?;
        stored = edited;
        Ok(true)
    });
    assert_eq!(result.unwrap_err(), "Synthetic config save failed.");
    assert_eq!(stored.diagnostics, Some(previous));
    assert!(handle.status().unwrap().enabled);
    assert_eq!(handle.copy("notes", 10).unwrap(), before);
}
