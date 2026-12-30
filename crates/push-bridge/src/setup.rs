//! `setup`: from a pasted code to a working agent. It writes the configuration, makes the
//! key and enrolls, and it finishes an earlier `setup` that stopped half-way. It never
//! opens or overwrites what it did not make.

mod lock;
mod request;
mod server;
#[cfg(test)]
mod tests;

use std::io::{BufRead, ErrorKind};
use std::path::Path;

use async_trait::async_trait;
use serde::Serialize;
use serde_json::json;

pub use lock::{lock_path, try_take};
pub use request::SetupRequest;
pub(crate) use request::server_address;
pub use server::ServerEnroller;

use crate::config::{Config, FILE_NAME as CONFIG_FILE, KeyConfig};
use crate::signer::SOFTWARE_KEY_FILE;
use crate::state::{FILE_NAME as STATE_FILE, StateFile};
use crate::whole_file;

/// Why `setup` stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupProblem {
    BadRequest,
    BadServer,
    BadName,
    AlreadySetUp,
    /// Another `setup` of this user runs.
    Busy,
    NoFolder,
    NoCoda,
    KeyFailed,
    CodeRefused,
    /// The server knows the key already. It stays inside the bridge: [`answer`] writes it
    /// as `already_set_up`.
    KeyInUse,
    /// The server has had too many tries. Trying again at once makes it worse.
    RateLimited,
    Unreachable,
    Failed,
}

/// The agent that `setup` connected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupDone {
    pub user_id: String,
    pub thumbprint: String,
}

/// The key and the network, so tests need neither.
#[async_trait]
pub trait Enroller: Send + Sync {
    /// Whether the key of `config` exists. It opens and makes nothing.
    async fn has_key(&self, config: &Config, dir: &Path) -> Result<bool, SetupProblem>;

    /// Opens the key, or makes it, and enrolls it with the owner's one-time code.
    async fn enroll(
        &self,
        config: &Config,
        dir: &Path,
        code: &str,
    ) -> Result<SetupDone, SetupProblem>;

    /// Signs in with the key alone, for a key that the server knows already.
    async fn sign_in(&self, config: &Config, dir: &Path) -> Result<SetupDone, SetupProblem>;
}

/// Sets the agent of `dir` up as the JSON object on `input` says. Nothing is written in
/// `dir` before the request and the folder are checked. From the first look at the folder
/// to the stored id it holds the lock file `lock` ([`lock_path`]).
pub async fn run(
    dir: &Path,
    lock: &Path,
    input: &mut dyn BufRead,
    enroller: &dyn Enroller,
) -> Result<SetupDone, SetupProblem> {
    let request = SetupRequest::read(input)?;
    let config = request.config()?;
    let _lock = lock::take(lock)?;
    let is_repeated = made_by_setup(dir, &config.key)?;
    if !is_repeated && enroller.has_key(&config, dir).await? {
        return Err(SetupProblem::AlreadySetUp);
    }
    write_config(dir, &config)?;
    let done = match enroller.enroll(&config, dir, &request.code).await {
        // The server took an earlier code, and its answer was lost.
        Err(SetupProblem::KeyInUse) if is_repeated => enroller.sign_in(&config, dir).await?,
        Err(SetupProblem::KeyInUse) => {
            // The key belongs to another folder: this one must not pass for its own.
            std::fs::remove_file(dir.join(CONFIG_FILE))
                .map_err(|_| failed("config.json could not be removed"))?;
            return Err(SetupProblem::KeyInUse);
        }
        result => result?,
    };
    store_user(dir, &done.user_id)?;
    Ok(done)
}

/// [`run`] with this process's standard input, the user's lock and the real server.
pub async fn run_process(dir: &Path) -> Result<SetupDone, SetupProblem> {
    let mut input = std::io::stdin().lock();
    run(dir, &lock_path(), &mut input, &ServerEnroller).await
}

/// Whether an earlier `setup` with the same key stopped half-way in `dir`; false for a
/// new folder. A folder with an agent that works, or with a file that `setup` did not
/// make, is refused.
fn made_by_setup(dir: &Path, key: &KeyConfig) -> Result<bool, SetupProblem> {
    let refused = SetupProblem::AlreadySetUp;
    let state_path = dir.join(STATE_FILE);
    let state = StateFile::load(&state_path).map_err(|_| refused)?;
    if state.get().enrolled_user_id.is_some() {
        return Err(refused);
    }
    let config_path = dir.join(CONFIG_FILE);
    if is_there(&config_path) {
        let earlier = Config::load(&config_path).map_err(|_| refused)?;
        return if earlier.key == *key {
            Ok(true)
        } else {
            Err(refused)
        };
    }
    // `setup` writes the configuration first, so these are not its own.
    if is_there(&state_path) || is_there(&dir.join(SOFTWARE_KEY_FILE)) {
        return Err(refused);
    }
    Ok(false)
}

/// Whether something has this path, also when it cannot be read.
fn is_there(path: &Path) -> bool {
    !matches!(
        std::fs::symlink_metadata(path),
        Err(error) if error.kind() == ErrorKind::NotFound
    )
}

pub(crate) fn write_config(dir: &Path, config: &Config) -> Result<(), SetupProblem> {
    let json = serde_json::to_vec_pretty(config)
        .map_err(|_| failed("a path cannot be written in config.json"))?;
    whole_file::write(&dir.join(CONFIG_FILE), &json)
        .map_err(|_| failed("config.json could not be written"))
}

/// Stores the agent's id. The file is read again, because the enroller wrote the device
/// into it.
fn store_user(dir: &Path, user_id: &str) -> Result<(), SetupProblem> {
    StateFile::load(&dir.join(STATE_FILE))
        .and_then(|state| state.update(|state| state.enrolled_user_id = Some(user_id.to_owned())))
        .map_err(|_| failed("state.json could not be written"))
}

/// Says on standard error what failed, for a person who looks for the cause. The text is
/// fixed, so nothing from the server or the request can get into it.
fn failed(what: &'static str) -> SetupProblem {
    eprintln!("push-agent-bridge: {what}");
    SetupProblem::Failed
}

/// The one line for the caller.
pub fn answer(result: &Result<SetupDone, SetupProblem>) -> String {
    match result {
        Ok(done) => json!({
            "ok": true,
            "user_id": done.user_id,
            "thumbprint": done.thumbprint,
        }),
        Err(SetupProblem::KeyInUse) => json!({"ok": false, "code": SetupProblem::AlreadySetUp}),
        Err(problem) => json!({"ok": false, "code": problem}),
    }
    .to_string()
}
