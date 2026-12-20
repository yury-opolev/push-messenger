//! Bounded desktop diagnostics. Dynamic messages and field values are never persisted.
use std::fs::{File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Mutex;

use tracing::field::{Field, Visit};
use tracing_subscriber::prelude::*;

mod config;
mod controller;
#[cfg(test)]
mod test_directory;
#[cfg(test)]
mod typed_default_tests;
mod verbose_layer;
pub use config::{Config, Level};
pub use controller::{Handle, Status};

const MAX_BYTES: u64 = 1024 * 1024;
const EVENTS: &[&str] = &[
    "oauth_callback",
    "tray_started",
    "tray_diagnostic",
    "tray_supervisor_busy",
    "tray_tasks_list_failed",
    "tray_update_failed",
    "tray_notification_failed",
    "tray_window_save_failed",
    "supervisor_quit",
    "bridge_spawned",
    "bridge_spawn_failed",
    "bridge_exited",
    "bridge_disconnected",
];
const STAGES: &[&str] = &[
    "discovery",
    "authorize_opened",
    "callback",
    "token_exchange",
    "id_verify",
    "key_write",
    "file_write",
    "retire",
    "cleanup",
    "index_read",
    "record_read",
    "decrypt",
    "binding_check",
    "refresh",
    "re_save",
    "adapter_connect",
    "upstream_request",
];

/// Install logging with the effective temporary diagnostics config.
pub fn init(path: &Path, config: Option<Config>) -> Result<Handle, String> {
    let layer = Diagnostics::open(path, MAX_BYTES)
        .map_err(|_| "Cannot open the tray diagnostics log.".to_owned())?;
    let handle = Handle::open(&private_root(path)?, config)?;
    tracing_subscriber::registry()
        .with(layer)
        .with(verbose_layer::VerboseLayer {
            handle: handle.clone(),
        })
        .try_init()
        .map_err(|_| "Cannot initialize tray diagnostics.".to_owned())?;
    Ok(handle)
}

fn private_root(path: &Path) -> Result<std::path::PathBuf, String> {
    let root = path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("diagnostics");
    let root = if root.is_absolute() {
        root
    } else {
        std::env::current_dir()
            .map_err(|_| "Cannot locate private diagnostics directory.")?
            .join(root)
    };
    Ok(root)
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
    stage: Option<&'static str>,
    os_error: Option<u64>,
    http_status: Option<u64>,
    oauth_code: Option<u64>,
}

impl Visit for Categories {
    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "event" => self.event = EVENTS.iter().copied().find(|allowed| *allowed == value),
            "stage" => self.stage = STAGES.iter().copied().find(|allowed| *allowed == value),
            "outcome" => {
                self.outcome = ["started", "ok", "failed", "cancelled", "refused"]
                    .into_iter()
                    .find(|allowed| *allowed == value);
            }
            "detail" if value.len() <= 4096 => self.read_details(value),
            _ => {}
        };
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        match field.name() {
            "os_error" if value <= u64::from(u32::MAX) => self.os_error = Some(value),
            "http_status" if (100..600).contains(&value) => self.http_status = Some(value),
            "oauth_code" if value <= u64::from(u32::MAX) => self.oauth_code = Some(value),
            _ => {}
        };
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

impl Categories {
    fn read_details(&mut self, value: &str) {
        use push_mcp_connections::runtime::diagnostics::{Details, Stage};
        if let Some(stage) = self
            .stage
            .and_then(|stage| serde_json::from_value::<Stage>(stage.into()).ok())
            && let Ok(details) = serde_json::from_str::<Details>(value)
            && details.valid_for(stage)
        {
            self.os_error = details.os_error.map(u64::from);
            self.http_status = details.http_status.map(u64::from);
            self.oauth_code = details.oauth_code.map(u64::from);
        }
    }

    fn details(&self) -> String {
        let mut details = self.stage.unwrap_or("-").to_owned();
        for (name, value) in [
            ("os_error", self.os_error),
            ("http_status", self.http_status),
            ("oauth_code", self.oauth_code),
        ] {
            if let Some(value) = value {
                details.push_str(&format!(" {name}={value}"));
            }
        }
        details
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
            "{} {} {} {}:{} {} {} {}\n",
            push_mcp_connections::runtime::now(),
            metadata.level(),
            metadata.target(),
            metadata.file().unwrap_or("unknown"),
            metadata.line().unwrap_or(0),
            categories.event.unwrap_or("tray_diagnostic"),
            categories.outcome.unwrap_or("-"),
            categories.details()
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

    #[test]
    fn default_diagnostics_keep_safe_stage_and_numeric_failure_details() {
        let dir = crate::test_dir::TestDir::new();
        let path = dir.path().join("tray.log");
        let subscriber =
            tracing_subscriber::registry().with(Diagnostics::open(&path, 4096).unwrap());
        tracing::subscriber::with_default(subscriber, || {
            tracing::warn!(
                event = "tray_diagnostic",
                stage = "key_write",
                os_error = 8_u64,
                http_status = 400_u64,
                oauth_code = 90009_u64,
                error_description = "TOKEN_SECRET STATE_SECRET",
                url = "https://example.test/?code=CODE_SECRET"
            );
            tracing::warn!(
                event = "tray_diagnostic",
                stage = "STAGE_SECRET",
                os_error = u64::MAX,
                http_status = 999_u64,
                oauth_code = u64::MAX
            );
        });
        let text = std::fs::read_to_string(path).unwrap();
        assert!(text.contains("key_write"));
        assert!(text.contains("os_error=8"));
        assert!(text.contains("http_status=400"));
        assert!(text.contains("oauth_code=90009"));
        assert!(!text.contains("SECRET") && !text.contains("https:"));
        assert!(!text.contains("http_status=999") && !text.contains(&u64::MAX.to_string()));
    }
}
