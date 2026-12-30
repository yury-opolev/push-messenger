//! The bridge's state: `state.json` next to `config.json`. It holds no token and
//! no key: tokens stay in memory ([`BridgeSecretStore`]) and the key stays in key storage. It
//! does hold texts that wait for the owner's approval, so it is for the user alone.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use push_sdk::{SecretError, SecretStore};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::unhandled::Unhandled;
use crate::whole_file;

/// The state file's name in the bridge's folder.
pub const FILE_NAME: &str = "state.json";

/// The SDK's secret-store key of the device it registered last.
const DEVICE_KEY: &str = "push.device";
/// The SDK's secret-store key of a device registration not answered yet.
const REGISTRATION_KEY: &str = "push.registration";

/// What the bridge remembers across restarts.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    /// The SDK's `push.device` value, as UUID text.
    pub device_id: Option<String>,
    /// The SDK's `push.registration` value, as UUID text.
    pub registration_id: Option<String>,
    /// The agent's user id, once enrolled.
    pub enrolled_user_id: Option<String>,
    /// The current working folder.
    pub folder: Option<PathBuf>,
    /// The last session of each folder: the folder's real path (as text) → session id.
    pub sessions: BTreeMap<String, String>,
    /// The cursor of the last background message shown.
    pub agent_message_cursor: Option<u64>,
    /// The engine instance the cursor belongs to.
    pub engine_instance: Option<String>,
    /// Attached sessions: the last entry of the program's transcript that the chat has.
    pub last_entry: Option<String>,
    /// The agent's actions waiting for its owner, by action id: what the bridge still
    /// has to do once the owner approves (spec 2026-11-09 proactive agents §7.3).
    pub pending_actions: BTreeMap<String, PendingAction>,
    /// The sessions that hold, or may hold, texts from people other than the owner and
    /// from others' agents.
    pub outsider_sessions: BTreeSet<String>,
    /// Contacts' texts that did not reach the backend.
    pub unhandled: Unhandled,
}

/// An action of the agent that waits for its owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingAction {
    #[serde(flatten)]
    pub kind: PendingKind,
    /// When it was asked (Unix ms).
    pub created_at_ms: i64,
}

/// What a waiting action is, and what is left to do after the approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PendingKind {
    /// A contact request to `handle`.
    Request { handle: String },
    /// A new direct chat with `target` (a user id) and the texts to send in it, in order.
    Send {
        target: String,
        handle: String,
        /// `text` (one text) in files of older bridges.
        #[serde(alias = "text", deserialize_with = "one_or_more")]
        texts: Vec<String>,
        /// The peer is an agent: plain text, not a rich reply.
        agent: bool,
    },
    /// A group called `name`.
    Group { name: String },
    /// Adding `handle` to `group` (`group:<id>`).
    Invite { group: String, handle: String },
    /// A call to `target` (a user id), with what to say when they pick up.
    Call {
        target: String,
        handle: String,
        reason: Option<String>,
    },
}

impl PendingKind {
    /// What it is, for the owner: "message to @bob".
    pub fn describe(&self) -> String {
        match self {
            Self::Request { handle } => format!("contact request to @{handle}"),
            Self::Send { handle, .. } => format!("message to @{handle}"),
            Self::Group { name } => format!("group \"{name}\""),
            Self::Invite { group, handle } => format!("adding @{handle} to {group}"),
            Self::Call { handle, .. } => format!("call to @{handle}"),
        }
    }
}

/// A list of texts, or one text alone.
fn one_or_more<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMore {
        One(String),
        More(Vec<String>),
    }
    Ok(match OneOrMore::deserialize(deserializer)? {
        OneOrMore::One(text) => vec![text],
        OneOrMore::More(texts) => texts,
    })
}

/// A state file that cannot be read or written.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StateError {
    #[error("cannot read {path}: {message}")]
    Read { path: String, message: String },
    #[error("{path} is not a valid state file: {message}")]
    Parse { path: String, message: String },
    #[error("cannot save {path}: {message}")]
    Write { path: String, message: String },
}

/// [`State`] in memory, saved to its file on every change.
#[derive(Debug)]
pub struct StateFile {
    path: PathBuf,
    state: Mutex<State>,
}

impl StateFile {
    /// The state in `path`; an empty state when the file does not exist yet.
    pub fn load(path: &Path) -> Result<Self, StateError> {
        let state = match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).map_err(|error| StateError::Parse {
                path: path.display().to_string(),
                message: error.to_string(),
            })?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => State::default(),
            Err(error) => {
                return Err(StateError::Read {
                    path: path.display().to_string(),
                    message: error.to_string(),
                });
            }
        };
        Ok(Self {
            path: path.to_owned(),
            state: Mutex::new(state),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// A copy of the current state.
    pub fn get(&self) -> State {
        self.lock().clone()
    }

    /// Changes the state and saves it when it changed. When the save fails the state
    /// stays as it was.
    pub fn update<R>(&self, change: impl FnOnce(&mut State) -> R) -> Result<R, StateError> {
        let mut state = self.lock();
        let mut changed = state.clone();
        let result = change(&mut changed);
        if changed != *state {
            self.save(&changed)?;
            *state = changed;
        }
        Ok(result)
    }

    fn save(&self, state: &State) -> Result<(), StateError> {
        let json = serde_json::to_vec_pretty(state).expect("state serializes");
        whole_file::write(&self.path, &json).map_err(|error| StateError::Write {
            path: self.path.display().to_string(),
            message: error.to_string(),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().expect("not poisoned")
    }
}

/// A [`push_sdk::SecretStore`] that keeps tokens in memory only and persists the device
/// and registration ids (not secret) in the state file, so a restart signs the same
/// device in again. The SDK stores both ids as the 16 bytes of a UUID; the state file
/// keeps them as UUID text.
pub struct BridgeSecretStore {
    file: Arc<StateFile>,
    memory: Mutex<HashMap<String, Vec<u8>>>,
}

impl BridgeSecretStore {
    pub fn new(file: Arc<StateFile>) -> Self {
        Self {
            file,
            memory: Mutex::new(HashMap::new()),
        }
    }

    fn id_field(key: &str) -> Option<fn(&mut State) -> &mut Option<String>> {
        match key {
            DEVICE_KEY => Some(|state| &mut state.device_id),
            REGISTRATION_KEY => Some(|state| &mut state.registration_id),
            _ => None,
        }
    }

    fn memory(&self) -> std::sync::MutexGuard<'_, HashMap<String, Vec<u8>>> {
        self.memory.lock().expect("not poisoned")
    }
}

impl fmt::Debug for BridgeSecretStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("BridgeSecretStore { .. }")
    }
}

impl SecretStore for BridgeSecretStore {
    fn load(&self, key: &str) -> Result<Option<Vec<u8>>, SecretError> {
        let Some(field) = Self::id_field(key) else {
            return Ok(self.memory().get(key).cloned());
        };
        let mut state = self.file.get();
        Ok(field(&mut state)
            .as_deref()
            .and_then(|id| Uuid::parse_str(id).ok())
            .map(|id| id.as_bytes().to_vec()))
    }

    fn save(&self, key: &str, value: &[u8]) -> Result<(), SecretError> {
        let Some(field) = Self::id_field(key) else {
            self.memory().insert(key.to_owned(), value.to_vec());
            return Ok(());
        };
        let id = Uuid::from_slice(value)
            .map_err(|_| SecretError(format!("{key} is not a UUID")))?
            .to_string();
        self.file
            .update(|state| *field(state) = Some(id))
            .map_err(|error| SecretError(error.to_string()))
    }

    fn delete(&self, key: &str) -> Result<(), SecretError> {
        let Some(field) = Self::id_field(key) else {
            self.memory().remove(key);
            return Ok(());
        };
        self.file
            .update(|state| *field(state) = None)
            .map_err(|error| SecretError(error.to_string()))
    }
}

#[cfg(test)]
mod tests {
    /// A file of an older bridge has none of the newer fields; an older bridge ignores
    /// fields it does not know, as this one does with a newer one's.
    #[test]
    fn older_and_newer_files_load() {
        let older = r#"{"unhandled": {"waiting": {}, "lost": {}, "told_at_ms": 1}}"#;
        let state: State = serde_json::from_str(older).unwrap();
        assert_eq!(state.unhandled.owner, None);
        assert!(state.unhandled.held.is_empty());
        let newer = r#"{"later": 1, "unhandled": {"later": {"a": 2}}}"#;
        assert!(serde_json::from_str::<State>(newer).is_ok());
    }

    use super::*;
    use crate::test_dir::TestDir;

    fn state_path(dir: &TestDir) -> PathBuf {
        dir.path().join("nested").join(FILE_NAME)
    }

    #[test]
    fn a_missing_file_is_an_empty_state() {
        let dir = TestDir::new();
        let file = StateFile::load(&state_path(&dir)).unwrap();
        assert_eq!(file.get(), State::default());
        assert!(!state_path(&dir).exists());
    }

    #[test]
    fn the_state_survives_a_restart() {
        let dir = TestDir::new();
        let path = state_path(&dir);
        let file = StateFile::load(&path).unwrap();
        let returned = file
            .update(|state| {
                state.folder = Some(PathBuf::from("/work/app"));
                state
                    .sessions
                    .insert("/work/app".into(), "session-1".into());
                state.agent_message_cursor = Some(7);
                state.engine_instance = Some("engine-1".into());
                state.enrolled_user_id = Some("user-1".into());
                42
            })
            .unwrap();
        assert_eq!(returned, 42);
        let reloaded = StateFile::load(&path).unwrap();
        assert_eq!(reloaded.get(), file.get());
        assert_eq!(reloaded.get().sessions["/work/app"], "session-1");
    }

    #[test]
    fn a_save_leaves_no_temporary_file() {
        let dir = TestDir::new();
        let path = state_path(&dir);
        let file = StateFile::load(&path).unwrap();
        file.update(|state| state.agent_message_cursor = Some(1))
            .unwrap();
        file.update(|state| state.agent_message_cursor = Some(2))
            .unwrap();
        let names: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, [FILE_NAME]);
    }

    #[test]
    fn pending_actions_survive_a_restart_and_older_files_load() {
        let dir = TestDir::new();
        let path = state_path(&dir);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"{"folder":"/work/app"}"#).unwrap();
        let file = StateFile::load(&path).unwrap();
        assert!(file.get().pending_actions.is_empty());
        let pending = PendingAction {
            kind: PendingKind::Send {
                target: "user-1".into(),
                handle: "bob".into(),
                texts: vec!["hi".into(), "there".into()],
                agent: true,
            },
            created_at_ms: 7,
        };
        file.update(|state| {
            state.pending_actions.insert("a-1".into(), pending.clone());
        })
        .unwrap();
        let written: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(written["pending_actions"]["a-1"]["kind"], "send");
        let reloaded = StateFile::load(&path).unwrap().get();
        assert_eq!(reloaded.pending_actions["a-1"], pending);
        assert_eq!(pending.kind.describe(), "message to @bob");
    }

    #[test]
    fn a_held_text_kept_by_an_older_bridge_loads() {
        let dir = TestDir::new();
        let path = state_path(&dir);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            r#"{"pending_actions":{"a-1":{"kind":"send","target":"user-1","handle":"bob","text":"hi","agent":false,"created_at_ms":7}}}"#,
        )
        .unwrap();
        let loaded = StateFile::load(&path).unwrap().get();
        assert_eq!(
            loaded.pending_actions["a-1"].kind,
            PendingKind::Send {
                target: "user-1".into(),
                handle: "bob".into(),
                texts: vec!["hi".into()],
                agent: false,
            }
        );
    }

    #[test]
    fn a_failed_save_keeps_the_state_as_it_was() {
        let dir = TestDir::new();
        // A folder where the file should be: the rename fails.
        let path = dir.mkdir(FILE_NAME);
        let file = StateFile {
            path,
            state: Mutex::new(State::default()),
        };
        assert!(
            file.update(|state| state.agent_message_cursor = Some(1))
                .is_err()
        );
        assert_eq!(file.get(), State::default());
    }

    #[test]
    fn a_corrupt_file_is_an_error() {
        let dir = TestDir::new();
        let path = dir.path().join(FILE_NAME);
        std::fs::write(&path, "{ not json").unwrap();
        assert!(matches!(
            StateFile::load(&path),
            Err(StateError::Parse { .. })
        ));
    }

    #[test]
    fn the_store_uses_the_sdks_key_names() {
        assert!(push_sdk::SECRET_KEYS.contains(&DEVICE_KEY));
        assert!(push_sdk::SECRET_KEYS.contains(&REGISTRATION_KEY));
    }

    #[test]
    fn the_secret_store_persists_ids_but_never_the_session() {
        let dir = TestDir::new();
        let path = state_path(&dir);
        let device = Uuid::new_v4();
        let registration = Uuid::now_v7();
        let session =
            br#"{"access_token":"access-token-value","refresh_token":"refresh-token-value"}"#;
        {
            let store = BridgeSecretStore::new(Arc::new(StateFile::load(&path).unwrap()));
            store.save(DEVICE_KEY, device.as_bytes()).unwrap();
            store
                .save(REGISTRATION_KEY, registration.as_bytes())
                .unwrap();
            store.save("push.session", session).unwrap();
            assert_eq!(
                store.load("push.session").unwrap().as_deref(),
                Some(&session[..])
            );
        }
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(!written.contains("token"), "{written}");
        assert!(written.contains(&device.to_string()));

        let file = Arc::new(StateFile::load(&path).unwrap());
        assert_eq!(file.get().device_id, Some(device.to_string()));
        let store = BridgeSecretStore::new(file.clone());
        assert_eq!(store.load("push.session").unwrap(), None);
        assert_eq!(
            store.load(DEVICE_KEY).unwrap(),
            Some(device.as_bytes().to_vec())
        );
        assert_eq!(
            store.load(REGISTRATION_KEY).unwrap(),
            Some(registration.as_bytes().to_vec())
        );

        store.delete(REGISTRATION_KEY).unwrap();
        store.delete(REGISTRATION_KEY).unwrap();
        assert_eq!(store.load(REGISTRATION_KEY).unwrap(), None);
        assert_eq!(StateFile::load(&path).unwrap().get().registration_id, None);
        store.delete("push.session").unwrap();
    }

    #[test]
    fn the_secret_store_refuses_an_id_that_is_no_uuid() {
        let dir = TestDir::new();
        let store = BridgeSecretStore::new(Arc::new(StateFile::load(&state_path(&dir)).unwrap()));
        assert!(store.save(DEVICE_KEY, b"short").is_err());
        assert_eq!(store.load(DEVICE_KEY).unwrap(), None);
    }

    #[test]
    fn debug_output_shows_no_tokens() {
        let dir = TestDir::new();
        let store = BridgeSecretStore::new(Arc::new(StateFile::load(&state_path(&dir)).unwrap()));
        store.save("push.session", b"access-token-value").unwrap();
        assert!(!format!("{store:?}").contains("access-token-value"));
    }
}
