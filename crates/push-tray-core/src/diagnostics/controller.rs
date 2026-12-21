use super::Config;
use push_mcp_connections::runtime::diagnostics::{PrivateDirectory, Record};
use serde::Serialize;
use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};

pub(super) const VERBOSE_BYTES: usize = 5 * 1024 * 1024;
const MAX_SECONDS: u64 = 7 * 24 * 60 * 60;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Status {
    pub enabled: bool,
    pub until: Option<u64>,
}

#[derive(Clone)]
pub struct Handle {
    shared: Arc<Shared>,
}

struct Shared {
    state: Mutex<State>,
    clock: fn() -> u64,
}

struct State {
    directory: PrivateDirectory,
    until: Option<u64>,
    limit: usize,
}

impl Handle {
    /// Open with the effective config and idle expiry, without installing tracing.
    pub fn open(root: &Path, config: Option<Config>) -> Result<Self, String> {
        let handle = Self::open_with(
            root,
            VERBOSE_BYTES,
            push_mcp_connections::runtime::now,
            config,
        )?;
        handle.start_expiration_task()?;
        Ok(handle)
    }

    fn open_with(
        root: &Path,
        limit: usize,
        clock: fn() -> u64,
        config: Option<Config>,
    ) -> Result<Self, String> {
        let handle = Self {
            shared: Arc::new(Shared {
                state: Mutex::new(State {
                    directory: PrivateDirectory::open(root)?,
                    until: None,
                    limit,
                }),
                clock,
            }),
        };
        handle.configure(config)?;
        Ok(handle)
    }

    pub fn configure(&self, config: Option<Config>) -> Result<Status, String> {
        let now = (self.shared.clock)();
        if config
            .as_ref()
            .is_some_and(|config| config.until > now.saturating_add(MAX_SECONDS))
        {
            return Err("Diagnostics deadline must be within seven days.".into());
        }
        let mut state = self.lock();
        state.until = config
            .filter(|config| config.until > now)
            .map(|config| config.until);
        if state.until.is_none() {
            state.clear()?;
        }
        Ok(state.status())
    }

    pub fn enable_24_hours(&self) -> Result<Status, String> {
        self.configure(Some(Config {
            level: super::Level::Verbose,
            until: (self.shared.clock)().saturating_add(24 * 60 * 60),
        }))
    }

    pub fn status(&self) -> Result<Status, String> {
        let mut state = self.lock();
        state.expire((self.shared.clock)())?;
        Ok(state.status())
    }

    pub fn copy(&self, connection: &str, last_n: usize) -> Result<String, String> {
        let mut state = self.lock();
        state.expire((self.shared.clock)())?;
        if state.until.is_none() {
            return Ok(String::new());
        }
        state.copy(connection, last_n.min(1000))
    }

    pub(super) fn record(&self, record: &Record) -> Result<(), String> {
        let mut state = self.lock();
        state.expire((self.shared.clock)())?;
        if state.until.is_some() && record.valid() {
            state.record(record)?;
        }
        Ok(())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn start_expiration_task(&self) -> Result<(), String> {
        let weak = Arc::downgrade(&self.shared);
        std::thread::Builder::new()
            .name("tray-diagnostics-expiry".into())
            .spawn(move || {
                while let Some(shared) = weak.upgrade() {
                    let _ = Handle { shared }.status();
                    std::thread::sleep(std::time::Duration::from_secs(1));
                }
            })
            .map(|_| ())
            .map_err(|_| "Cannot start diagnostics expiration.".into())
    }
}

impl State {
    fn status(&self) -> Status {
        Status {
            enabled: self.until.is_some(),
            until: self.until,
        }
    }

    fn expire(&mut self, now: u64) -> Result<(), String> {
        if self.until.is_some_and(|until| until <= now) {
            self.until = None;
        }
        if self.until.is_none() {
            self.clear()?;
        }
        Ok(())
    }

    fn clear(&self) -> Result<(), String> {
        let current = self.directory.remove("connections.jsonl");
        let rotated = self.directory.remove("connections.1.jsonl");
        let temporary = self.directory.cleanup_temporary();
        current.and(rotated).and(temporary)
    }

    fn record(&self, record: &Record) -> Result<(), String> {
        let mut line =
            serde_json::to_vec(record).map_err(|_| "Cannot serialize diagnostics record.")?;
        line.push(b'\n');
        if line.len() > self.limit {
            return Err("Diagnostics record exceeds its size limit.".into());
        }
        let mut current = self
            .directory
            .read("connections.jsonl", self.limit)?
            .unwrap_or_default();
        if current.len().saturating_add(line.len()) > self.limit {
            self.directory.write("connections.1.jsonl", &current)?;
            current.clear();
        }
        current.extend(line);
        self.directory.write("connections.jsonl", &current)
    }

    fn copy(&self, connection: &str, last_n: usize) -> Result<String, String> {
        let connection = push_mcp_connections::runtime::diagnostics::connection_hash(connection);
        let mut records = VecDeque::new();
        for name in ["connections.1.jsonl", "connections.jsonl"] {
            let bytes = self.directory.read(name, self.limit)?.unwrap_or_default();
            collect_records(&bytes, &connection, last_n, &mut records)?;
        }
        Ok(records.into_iter().collect())
    }
}

fn collect_records(
    bytes: &[u8],
    connection: &str,
    last_n: usize,
    records: &mut VecDeque<String>,
) -> Result<(), String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "Invalid diagnostics file.")?;
    for line in text.lines().filter(|line| line.len() <= 4096) {
        let Some(record) = serde_json::from_str::<Record>(line)
            .ok()
            .filter(Record::valid)
        else {
            continue;
        };
        if record.identity.connection == connection {
            let safe = serde_json::to_string(&record).map_err(|_| "Invalid diagnostics record.")?;
            records.push_back(format!("{safe}\n"));
            if records.len() > last_n {
                records.pop_front();
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod permissions_tests;
#[cfg(test)]
mod tests;
