//! Bounded desktop diagnostics. Dynamic messages and field values are never persisted.
use std::fs::{File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Mutex;

use tracing::field::{Field, Visit};
use tracing_subscriber::prelude::*;

const MAX_BYTES: u64 = 1024 * 1024;

pub fn init(path: &Path) -> Result<(), String> {
    let layer = Diagnostics::open(path, MAX_BYTES)
        .map_err(|_| "Cannot open the tray diagnostics log.".to_owned())?;
    tracing_subscriber::registry()
        .with(layer)
        .try_init()
        .map_err(|_| "Cannot initialize tray diagnostics.".to_owned())
}

struct Diagnostics {
    file: Mutex<File>,
    limit: u64,
}

impl Diagnostics {
    fn open(path: &Path, limit: u64) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(path)?;
        if file.metadata()?.len() > limit {
            file.set_len(0)?;
        }
        Ok(Self {
            file: Mutex::new(file),
            limit,
        })
    }

    fn write(&self, line: &str) -> io::Result<()> {
        let mut file = self
            .file
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if file.metadata()?.len().saturating_add(line.len() as u64) > self.limit {
            file.set_len(0)?;
        }
        file.seek(SeekFrom::End(0))?;
        file.write_all(line.as_bytes())?;
        file.flush()
    }
}

#[derive(Default)]
struct Categories {
    event: Option<&'static str>,
    outcome: Option<&'static str>,
}

impl Visit for Categories {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "event" {
            self.event = match value {
                "oauth_callback" => Some("oauth_callback"),
                "tray_started" => Some("tray_started"),
                "tray_diagnostic" => Some("tray_diagnostic"),
                "tray_supervisor_busy" => Some("tray_supervisor_busy"),
                "tray_tasks_list_failed" => Some("tray_tasks_list_failed"),
                "tray_update_failed" => Some("tray_update_failed"),
                "tray_notification_failed" => Some("tray_notification_failed"),
                "tray_window_save_failed" => Some("tray_window_save_failed"),
                "supervisor_quit" => Some("supervisor_quit"),
                "bridge_spawned" => Some("bridge_spawned"),
                "bridge_spawn_failed" => Some("bridge_spawn_failed"),
                "bridge_exited" => Some("bridge_exited"),
                "bridge_disconnected" => Some("bridge_disconnected"),
                _ => None,
            };
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "outcome" {
            self.outcome = match format!("{value:?}").as_str() {
                "Accepted" => Some("accepted"),
                "ProviderError" => Some("provider_error"),
                "NoPending" => Some("no_pending"),
                "Expired" => Some("expired"),
                "StateMismatch" => Some("state_mismatch"),
                "RedirectMismatch" => Some("redirect_mismatch"),
                "InvalidParameters" => Some("invalid_parameters"),
                _ => None,
            };
        }
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Diagnostics {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        let metadata = event.metadata();
        if !metadata.target().starts_with("push_") || *metadata.level() > tracing::Level::INFO {
            return;
        }
        let mut categories = Categories::default();
        event.record(&mut categories);
        let line = format!(
            "{} {} {} {}:{} {} {}\n",
            push_mcp_connections::runtime::now(),
            metadata.level(),
            metadata.target(),
            metadata.file().unwrap_or("unknown"),
            metadata.line().unwrap_or(0),
            categories.event.unwrap_or("tray_diagnostic"),
            categories.outcome.unwrap_or("-")
        );
        if self.write(&line).is_err() {
            eprintln!("push-agent-tray: cannot write tray diagnostics log");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostics_persist_only_safe_categories_and_remain_bounded() {
        #[derive(Debug)]
        enum Outcome {
            StateMismatch,
        }
        let dir = crate::test_dir::TestDir::new();
        let path = dir.path().join("tray.log");
        let layer = Diagnostics::open(&path, 1024).unwrap();
        let subscriber = tracing_subscriber::registry().with(layer);
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(
                event = "oauth_callback",
                outcome = ?Outcome::StateMismatch,
                code = "CODE_SECRET",
                state = "STATE_SECRET",
                access_token = "TOKEN_SECRET",
                session_state = "SESSION_SECRET",
                client_info = "CLIENT_SECRET",
                trace_id = "TRACE_SECRET",
                error_uri = "https://example.test/ERROR_SECRET",
                url = "https://example.test/?code=CODE_SECRET&state=STATE_SECRET",
                "provider error: refresh_token=TOKEN_SECRET"
            );
            let first = std::fs::read_to_string(&path).unwrap();
            assert!(first.contains("oauth_callback"));
            assert!(first.contains("state_mismatch"));
            assert!(!first.contains("SECRET") && !first.contains('?'));
            for _ in 0..100 {
                tracing::warn!(event = "tray_diagnostic", error = "secret");
            }
            tracing::info!(event = "oauth_callback", outcome = ?push_mcp_connections::State::Ready);
        });
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.len() <= 1024);
        for forbidden in [
            "SECRET", "secret", "code=", "state=", "token", "https:", "?",
        ] {
            assert!(!text.contains(forbidden), "{text}");
        }
        assert!(text.lines().last().unwrap().contains("oauth_callback"));
    }

    #[test]
    fn diagnostics_report_unwritable_paths() {
        let dir = crate::test_dir::TestDir::new();
        assert!(Diagnostics::open(dir.path(), 1024).is_err());
    }
}
