//! What `setup` is asked to do, and the checks that need no key and no network.

use std::io::{BufRead, Read};
use std::path::{Path, PathBuf};

use serde::Deserialize;
use url::{Host, Url};

use super::{SetupProblem, failed};
use crate::backend::PermissionMode;
use crate::config::{BackendKind, CodaConfig, Config, KeyConfig, KeyStorage};
use crate::enroll_code::{checked, without_mark};
use crate::exe::{Probe, probe};
use crate::folders;

/// The most that is read from standard input.
const MAX_REQUEST_BYTES: usize = 16 * 1024;

/// Two sessions that write to each other pause after this many messages without a person:
/// each one costs the owner's usage.
const CLAUDE_LOOP_GUARD: u32 = 20;

/// The longest name.
const MAX_NAME_BYTES: usize = 32;

/// Names that Windows keeps for devices: a folder cannot have them.
const DEVICE_NAMES: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// What the key's name starts with. The word "agent" keeps it apart from the keys that
/// people named by hand.
const KEY_NAME_PREFIX: &str = "push-messenger-agent-";

/// The JSON object on standard input. It holds the one-time code, so it has no `Debug`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetupRequest {
    pub server: String,
    pub code: String,
    pub name: String,
    /// Which agent; Coda when it is left out.
    #[serde(default)]
    pub backend: BackendKind,
    /// Coda only: where it works.
    #[serde(default)]
    pub work_folder: PathBuf,
    /// Coda only: its program.
    #[serde(default)]
    pub coda: PathBuf,
    /// Coda only: the mode of each new session.
    #[serde(default)]
    pub default_permission_mode: PermissionMode,
    /// Coda only: the owner's own agents reach it without approvals.
    #[serde(default)]
    pub own_agents_in_bypass: bool,
}

impl SetupRequest {
    /// Reads one request, in a bounded way.
    pub(super) fn read(input: &mut dyn BufRead) -> Result<Self, SetupProblem> {
        Self::parse(input).ok_or(SetupProblem::BadRequest)
    }

    fn parse(input: &mut dyn BufRead) -> Option<Self> {
        let mut bytes = Vec::new();
        input
            .take(MAX_REQUEST_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() > MAX_REQUEST_BYTES {
            return None;
        }
        let text = std::str::from_utf8(&bytes).ok()?;
        let mut request: Self = serde_json::from_str(without_mark(text)).ok()?;
        request.code = checked(&request.code, "").ok()?;
        Some(request)
    }

    /// The configuration that the request asks for, checked.
    pub(super) fn config(&self) -> Result<Config, SetupProblem> {
        let api_url = server_address(&self.server).ok_or(SetupProblem::BadServer)?;
        if !is_name(&self.name) {
            return Err(SetupProblem::BadName);
        }
        let is_coda = self.backend == BackendKind::Coda;
        let coda = is_coda.then(|| self.coda_section()).transpose()?;
        let work_folder = is_coda.then(|| self.work_folder.clone());
        let config = Config {
            api_url,
            socket_url: None,
            host: None,
            audience: None,
            allow_insecure_transport: false,
            key: key(&self.name),
            device_name: None,
            roots: work_folder.iter().cloned().collect(),
            default_folder: work_folder.unwrap_or_default(),
            default_permission_mode: self.default_permission_mode,
            own_agents_in_bypass: self.own_agents_in_bypass,
            backend: self.backend,
            coda,
            echo: None,
            control: true,
            peek: true,
            calls: None,
            loop_guard_turns: (self.backend == BackendKind::Claude).then_some(CLAUDE_LOOP_GUARD),
            files: Default::default(),
            tools: true,
            connections: push_mcp_connections::Selection::default(),
        };
        config
            .validate()
            .map_err(|_| failed("the configuration is not valid"))?;
        Ok(config)
    }

    /// Coda's section, once its work folder and its program are there.
    fn coda_section(&self) -> Result<CodaConfig, SetupProblem> {
        if !is_full_folder(&self.work_folder) {
            return Err(SetupProblem::NoFolder);
        }
        Ok(CodaConfig {
            exe: full_program(&self.coda).ok_or(SetupProblem::NoCoda)?,
            args: Vec::new(),
        })
    }
}

/// The server's address without a last `/`: `https`, or `http` on this computer, and no
/// user, path or query.
fn server_address(text: &str) -> Option<String> {
    let url = Url::parse(text).ok()?;
    let is_allowed = match url.scheme() {
        "https" => true,
        "http" => is_this_computer(&url),
        _ => false,
    };
    let is_plain = url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none();
    (is_allowed && is_plain).then(|| url.origin().ascii_serialization())
}

fn is_this_computer(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(name)) => name == "localhost",
        Some(Host::Ipv4(address)) => address.is_loopback(),
        Some(Host::Ipv6(address)) => address.is_loopback(),
        None => false,
    }
}

/// 1 to 32 small letters, digits and dashes, with a letter first, and no device of Windows.
/// The tray has a copy of this rule (`is_name` in push-tray-core's `agent_setup.rs`): change
/// both together.
fn is_name(name: &str) -> bool {
    name.len() <= MAX_NAME_BYTES
        && !DEVICE_NAMES.contains(&name)
        && name.starts_with(|first: char| first.is_ascii_lowercase())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// Whether `folder` is a folder with its full path: a part of a path would mean another
/// folder each time the bridge starts somewhere else.
fn is_full_folder(folder: &Path) -> bool {
    folder.is_absolute()
        && folder
            .to_str()
            .is_some_and(|text| folders::resolve(text, folder, &[folder.to_owned()]).is_ok())
}

/// The full path of the program, when it is there and opens.
fn full_program(program: &Path) -> Option<PathBuf> {
    match probe(program) {
        Probe::Usable(fingerprint) => std::path::absolute(fingerprint.path).ok(),
        Probe::Missing | Probe::Locked => None,
    }
}

/// The key of the agent called `name`. Outside Windows there is only a plain key file.
fn key(name: &str) -> KeyConfig {
    KeyConfig {
        name: format!("{KEY_NAME_PREFIX}{name}"),
        storage: if cfg!(windows) {
            KeyStorage::Windows
        } else {
            KeyStorage::SoftwareFile
        },
    }
}
