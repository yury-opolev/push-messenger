//! push-sdk's Node.js binding (spec §8.5), wrapped by `index.js`, which apps import.
//!
//! - **Promises.** Every call that talks to a server or touches the database returns a
//!   promise settled from the client's own runtime ([`push_sdk::Client::spawn`]): the
//!   JavaScript thread never waits for the SDK, and the binding has no runtime of its own.
//! - **Errors** reject (or throw) with an `Error` whose message is the JSON of
//!   [`push_sdk_ffi::json::error`]; `index.js` turns it into a `PushError` with the SDK's
//!   stable `code`.
//! - **Events** go to one listener through a threadsafe function ([`client`]).
//! - **The secret store** is the app's JavaScript object, bridged by [`secrets`].
//! - **Reactions** (docs/reactions.md): setting one and reading those held.
//! - **Files** (docs/attachments.md): what the server offers, sending files and saving a\n//!   received attachment in a folder.\n//! - **Opening** runs on a thread of its own: it may stretch a database key and migrate the
//!   schema.

mod client;
mod ledger;
mod pending;
mod promise;
mod secrets;

use std::sync::Arc;

use napi::Env;
use napi::bindgen_prelude::{Buffer, Function, Object};
use napi_derive::napi;
use push_sdk::{Client, DatabaseKey, MessageId, OutgoingFile, SECRET_KEYS, SdkError};
use push_sdk_ffi::json;
use serde_json::Value;

use crate::client::NativeClient;
use crate::promise::{Settle, failure};
use crate::secrets::{SecretArgs, SecretBridge};

/// The keys the SDK keeps in the app's secret store.
#[napi]
pub fn secret_keys() -> Vec<String> {
    SECRET_KEYS.iter().map(|key| (*key).to_owned()).collect()
}

/// Runs `work` on a thread of its own, settling the promise with its result.
fn on_thread<'env, T: napi::bindgen_prelude::ToNapiValue + Send + 'static>(
    env: &'env Env,
    name: &str,
    work: impl FnOnce() -> Result<T, SdkError> + Send + 'static,
) -> napi::Result<Object<'env>> {
    let (settle, promise) = Settle::new(env)?;
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || settle.finish(work()))
        .map_err(|_| failure(&SdkError::Invalid("cannot start a thread".to_owned())))?;
    Ok(promise)
}

/// Opens a client; resolves to a `NativeClient`. `config` is the JSON of
/// [`push_sdk_ffi::json::config`]; the database key comes apart, as bytes. `secret_call`
/// is the app's store, behind `index.js`'s bridge. The secrets are loaded and the client
/// opened on a thread of its own, never on the JavaScript thread.
#[napi(catch_unwind)]
pub fn open<'env>(
    env: &'env Env,
    config: Value,
    database_key: Option<Buffer>,
    secret_call: Function<'env, SecretArgs, ()>,
) -> napi::Result<Object<'env>> {
    let config = json::config(config, database_key.as_deref());
    let bridge = Arc::new(SecretBridge::new(&secret_call)?);
    on_thread(env, "push-sdk-open", move || {
        let config = config?;
        bridge.preload()?;
        Client::open(config, bridge).map(NativeClient::new)
    })
}

/// A database key derived from what the user knows and a salt the app keeps (Argon2id,
/// 19 MiB, 2 passes; tens of milliseconds, on a thread of its own); resolves to 32 bytes.
#[napi(catch_unwind)]
pub fn derive_database_key(env: &Env, secret: Buffer, salt: Buffer) -> napi::Result<Object<'_>> {
    let (secret, salt) = (secret.to_vec(), salt.to_vec());
    on_thread(env, "push-sdk-key", move || {
        DatabaseKey::derive(&secret, &salt).map(|key| Buffer::from(key.as_bytes().to_vec()))
    })
}

/// A new random salt for `deriveDatabaseKey`.
#[napi]
pub fn new_salt() -> Buffer {
    Buffer::from(DatabaseKey::new_salt().to_vec())
}

/// Hands the app's answer to a secret store call back to the SDK thread waiting for it.
#[napi(catch_unwind)]
pub fn complete_secret_call(id: u32, error: Option<String>, value: Option<Buffer>) {
    secrets::complete(id, error, value.map(|value| value.to_vec()));
}

/// A file to send, as `index.js` passes it: exactly one of `path` and `data`.
#[napi(object)]
pub struct NativeFile {
    pub name: String,
    pub path: Option<String>,
    pub data: Option<Buffer>,
}

#[napi]
impl NativeClient {
    #[napi(catch_unwind)]
    pub fn attachment_max_file_bytes(&self) -> napi::Result<Option<f64>> {
        self.now(|client| Ok(client.attachment_max_file_bytes().map(|limit| limit as f64)))
    }

    #[napi(catch_unwind)]
    pub fn attachment_quota_remaining(&self) -> napi::Result<Option<f64>> {
        self.now(|client| Ok(client.attachment_quota_remaining().map(|left| left as f64)))
    }

    /// Queues a text message with files; resolves to the local echo.
    #[napi(catch_unwind)]
    pub fn send_files<'env>(
        &self,
        env: &'env Env,
        conversation: String,
        files: Vec<NativeFile>,
        caption: Option<String>,
    ) -> napi::Result<Object<'env>> {
        let files: Result<Vec<OutgoingFile>, _> = files
            .into_iter()
            .map(|file| {
                let data = file.data.map(|data| data.to_vec());
                json::outgoing_file(file.name, file.path, data)
            })
            .collect();
        self.promise(env, |client| async move {
            let id = json::id(&conversation, "conversationId")?;
            let caption = caption.unwrap_or_default();
            let message = client.send_files(id, files?, &caption).await?;
            Ok(json::message(&message))
        })
    }

    /// Resolves to the path of the saved file.
    #[napi(catch_unwind)]
    pub fn save_attachment<'env>(
        &self,
        env: &'env Env,
        message: String,
        attachment: String,
        directory: String,
    ) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            let message: MessageId = json::id(&message, "messageId")?;
            let attachment = json::id(&attachment, "attachmentId")?;
            let path = client
                .save_attachment(message, attachment, std::path::Path::new(&directory))
                .await?;
            Ok(Value::String(path.to_string_lossy().into_owned()))
        })
    }
}

/// Emoji reactions (docs/reactions.md).
#[napi]
impl NativeClient {
    /// Sets or, without an emoji, removes the user's reaction; resolves to it as it is now.
    #[napi(catch_unwind)]
    pub fn set_reaction<'env>(
        &self,
        env: &'env Env,
        conversation: String,
        message: String,
        emoji: Option<String>,
    ) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            let conversation = json::id(&conversation, "conversationId")?;
            let message = json::id(&message, "messageId")?;
            let reaction = client.set_reaction(conversation, message, emoji.as_deref());
            Ok(json::reaction(&reaction.await?))
        })
    }

    /// The current reactions to a message.
    #[napi(catch_unwind)]
    pub fn reactions<'env>(&self, env: &'env Env, message: String) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            let reactions = client.reactions(json::id(&message, "messageId")?)?;
            Ok(json::list(&reactions, json::reaction))
        })
    }
}
