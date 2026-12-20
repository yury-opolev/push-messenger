use super::*;
use push_tray_core::connections::push_mcp_connections::runtime::{
    diagnostics::PrivateDirectory, now,
};
use push_tray_core::diagnostics::{Config, Handle, Level};
use std::path::PathBuf;

struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::current_dir().unwrap().join(format!(
            ".diagnostics-startup-test-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn invalid_diagnostics_deadline_reports_error_without_aborting_startup() {
    let directory = Directory::new();
    let path = directory.0.join("tray.json");
    let default_dir = directory.0.join("bridge");
    std::fs::create_dir(&default_dir).unwrap();
    std::fs::write(default_dir.join("config.json"), "{}").unwrap();
    let invalid = Config {
        level: Level::Verbose,
        until: now() + 14 * 24 * 3600,
    };
    TrayConfig {
        diagnostics: Some(invalid.clone()),
        ..TrayConfig::default()
    }
    .save(&path)
    .unwrap();
    let mut attempted = Vec::new();
    let (state, effective) = load_diagnostics_config_with(&path, &default_dir, |log, config| {
        attempted.push(config.clone());
        if config.is_some() {
            return match Handle::open(&log.parent().unwrap().join("diagnostics"), config) {
                Ok(_) => panic!("invalid deadline must be refused"),
                Err(error) => Err(error),
            };
        }
        Ok(None::<Config>)
    })
    .unwrap();
    assert!(effective.is_none());
    assert_eq!(attempted, vec![Some(invalid.clone()), None]);
    assert!(
        state
            .config_error
            .as_deref()
            .unwrap()
            .contains("within seven days")
    );
    assert!(state.config_writable);
    assert!(
        state
            .config
            .instances
            .iter()
            .any(|instance| instance.dir == default_dir)
    );
    assert_eq!(TrayConfig::load(&path).unwrap().diagnostics, Some(invalid));
}

#[test]
fn valid_diagnostics_startup_preserves_committed_history_and_initializes_once() {
    let directory = Directory::new();
    let path = directory.0.join("tray.json");
    let default_dir = directory.0.join("bridge");
    let valid = Config {
        level: Level::Verbose,
        until: now() + 3600,
    };
    TrayConfig {
        diagnostics: Some(valid.clone()),
        ..TrayConfig::default()
    }
    .save(&path)
    .unwrap();
    let root = directory.0.join("diagnostics");
    let private = PrivateDirectory::open(&root).unwrap();
    private
        .write("connections.jsonl", b"current committed history\n")
        .unwrap();
    private
        .write("connections.1.jsonl", b"previous committed history\n")
        .unwrap();
    let mut calls = 0;
    let (state, handle) = load_diagnostics_config_with(&path, &default_dir, |log, config| {
        calls += 1;
        Handle::open(&log.parent().unwrap().join("diagnostics"), config)
    })
    .unwrap();
    assert_eq!(calls, 1);
    assert_eq!(handle.status().unwrap().until, Some(valid.until));
    assert!(state.config_error.is_none());
    assert_eq!(
        std::fs::read(root.join("connections.jsonl")).unwrap(),
        b"current committed history\n"
    );
    assert_eq!(
        std::fs::read(root.join("connections.1.jsonl")).unwrap(),
        b"previous committed history\n"
    );
}
