//! `computer connect`, `status` and `disconnect` (docs/computers.md): this computer belongs to a
//! person once, and then each session on it signs in with the computer's key.

mod browser;
mod callback;
#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use push_sdk::{ComputerApi, ComputerConnection, ConnectCode, SdkError};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub use browser::{Browser, SystemBrowser};
use callback::Callback;

use crate::config::{KeyConfig, KeyStorage};
use crate::setup::server_address;
use crate::signer::{Key, KeyError, delete_key, open_key};
use crate::whole_file;

/// What is known here about the connection.
const RECORD_FILE: &str = "computer.json";
/// How long the person has in the browser.
const PATIENCE: Duration = Duration::from_secs(300);
/// The server lets the person approve for ten minutes. This is longer, so that an approval in the
/// last seconds is seen.
const APPROVAL_PATIENCE: Duration = Duration::from_secs(630);
/// The pause between two questions about the approval.
const APPROVAL_PAUSE: Duration = Duration::from_secs(10);
/// The longest name that the server takes.
const NAME_CHARS: usize = 64;

/// Why a command stopped. Its name in snake case is the code that the caller reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Problem {
    BadServer,
    BadName,
    /// The server has no computers.
    NotOffered,
    /// The server names no web app: only a typed code connects.
    NoWebApp,
    /// The server takes no typed code: only the browser connects.
    NoTypedCodes,
    /// Nobody agreed in the browser, or approved the computer, in time.
    TimedOut,
    /// The person declined the computer, or approved it too late.
    NotApproved,
    KeyFailed,
    /// The code is wrong, used or too old.
    CodeRefused,
    /// The key belongs to the computer of another person.
    KeyInUse,
    TooManyComputers,
    RateLimited,
    Unreachable,
    Failed,
}

/// What `connect` leaves here for `status` and for the sessions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub server: String,
    pub audience: String,
    pub computer_id: String,
    pub name: String,
}

/// This computer, for one server.
pub struct Computer {
    server: String,
    dir: PathBuf,
    key: KeyConfig,
    patience: Duration,
    /// How long to wait for the approval, and between two questions.
    approval: (Duration, Duration),
}

impl Computer {
    /// For the server at `server`. The key's name is one for each Windows user and server; the
    /// files are in a folder of their own below `base`.
    pub fn new(server: &str, base: &Path, storage: KeyStorage) -> Result<Self, Problem> {
        let server = server_address(server).ok_or(Problem::BadServer)?;
        let hash = short_hash(&server);
        Ok(Self {
            dir: base.join("computers").join(&hash),
            key: KeyConfig {
                name: format!("push-messenger-computer-{hash}"),
                storage,
            },
            server,
            patience: PATIENCE,
            approval: (APPROVAL_PATIENCE, APPROVAL_PAUSE),
        })
    }

    /// Connects by the browser: the person agrees there, and the code comes back to this
    /// computer.
    pub async fn connect(&self, name: &str, browser: &dyn Browser) -> Result<Value, Problem> {
        let name = checked_name(name)?;
        let api = self.api()?;
        let config = api.config().await.map_err(|error| problem(&error))?;
        let web_app = config.web_url.as_deref().ok_or(Problem::NoWebApp)?;
        let key = self.open_key(true)?;
        let (state, verifier) = (random_text(), random_text());
        let callback = Callback::listen(&state)
            .await
            .map_err(|_| failed("no local port could be opened"))?;
        let page = connect_page(
            web_app,
            &[
                ("port", &callback.port().to_string()),
                ("state", &state),
                ("challenge", &challenge(&verifier)),
                ("key_thumbprint", &key.thumbprint()),
                ("name", &name),
            ],
        )?;
        eprintln!("Agree in the browser. If it does not open, open this address:\n{page}");
        browser.open(&page);
        let code = tokio::time::timeout(self.patience, callback.code())
            .await
            .map_err(|_| Problem::TimedOut)?;
        let proof = ConnectCode::Granted {
            code: &code,
            verifier: &verifier,
        };
        let connected = api.connect(&key.signer, &config.audience, &proof).await;
        let id = connected.map_err(|error| problem(&error))?;
        self.finish(&key, &config.audience, (id, &name))
    }

    /// Connects with a code that the person typed, and waits until the person approves it.
    pub async fn connect_with_code(&self, name: &str, code: &str) -> Result<Value, Problem> {
        let name = checked_name(name)?;
        let api = self.api()?;
        let config = api.config().await.map_err(|error| problem(&error))?;
        if !config.typed_codes {
            return Err(Problem::NoTypedCodes);
        }
        let key = self.open_key(true)?;
        let proof = ConnectCode::Typed { code, name: &name };
        let id = match api.connect(&key.signer, &config.audience, &proof).await {
            Ok(id) => id,
            Err(error) if error.code() == "approval_needed" => {
                self.approved(&api, &key, &config.audience).await?
            }
            Err(error) => return Err(problem(&error)),
        };
        self.finish(&key, &config.audience, (id, &name))
    }

    /// Waits until the person approves this computer in the web app, and returns its id.
    async fn approved(
        &self,
        api: &ComputerApi,
        key: &Key,
        audience: &str,
    ) -> Result<Uuid, Problem> {
        eprintln!(
            "Approve this computer in the web app. It must show this thumbprint:\n{}",
            key.thumbprint()
        );
        let (patience, pause) = self.approval;
        let asking = async {
            loop {
                tokio::time::sleep(pause).await;
                match api.state(&key.signer, audience).await {
                    Ok(ComputerConnection::Connected(id)) => return Ok(id),
                    Ok(ComputerConnection::Over) => return Err(Problem::NotApproved),
                    Ok(ComputerConnection::Waiting) => {}
                    Err(error) => match problem(&error) {
                        Problem::Unreachable | Problem::RateLimited => {}
                        other => return Err(other),
                    },
                }
            }
        };
        tokio::time::timeout(patience, asking)
            .await
            .map_err(|_| Problem::TimedOut)?
    }

    fn finish(
        &self,
        key: &Key,
        audience: &str,
        (id, name): (Uuid, &str),
    ) -> Result<Value, Problem> {
        let record = Record {
            server: self.server.clone(),
            audience: audience.to_owned(),
            computer_id: id.to_string(),
            name: name.to_owned(),
        };
        let bytes = serde_json::to_vec_pretty(&record).map_err(|_| Problem::Failed)?;
        whole_file::write(&self.dir.join(RECORD_FILE), &bytes)
            .map_err(|_| failed("computer.json could not be written"))?;
        Ok(described(&record, key))
    }

    /// What is known here. The server is not asked: it says at the next session whether the
    /// computer may still be used.
    pub fn status(&self) -> Result<Value, Problem> {
        match self.record() {
            Some(record) => Ok(described(&record, &self.open_key(false)?)),
            None => Ok(json!({ "ok": true, "connected": false, "server": self.server })),
        }
    }

    /// Disconnects. A computer that the server does not know any more, or whose key is gone, is
    /// disconnected too. The key stays, so that the sessions come back when the same person
    /// connects again. `with_key` deletes it, and all that is known here about the sessions.
    pub async fn disconnect(&self, with_key: bool) -> Result<Value, Problem> {
        if let Some(key) = self.key_if_there()? {
            match self.leave(&key).await {
                Err(error) if !is_over(&error) => return Err(problem(&error)),
                _ => {}
            }
        }
        remove(std::fs::remove_file(self.dir.join(RECORD_FILE)))?;
        if with_key {
            delete_key(&self.key, &self.dir).map_err(|_| Problem::KeyFailed)?;
            remove(std::fs::remove_dir_all(&self.dir))?;
        }
        Ok(json!({ "ok": true, "connected": false, "server": self.server }))
    }

    /// Tells the server. It may know the computer although no record is here: the answer to
    /// `connect` can get lost.
    async fn leave(&self, key: &Key) -> Result<(), SdkError> {
        let api = ComputerApi::new(&self.server, None, false)?;
        let audience = match self.record() {
            Some(record) => record.audience,
            None => api.config().await?.audience,
        };
        api.disconnect(&key.signer, &audience).await
    }

    fn key_if_there(&self) -> Result<Option<Key>, Problem> {
        match open_key(&self.key, &self.dir, false) {
            Ok(key) => Ok(Some(key)),
            Err(KeyError::Missing(_)) => Ok(None),
            Err(KeyError::Signer(_)) => Err(Problem::KeyFailed),
        }
    }

    pub fn server(&self) -> &str {
        &self.server
    }

    /// The folder of the session `reference`. Its characters are checked by then.
    pub fn session_dir(&self, reference: &str) -> PathBuf {
        self.dir.join("sessions").join(reference)
    }

    /// The connection that `connect` left here.
    pub fn record(&self) -> Option<Record> {
        let bytes = std::fs::read(self.dir.join(RECORD_FILE)).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    /// The computer's key; `create` makes it when there is none.
    pub fn open_key(&self, create: bool) -> Result<Key, Problem> {
        if create {
            crate::private::make_folder(&self.dir)
                .map_err(|_| failed("the folder of the computer could not be made"))?;
        }
        open_key(&self.key, &self.dir, create).map_err(|error| match error {
            KeyError::Missing(_) => failed("the computer has no key any more: connect it again"),
            KeyError::Signer(_) => Problem::KeyFailed,
        })
    }

    fn api(&self) -> Result<ComputerApi, Problem> {
        ComputerApi::new(&self.server, None, false).map_err(|_| Problem::BadServer)
    }
}

/// The one line for the caller.
pub fn answer(result: &Result<Value, Problem>) -> String {
    match result {
        Ok(done) => done.to_string(),
        Err(problem) => json!({ "ok": false, "code": problem }).to_string(),
    }
}

fn described(record: &Record, key: &Key) -> Value {
    json!({
        "ok": true,
        "connected": true,
        "server": record.server,
        "computer_id": record.computer_id,
        "name": record.name,
        "thumbprint": key.thumbprint(),
    })
}

fn checked_name(name: &str) -> Result<String, Problem> {
    let name = name.trim();
    let is_good = (1..=NAME_CHARS).contains(&name.chars().count());
    if is_good && !name.chars().any(char::is_control) {
        Ok(name.to_owned())
    } else {
        Err(Problem::BadName)
    }
}

/// The page `/connect` of the web app. What it needs is in the fragment, which reaches no
/// server. The address comes from the server, so anything but a web page is refused.
fn connect_page(web_app: &str, fields: &[(&str, &str)]) -> Result<String, Problem> {
    let base = server_address(web_app).ok_or(Problem::NoWebApp)?;
    let mut fragment = url::form_urlencoded::Serializer::new(String::new());
    fragment.extend_pairs(fields);
    // A fragment is no form: a blank is %20 there.
    let fragment = fragment.finish().replace('+', "%20");
    Ok(format!("{base}/connect#{fragment}"))
}

/// 32 random bytes in base64url.
fn random_text() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// PKCE's S256: the SHA-256 of the text of the verifier.
fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

fn short_hash(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// What is not there needs no removal.
fn remove(result: std::io::Result<()>) -> Result<(), Problem> {
    match result {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(failed(
            "a file of the computer is in use: end its sessions and try again",
        )),
        _ => Ok(()),
    }
}

/// The server does not know this computer as a connected one, or has no computers.
fn is_over(error: &SdkError) -> bool {
    matches!(
        error.code(),
        "computer_disconnected" | "computer_expired" | "not_connected" | "not_found" | "http_404"
    )
}

/// What an error means for the caller. The server's own words are never shown.
fn problem(error: &SdkError) -> Problem {
    match error.code() {
        "enrollment_invalid" => Problem::CodeRefused,
        "identity_in_use" => Problem::KeyInUse,
        "too_many_computers" => Problem::TooManyComputers,
        "not_found" | "http_404" => Problem::NotOffered,
        "rate_limited" | "http_429" => Problem::RateLimited,
        "signer" => Problem::KeyFailed,
        "network" | "timeout" | "unavailable" => Problem::Unreachable,
        code if code.starts_with("http_") => Problem::Unreachable,
        _ => failed("the server refused, for a reason that this version does not know"),
    }
}

/// Says on standard error what failed. The text is fixed, so nothing from the server gets in.
fn failed(what: &'static str) -> Problem {
    eprintln!("push-agent-bridge: {what}");
    Problem::Failed
}
