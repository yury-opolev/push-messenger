//! Connects an agent: runs the bridge's `setup` command and turns its answer into words
//! for a person.
//!
//! The one-time code goes to the bridge in standard input, never in an argument, and no
//! text made here holds it. The bridge makes the key and the configuration. The tray only
//! makes the agent's folder, and takes it away again when the bridge left nothing in it.

pub(crate) mod run;
#[cfg(test)]
pub(crate) mod tests;

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::agent_mode::{BridgeMode, ModeSetting};

const GENERAL: &str = "The agent could not be connected. Try again.";
const BAD_NAME: &str = "Use 1 to 32 small letters, digits and dashes. Start with a letter.";
const NO_BRIDGE: &str = "push-agent-bridge is missing next to the tray.";

/// The longest name, as the bridge counts it.
const MAX_NAME_BYTES: usize = 32;

/// Names that Windows keeps for devices: a folder cannot have them.
const DEVICE_NAMES: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Each problem code of the bridge's `setup`, with its sentence (spec 6.3). `bad_request`
/// and `failed` have no sentence of their own. The codes are those of push-bridge's
/// `setup/codes.txt`.
const SENTENCES: [(&str, &str); 10] = [
    (
        "code_refused",
        "The code is wrong, used or too old. Make a new agent in the web app and use its code.",
    ),
    (
        "unreachable",
        "The server could not be reached. Check the address and try again.",
    ),
    (
        "bad_server",
        "Use only the address, such as https://chat.example.com.",
    ),
    ("rate_limited", "Too many tries. Wait a few minutes."),
    ("bad_name", BAD_NAME),
    (
        "already_set_up",
        "This computer already has an agent with that name. Choose another name.",
    ),
    (
        "busy",
        "Another agent is being connected on this computer. Wait a moment and try again.",
    ),
    ("no_folder", "That folder does not exist."),
    (
        "no_coda",
        "Coda was not found. Give the full path to the program.",
    ),
    (
        "key_failed",
        "This computer could not make a key for the agent.",
    ),
];

/// What the person typed in the form. It holds the one-time code, so it has no `Debug`.
pub struct SetupForm {
    pub code: String,
    pub server: String,
    pub name: String,
    pub work_folder: PathBuf,
    pub coda: String,
    pub mode: ModeSetting,
}

/// What goes to the bridge's standard input.
#[derive(Serialize)]
struct Request<'a> {
    server: &'a str,
    code: &'a str,
    name: &'a str,
    work_folder: &'a Path,
    coda: &'a str,
    #[serde(flatten)]
    mode: BridgeMode,
}

/// The bridge's one line of answer.
#[derive(Deserialize)]
struct Answer {
    ok: bool,
    thumbprint: Option<String>,
    code: Option<String>,
}

/// The new agent's folder and its key's thumbprint, or the sentence of spec 6.3.
///
/// A bad name is refused, and a missing program is told, before any folder is made. The
/// folder stays after a failure when the bridge left files in it, so that a repeat can
/// finish. It is taken away again only when it is new and empty.
pub fn set_up(
    bridge_exe: &Path,
    agents_dir: &Path,
    form: &SetupForm,
    limit: Duration,
) -> Result<(PathBuf, String), String> {
    if !is_name(&form.name) {
        return Err(BAD_NAME.to_owned());
    }
    if !bridge_exe.is_file() {
        return Err(NO_BRIDGE.to_owned());
    }
    let input = request_bytes(form)?;
    let (folder, is_new) = make_folder(agents_dir, &form.name)?;
    let answer = run::run(bridge_exe, (&folder, "setup"), input, limit);
    let result = answer.as_deref().map_or_else(general, thumbprint_of);
    match result {
        Ok(thumbprint) => Ok((folder, thumbprint)),
        Err(sentence) => {
            if is_new {
                // Only an empty folder goes: the bridge's files stay for a repeat.
                std::fs::remove_dir(&folder).ok();
            }
            Err(sentence)
        }
    }
}

fn general<T>() -> Result<T, String> {
    Err(GENERAL.to_owned())
}

/// The same rule as the bridge's: 1 to 32 small letters, digits and dashes, a letter
/// first, and no device name of Windows. So a name cannot leave the agents' folder.
/// The bridge has the original (`is_name` in push-bridge's `setup/request.rs`): change both
/// together.
fn is_name(name: &str) -> bool {
    name.len() <= MAX_NAME_BYTES
        && !DEVICE_NAMES.contains(&name)
        && name.starts_with(|first: char| first.is_ascii_lowercase())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn request_bytes(form: &SetupForm) -> Result<Vec<u8>, String> {
    let request = Request {
        server: &form.server,
        code: &form.code,
        name: &form.name,
        work_folder: &form.work_folder,
        coda: &form.coda,
        mode: form.mode.into(),
    };
    serde_json::to_vec(&request).or_else(|_| general())
}

/// The agent's folder, and whether this call made it (it can be there from an earlier try).
fn make_folder(agents_dir: &Path, name: &str) -> Result<(PathBuf, bool), String> {
    let folder = agents_dir.join(name);
    std::fs::create_dir_all(agents_dir).or_else(|_| general())?;
    match create_private_dir(&folder) {
        Ok(()) => Ok((folder, true)),
        Err(error) if error.kind() == ErrorKind::AlreadyExists && folder.is_dir() => {
            Ok((folder, false))
        }
        Err(_) => general(),
    }
}

/// Makes the folder with rights for the user alone.
#[cfg(unix)]
fn create_private_dir(folder: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(folder)
}

/// On Windows the folder takes the rights of the folder above, which are the user's own.
#[cfg(not(unix))]
fn create_private_dir(folder: &Path) -> std::io::Result<()> {
    std::fs::create_dir(folder)
}

/// The thumbprint of a good answer, else the sentence of the answer's problem. The answer
/// is never shown as it is.
fn thumbprint_of(bytes: &[u8]) -> Result<String, String> {
    let answer = parse(bytes);
    match answer {
        Some(Answer {
            ok: true,
            thumbprint: Some(thumbprint),
            ..
        }) if !thumbprint.is_empty() => Ok(thumbprint),
        Some(Answer {
            ok: false,
            code: Some(code),
            ..
        }) => Err(sentence_of(&code).to_owned()),
        _ => general(),
    }
}

fn parse(bytes: &[u8]) -> Option<Answer> {
    let line = std::str::from_utf8(bytes).ok()?.lines().next()?;
    serde_json::from_str(line.trim()).ok()
}

fn sentence_of(code: &str) -> &'static str {
    SENTENCES
        .iter()
        .find(|(known, _)| *known == code)
        .map_or(GENERAL, |(_, sentence)| sentence)
}
