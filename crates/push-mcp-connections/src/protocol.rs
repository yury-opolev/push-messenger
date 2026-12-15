//! Per-user protocol registration. Journals contain only previous OS handler settings.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[cfg(target_os = "macos")]
#[path = "protocol/macos_callback.rs"]
mod macos_callback;
#[cfg(windows)]
#[path = "protocol/windows.rs"]
mod platform;
#[cfg(target_os = "linux")]
#[path = "protocol/linux.rs"]
mod platform;
#[cfg(target_os = "macos")]
#[path = "protocol/macos.rs"]
mod platform;
#[cfg(target_os = "macos")]
pub use macos_callback::run_callback_receiver;

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Registration {
    Ready,
    Conflict {
        handler: String,
        confirmation: String,
    },
    Error {
        message: String,
    },
}

#[derive(Serialize, Deserialize)]
struct Journal {
    previous: platform::Snapshot,
    installed: platform::Snapshot,
}

pub struct Registrations {
    root: PathBuf,
    exe: PathBuf,
    gate: Mutex<()>,
}

impl Registrations {
    pub fn new(root: PathBuf, exe: PathBuf) -> Self {
        Self {
            root,
            exe,
            gate: Mutex::new(()),
        }
    }

    fn path(&self, scheme: &str) -> Result<PathBuf, String> {
        let uri = crate::private_redirect(&format!("{scheme}://auth"))?;
        if uri.scheme() != scheme {
            return Err("invalid registration scheme".into());
        }
        Ok(self.root.join(format!("scheme-{scheme}.json")))
    }

    fn journal(&self, path: &Path) -> Result<Option<Journal>, String> {
        use std::io::Read;
        match std::fs::File::open(path) {
            Ok(file) => {
                let mut bytes = Vec::new();
                file.take(8 * 1024 * 1024 + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|_| "Cannot read protocol restoration journal")?;
                if bytes.len() > 8 * 1024 * 1024 {
                    return Err("Protocol restoration journal is too large".into());
                }
                serde_json::from_slice(&bytes)
                    .map(Some)
                    .map_err(|_| "Cannot read protocol restoration journal".into())
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err("Cannot read protocol restoration journal".into()),
        }
    }

    /// Confirmation is bound to the exact observed foreign registration, not a boolean.
    pub fn ensure(&self, scheme: &str, confirmation: Option<&str>) -> Result<Registration, String> {
        let _guard = self
            .gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let path = self.path(scheme)?;
        let current = platform::snapshot(scheme)?;
        let old = self.journal(&path)?;
        let owned = old
            .as_ref()
            .is_some_and(|j| platform::owned(&current, &j.installed));
        let installed = platform::desired(scheme, &self.exe, &current)?;
        if owned && platform::owned(&current, &installed) {
            return platform::usable(scheme, &self.exe, &current).map(|()| Registration::Ready);
        }
        let fingerprint = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&current).unwrap())
        );
        if !owned
            && let Some(handler) = platform::handler(&current)
            && confirmation != Some(&fingerprint)
        {
            return Ok(Registration::Conflict {
                handler,
                confirmation: fingerprint,
            });
        }
        // Write the restoration record before the OS registration. No callback is written.
        std::fs::create_dir_all(&self.root)
            .map_err(|_| "Cannot create protocol journal directory")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&self.root, std::fs::Permissions::from_mode(0o700))
                .map_err(|_| "Cannot protect protocol journal directory")?;
        }
        let previous = if owned {
            old.expect("owned journal").previous
        } else {
            current.clone()
        };
        let journal = Journal {
            previous,
            installed: installed.clone(),
        };
        let next = path.with_extension("json.new");
        use std::io::Write;
        let mut file =
            std::fs::File::create(&next).map_err(|_| "Cannot save protocol restoration journal")?;
        file.write_all(&serde_json::to_vec(&journal).unwrap())
            .and_then(|()| file.sync_all())
            .map_err(|_| "Cannot save protocol restoration journal")?;
        drop(file);
        std::fs::rename(&next, &path).map_err(|_| "Cannot save protocol restoration journal")?;
        if platform::snapshot(scheme)? != current {
            return Err("Protocol handler changed; retry confirmation".into());
        }
        platform::apply(scheme, &installed)?;
        platform::usable(scheme, &self.exe, &platform::snapshot(scheme)?)?;
        Ok(Registration::Ready)
    }

    pub fn remove(&self, scheme: &str) -> Result<(), String> {
        let _guard = self
            .gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let path = self.path(scheme)?;
        let Some(journal) = self.journal(&path)? else {
            return Ok(());
        };
        let current = platform::snapshot(scheme)?;
        if platform::owned(&current, &journal.installed) {
            platform::apply(scheme, &journal.previous)?;
        } else if current != journal.previous {
            // Never undo a newer choice made outside this application.
            return Err("Protocol handler changed externally; previous settings kept in restoration journal".into());
        }
        std::fs::remove_file(path).map_err(|_| "Cannot remove protocol restoration journal".into())
    }

    pub fn retain(&self, schemes: &[String]) -> Result<(), String> {
        let entries = match std::fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(_) => return Err("Cannot read protocol restoration journals".into()),
        };
        for entry in entries {
            let path = entry
                .map_err(|_| "Cannot read protocol restoration journals")?
                .path();
            if path.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            let scheme = path
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| s.strip_prefix("scheme-"))
                .ok_or("Invalid protocol journal name")?;
            if !schemes.iter().any(|s| s == scheme) {
                self.remove(scheme)?;
            }
        }
        Ok(())
    }
}
