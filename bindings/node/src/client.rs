//! The client, as a class JavaScript holds: `index.js` wraps it.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use napi::bindgen_prelude::{Buffer, Function, Object};
use napi::threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode};
use napi::{Env, Status};
use napi_derive::napi;
use push_sdk::{
    AttachmentId, Client, ClientMsgId, ConversationId, DatabaseKey, DeviceId, Events, ImageUpload,
    MessageId, SdkError, UserId,
};
use push_sdk_ffi::{block_on, json};
use serde_json::Value;

use crate::pending::Pending;
use crate::promise::{Settle, failure};

/// How many events may wait for the JavaScript thread; past that the events thread waits,
/// and the SDK's own queue (10,000, then `eventsLost`) takes over.
const EVENTS_IN_FLIGHT: usize = 1000;

/// How long close waits for aborted calls to drop their clones of the client.
const CLOSE_WAIT: Duration = Duration::from_secs(5);

type Listener = ThreadsafeFunction<Value, (), Value, Status, false, false, EVENTS_IN_FLIGHT>;

#[napi]
pub struct NativeClient {
    pub(crate) client: Mutex<Option<Client>>,
    pub(crate) events: Mutex<Option<Events>>,
    pub(crate) pending: Arc<Pending>,
}

fn invalid(message: &str) -> napi::Error {
    failure(&SdkError::Invalid(message.to_owned()))
}

fn conversation_id(text: &str) -> Result<ConversationId, SdkError> {
    json::id(text, "conversationId")
}

fn user_id(text: &str) -> Result<UserId, SdkError> {
    json::id(text, "userId")
}

/// An image to send, as `index.js` passes it.
#[napi(object)]
pub struct NativeImage {
    pub media_type: String,
    pub data: Buffer,
}

#[napi]
impl NativeClient {
    /// Delivers every event, as JSON, to `listener` on the JavaScript thread, in order.
    /// Only one listener per client. While it listens, Node keeps running until `close`.
    #[napi(catch_unwind)]
    pub fn on_event(&self, listener: Function<'_, Value, ()>) -> napi::Result<()> {
        self.client()?;
        let mut events = self
            .events
            .lock()
            .ok()
            .and_then(|mut events| events.take())
            .ok_or_else(|| invalid("the events have a listener already"))?;
        let listener: Listener = listener
            .build_threadsafe_function::<Value>()
            .callee_handled::<false>()
            .max_queue_size::<EVENTS_IN_FLIGHT>()
            .build_callback(|context| Ok(context.value))?;
        std::thread::Builder::new()
            .name("push-sdk-events".to_owned())
            .spawn(move || {
                // Ends when the client is gone; dropping the listener lets Node exit.
                while let Some(event) = block_on(events.next()) {
                    let status =
                        listener.call(json::event(&event), ThreadsafeFunctionCallMode::Blocking);
                    if status != Status::Ok {
                        break;
                    }
                }
            })
            .map_err(|_| invalid("cannot start the events thread"))?;
        Ok(())
    }

    /// Stops the connection, closes the database and ends the client's threads; later calls
    /// fail with `closed`. Rejects with `timeout` when calls still running do not end
    /// within 5 s; the connection is stopped then, and the database closes once they do.
    #[napi(catch_unwind)]
    pub fn close<'env>(&self, env: &'env Env) -> napi::Result<Object<'env>> {
        let client = self.client.lock().ok().and_then(|mut client| client.take());
        // Pending calls reject with `closed`; the clones their tasks hold must be gone
        // before the database can close.
        self.pending.abort_all();
        let pending = self.pending.clone();
        if let Ok(mut events) = self.events.lock() {
            events.take();
        }
        let (settle, promise) = Settle::new(env)?;
        match client {
            None => settle.finish(Ok(Value::Null)),
            Some(client) => {
                std::thread::Builder::new()
                    .name("push-sdk-close".to_owned())
                    .spawn(move || {
                        // Calls that do not end in time keep the database open: `timeout`.
                        if !pending.wait_empty(CLOSE_WAIT) {
                            let _ = client.disconnect();
                            settle.finish(Err(SdkError::Timeout));
                            return;
                        }
                        settle.finish(block_on(client.close()).map(|()| Value::Null));
                    })
                    .map_err(|_| invalid("cannot start a thread"))?;
            }
        }
        Ok(promise)
    }

    // ----- account -----

    #[napi(catch_unwind)]
    pub fn sign_up<'env>(
        &self,
        env: &'env Env,
        email: String,
        password: String,
        handle: String,
        display_name: String,
    ) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            client
                .sign_up(&email, &password, &handle, &display_name)
                .await
                .map(|()| Value::Null)
        })
    }

    #[napi(catch_unwind)]
    pub fn resend_verification<'env>(
        &self,
        env: &'env Env,
        email: String,
    ) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            client
                .resend_verification(&email)
                .await
                .map(|()| Value::Null)
        })
    }

    #[napi(catch_unwind)]
    pub fn forgot_password<'env>(
        &self,
        env: &'env Env,
        email: String,
    ) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            client.forgot_password(&email).await.map(|()| Value::Null)
        })
    }

    #[napi(catch_unwind)]
    pub fn sign_in<'env>(
        &self,
        env: &'env Env,
        email: String,
        password: String,
        device_name: String,
        platform: String,
    ) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            let platform = json::platform(&platform)?;
            let account = client
                .sign_in(&email, &password, &device_name, platform)
                .await?;
            Ok(json::account(&account))
        })
    }

    #[napi(catch_unwind)]
    pub fn sign_in_with_entra<'env>(
        &self,
        env: &'env Env,
        access_token: String,
        handle: Option<String>,
        device_name: String,
        platform: String,
    ) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            let platform = json::platform(&platform)?;
            let account = client
                .sign_in_with_entra(&access_token, handle.as_deref(), &device_name, platform)
                .await?;
            Ok(json::account(&account))
        })
    }

    /// The signed-in account, or null: from the bridge's cache, so it never waits.
    #[napi(catch_unwind)]
    pub fn account(&self) -> napi::Result<Value> {
        self.now(|client| {
            Ok(client
                .account()?
                .as_ref()
                .map_or(Value::Null, json::account))
        })
    }

    #[napi(catch_unwind)]
    pub fn sign_out<'env>(&self, env: &'env Env) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            client.sign_out().await.map(|()| Value::Null)
        })
    }

    // ----- connection -----

    #[napi(catch_unwind)]
    pub fn connect(&self) -> napi::Result<()> {
        self.now(Client::connect)
    }

    #[napi(catch_unwind)]
    pub fn disconnect(&self) -> napi::Result<()> {
        self.now(Client::disconnect)
    }

    #[napi(catch_unwind)]
    pub fn connection_state(&self) -> napi::Result<Value> {
        self.now(|client| Ok(json::connection_state(client.connection_state())))
    }

    #[napi(catch_unwind)]
    pub fn attachment_max_bytes(&self) -> napi::Result<Option<f64>> {
        self.now(|client| Ok(client.attachment_max_bytes().map(|limit| limit as f64)))
    }

    #[napi(catch_unwind)]
    pub fn wait_connected<'env>(
        &self,
        env: &'env Env,
        timeout_ms: u32,
    ) -> napi::Result<Object<'env>> {
        let timeout = std::time::Duration::from_millis(u64::from(timeout_ms));
        self.promise(env, |client| async move {
            client.wait_connected(timeout).await.map(|()| Value::Null)
        })
    }

    /// Encrypts the database with a new key of 32 bytes, or without one decrypts it.
    #[napi(catch_unwind)]
    pub fn change_database_key<'env>(
        &self,
        env: &'env Env,
        database_key: Option<Buffer>,
    ) -> napi::Result<Object<'env>> {
        let key = database_key
            .as_deref()
            .map(DatabaseKey::from_bytes)
            .transpose()
            .map_err(|error| failure(&error))?;
        self.promise(env, |client| async move {
            client
                .change_database_key(key.as_ref())
                .await
                .map(|()| Value::Null)
        })
    }

    // ----- local data -----

    #[napi(catch_unwind)]
    pub fn conversations<'env>(&self, env: &'env Env) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            Ok(json::list(&client.conversations()?, json::conversation))
        })
    }

    /// One conversation, or null.
    #[napi(catch_unwind)]
    pub fn conversation<'env>(&self, env: &'env Env, id: String) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            let found = client.conversation(conversation_id(&id)?)?;
            Ok(found.as_ref().map_or(Value::Null, json::conversation))
        })
    }

    #[napi(catch_unwind)]
    pub fn messages<'env>(
        &self,
        env: &'env Env,
        conversation: String,
        before_seq: Option<i64>,
        limit: u32,
    ) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            let messages = client.messages(conversation_id(&conversation)?, before_seq, limit)?;
            Ok(json::list(&messages, json::message))
        })
    }

    #[napi(catch_unwind)]
    pub fn contacts<'env>(&self, env: &'env Env) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            Ok(json::list(&client.contacts()?, json::contact))
        })
    }

    // ----- sending -----

    /// Queues a message; resolves to the local echo.
    #[napi(catch_unwind)]
    pub fn send<'env>(
        &self,
        env: &'env Env,
        conversation: String,
        text: String,
    ) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            let message = client.send(conversation_id(&conversation)?, &text)?;
            Ok(json::message(&message))
        })
    }

    /// Queues a card (a RICH body); resolves to the local echo.
    #[napi(catch_unwind)]
    pub fn send_rich<'env>(
        &self,
        env: &'env Env,
        conversation: String,
        body: String,
    ) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            let message = client.send_rich(conversation_id(&conversation)?, &body)?;
            Ok(json::message(&message))
        })
    }

    /// Queues an answer to a card (an ANSWER body); resolves to the local echo.
    #[napi(catch_unwind)]
    pub fn send_answer<'env>(
        &self,
        env: &'env Env,
        conversation: String,
        body: String,
    ) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            let message = client.send_answer(conversation_id(&conversation)?, &body)?;
            Ok(json::message(&message))
        })
    }

    /// Queues a text message with 1 to 4 images; resolves to the local echo.
    #[napi(catch_unwind)]
    pub fn send_images<'env>(
        &self,
        env: &'env Env,
        conversation: String,
        images: Vec<NativeImage>,
        caption: Option<String>,
    ) -> napi::Result<Object<'env>> {
        let images: Vec<ImageUpload> = images
            .into_iter()
            .map(|image| ImageUpload {
                bytes: image.data.to_vec(),
                media_type: image.media_type,
            })
            .collect();
        self.promise(env, |client| async move {
            let id = conversation_id(&conversation)?;
            let caption = caption.unwrap_or_default();
            let message = client.send_images(id, images, &caption).await?;
            Ok(json::message(&message))
        })
    }

    /// Resolves to `{url, expiresAt}`, a short-lived link to the full image.
    #[napi(catch_unwind)]
    pub fn attachment_link<'env>(
        &self,
        env: &'env Env,
        message: String,
        attachment: String,
    ) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            let message: MessageId = json::id(&message, "messageId")?;
            let attachment: AttachmentId = json::id(&attachment, "attachmentId")?;
            Ok(json::attachment_link(
                &client.attachment_link(message, attachment).await?,
            ))
        })
    }

    /// Resolves to the full image's bytes.
    #[napi(catch_unwind)]
    pub fn download_attachment<'env>(
        &self,
        env: &'env Env,
        message: String,
        attachment: String,
    ) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            let message: MessageId = json::id(&message, "messageId")?;
            let attachment: AttachmentId = json::id(&attachment, "attachmentId")?;
            let image = client.download_attachment(message, attachment).await?;
            Ok(Buffer::from(image))
        })
    }

    /// Resolves to the change's id.
    #[napi(catch_unwind)]
    pub fn edit<'env>(
        &self,
        env: &'env Env,
        conversation: String,
        target: String,
        text: String,
    ) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            let target: ClientMsgId = json::id(&target, "clientMsgId")?;
            let change = client.edit(conversation_id(&conversation)?, target, &text)?;
            Ok(Value::String(change.to_string()))
        })
    }

    /// Resolves to the change's id.
    #[napi(catch_unwind)]
    pub fn delete<'env>(
        &self,
        env: &'env Env,
        conversation: String,
        target: String,
    ) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            let target: ClientMsgId = json::id(&target, "clientMsgId")?;
            let change = client.delete(conversation_id(&conversation)?, target)?;
            Ok(Value::String(change.to_string()))
        })
    }

    /// Resolves to whether the message was taken back.
    #[napi(catch_unwind)]
    pub fn cancel<'env>(
        &self,
        env: &'env Env,
        conversation: String,
        message: String,
    ) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            let message: ClientMsgId = json::id(&message, "clientMsgId")?;
            Ok(Value::Bool(
                client.cancel(conversation_id(&conversation)?, message)?,
            ))
        })
    }

    #[napi(catch_unwind)]
    pub fn mark_read<'env>(
        &self,
        env: &'env Env,
        conversation: String,
        seq: i64,
    ) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            client
                .mark_read(conversation_id(&conversation)?, seq)
                .map(|()| Value::Null)
        })
    }

    // ----- requests -----

    #[napi(catch_unwind)]
    pub fn list_conversations<'env>(&self, env: &'env Env) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            Ok(json::list(
                &client.list_conversations().await?,
                json::conversation,
            ))
        })
    }

    #[napi(catch_unwind)]
    pub fn fetch_history<'env>(
        &self,
        env: &'env Env,
        conversation: String,
        before_seq: Option<i64>,
        limit: u32,
    ) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            let id = conversation_id(&conversation)?;
            let messages = client.fetch_history(id, before_seq, limit).await?;
            Ok(json::list(&messages, json::message))
        })
    }

    #[napi(catch_unwind)]
    pub fn open_direct<'env>(&self, env: &'env Env, peer: String) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            let conversation = client.open_direct(user_id(&peer)?).await?;
            Ok(json::conversation(&conversation))
        })
    }

    /// Hides a direct conversation on all of the user's devices; resolves to it.
    #[napi(catch_unwind)]
    pub fn hide_conversation<'env>(
        &self,
        env: &'env Env,
        id: String,
    ) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            let conversation = client.hide_conversation(conversation_id(&id)?).await?;
            Ok(json::conversation(&conversation))
        })
    }

    /// Shows a hidden direct conversation again; resolves to it.
    #[napi(catch_unwind)]
    pub fn unhide_conversation<'env>(
        &self,
        env: &'env Env,
        id: String,
    ) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            let conversation = client.unhide_conversation(conversation_id(&id)?).await?;
            Ok(json::conversation(&conversation))
        })
    }

    #[napi(catch_unwind)]
    pub fn list_contacts<'env>(&self, env: &'env Env) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            Ok(json::list(&client.list_contacts().await?, json::contact))
        })
    }

    /// `request`, `accept`, `decline`, `block` or `unblock`; resolves to the relationship.
    #[napi(catch_unwind)]
    pub fn change_contact<'env>(
        &self,
        env: &'env Env,
        change: String,
        user: String,
    ) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            let user = user_id(&user)?;
            let contact = match change.as_str() {
                "request" => client.request_contact(user).await?,
                "accept" => client.accept_contact(user).await?,
                "decline" => client.decline_contact(user).await?,
                "block" => client.block(user).await?,
                "unblock" => client.unblock(user).await?,
                _ => return Err(SdkError::Invalid(format!("no contact change {change:?}"))),
            };
            Ok(json::contact(&contact))
        })
    }

    #[napi(catch_unwind)]
    pub fn create_invite<'env>(
        &self,
        env: &'env Env,
        expires_in_s: u32,
        max_uses: u32,
    ) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            Ok(json::invite(
                &client.create_invite(expires_in_s, max_uses).await?,
            ))
        })
    }

    /// Resolves to the inviter's user id.
    #[napi(catch_unwind)]
    pub fn redeem_invite<'env>(&self, env: &'env Env, code: String) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            Ok(Value::String(
                client.redeem_invite(&code).await?.to_string(),
            ))
        })
    }

    #[napi(catch_unwind)]
    pub fn revoke_invite<'env>(&self, env: &'env Env, code: String) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            client.revoke_invite(&code).await.map(|()| Value::Null)
        })
    }

    #[napi(catch_unwind)]
    pub fn profiles<'env>(&self, env: &'env Env, ids: Vec<String>) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            let ids = ids
                .iter()
                .map(|id| user_id(id))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(json::list(&client.profiles(ids).await?, json::profile))
        })
    }

    #[napi(catch_unwind)]
    pub fn lookup<'env>(&self, env: &'env Env, handle: String) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            Ok(json::profile(&client.lookup(&handle).await?))
        })
    }

    #[napi(catch_unwind)]
    pub fn update_profile<'env>(
        &self,
        env: &'env Env,
        display_name: Option<String>,
        handle: Option<String>,
    ) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            Ok(json::profile(
                &client
                    .update_profile(display_name.as_deref(), handle.as_deref())
                    .await?,
            ))
        })
    }

    #[napi(catch_unwind)]
    pub fn owned_agents<'env>(&self, env: &'env Env) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            Ok(json::owned_agents(&client.owned_agents().await?))
        })
    }

    #[napi(catch_unwind)]
    pub fn devices<'env>(&self, env: &'env Env) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            Ok(json::list(&client.devices().await?, json::device))
        })
    }

    #[napi(catch_unwind)]
    pub fn revoke_device<'env>(
        &self,
        env: &'env Env,
        device: String,
    ) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            let device: DeviceId = json::id(&device, "deviceId")?;
            client.revoke_device(device).await.map(|()| Value::Null)
        })
    }

    // ----- activity and presence -----

    /// `typing`, `working`, `waiting` or `idle`, with an optional label; resolves once
    /// queued (fire and forget).
    #[napi(catch_unwind)]
    pub fn send_activity<'env>(
        &self,
        env: &'env Env,
        conversation: String,
        state: String,
        label: Option<String>,
    ) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            let id = conversation_id(&conversation)?;
            let state = json::activity_state(&state)?;
            client
                .send_activity(id, state, label.as_deref())
                .await
                .map(|()| Value::Null)
        })
    }

    #[napi(catch_unwind)]
    pub fn get_presence<'env>(
        &self,
        env: &'env Env,
        ids: Vec<String>,
    ) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            let ids = ids
                .iter()
                .map(|id| user_id(id))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(json::list(
                &client.get_presence(&ids).await?,
                json::presence,
            ))
        })
    }

    /// Resolves to the setting now.
    #[napi(catch_unwind)]
    pub fn set_presence_sharing<'env>(
        &self,
        env: &'env Env,
        share: bool,
    ) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            Ok(Value::Bool(client.set_presence_sharing(share).await?))
        })
    }

    #[napi(catch_unwind)]
    pub fn presence_sharing<'env>(&self, env: &'env Env) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            Ok(Value::Bool(client.presence_sharing().await?))
        })
    }

    // ----- audit disclosure -----

    /// Resolves to the user's own audit status, or null while audit is off.
    #[napi(catch_unwind)]
    pub fn audit_status<'env>(&self, env: &'env Env) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            Ok(json::optional_audit_self(client.audit_status()?.as_ref()))
        })
    }

    /// Resolves to the status from the server, or null while audit is off.
    #[napi(catch_unwind)]
    pub fn refresh_audit_status<'env>(&self, env: &'env Env) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            let status = client.refresh_audit_status().await?;
            Ok(json::optional_audit_self(status.as_ref()))
        })
    }

    /// Resolves to the status now.
    #[napi(catch_unwind)]
    pub fn set_audit_opt_out<'env>(
        &self,
        env: &'env Env,
        opted_out: bool,
    ) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            Ok(json::audit_self(
                &client.set_audit_opt_out(opted_out).await?,
            ))
        })
    }

    /// Resolves to the invite's creator and notice.
    #[napi(catch_unwind)]
    pub fn preview_invite<'env>(&self, env: &'env Env, code: String) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            Ok(json::invite_notice(&client.preview_invite(&code).await?))
        })
    }

    /// Resolves to the invite's creator and notice; rejects with `audit_notice_changed`
    /// when the confirmed notice changed.
    #[napi(catch_unwind)]
    pub fn redeem_invite_with<'env>(
        &self,
        env: &'env Env,
        code: String,
        confirmed_recorded: Option<bool>,
    ) -> napi::Result<Object<'env>> {
        self.promise(env, |client| async move {
            let redeemed = client.redeem_invite_with(&code, confirmed_recorded);
            Ok(json::invite_notice(&redeemed.await?))
        })
    }
}
