//! The client's calls (spec §8.2), one C function each.

use std::ffi::c_char;
use std::time::Duration;

use push_sdk::{
    AttachmentId, ClientMsgId, ConversationId, DatabaseKey, DeviceId, MessageId, SdkError, UserId,
};
use push_sdk_ffi::json;

use crate::{
    PushClient, PushError, buffer, bytes, guard, handle, owned, place, put_json, text, wait,
};

// ----- account -----

/// Signs up; auth-svc emails a verification link.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_sign_up(
    client: *const PushClient,
    email: *const c_char,
    password: *const c_char,
    handle_name: *const c_char,
    display_name: *const c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let this = unsafe { handle(client) }?;
        let (email, password) = unsafe { (text(email, "email")?, text(password, "password")?) };
        let (handle_name, display_name) = unsafe {
            (
                text(handle_name, "handle_name")?,
                text(display_name, "display_name")?,
            )
        };
        wait(
            this.client
                .sign_up(email, password, handle_name, display_name),
        )
    })
}

/// Sends the verification email again.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_resend_verification(
    client: *const PushClient,
    email: *const c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let this = unsafe { handle(client) }?;
        let email = unsafe { text(email, "email") }?;
        wait(this.client.resend_verification(email))
    })
}

/// Emails a password-reset link.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_forgot_password(
    client: *const PushClient,
    email: *const c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let this = unsafe { handle(client) }?;
        let email = unsafe { text(email, "email") }?;
        wait(this.client.forgot_password(email))
    })
}

/// Signs in on this device (`platform`: `ios`, `android`, `web`, `desktop` or `other`);
/// `*account_json` gets `{"userId", "deviceId"}`. Then connect.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_sign_in(
    client: *const PushClient,
    email: *const c_char,
    password: *const c_char,
    device_name: *const c_char,
    platform: *const c_char,
    account_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(account_json, "account_json")?;
        let this = unsafe { handle(client) }?;
        let (email, password) = unsafe { (text(email, "email")?, text(password, "password")?) };
        let (device_name, platform) = unsafe {
            (
                text(device_name, "device_name")?,
                text(platform, "platform")?,
            )
        };
        let platform = json::platform(platform)?;
        let account = wait(this.client.sign_in(email, password, device_name, platform))?;
        put_json(out, &json::account(&account));
        Ok(())
    })
}

/// Signs in on this device with a Microsoft Entra ID access token the app obtained (MSAL);
/// `handle_name` (may be NULL) names the account on its first sign-in only. `*account_json`
/// gets `{"userId", "deviceId"}`. Then connect. The token is never stored or logged.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_sign_in_with_entra(
    client: *const PushClient,
    access_token: *const c_char,
    handle_name: *const c_char,
    device_name: *const c_char,
    platform: *const c_char,
    account_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(account_json, "account_json")?;
        let this = unsafe { handle(client) }?;
        let access_token = unsafe { text(access_token, "access_token") }?;
        let handle_name = if handle_name.is_null() {
            None
        } else {
            Some(unsafe { text(handle_name, "handle_name") }?)
        };
        let (device_name, platform) = unsafe {
            (
                text(device_name, "device_name")?,
                text(platform, "platform")?,
            )
        };
        let platform = json::platform(platform)?;
        let account =
            wait(
                this.client
                    .sign_in_with_entra(access_token, handle_name, device_name, platform),
            )?;
        put_json(out, &json::account(&account));
        Ok(())
    })
}

/// The signed-in account as `{"userId", "deviceId"}`, or `null`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_account(
    client: *const PushClient,
    account_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(account_json, "account_json")?;
        let this = unsafe { handle(client) }?;
        let account = this.client.account()?;
        put_json(
            out,
            &account
                .as_ref()
                .map_or(serde_json::Value::Null, json::account),
        );
        Ok(())
    })
}

/// Signs this device out for good: forgets the credentials, erases the local data and asks
/// the server to revoke the device (spec §8.5).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_sign_out(
    client: *const PushClient,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let this = unsafe { handle(client) }?;
        wait(this.client.sign_out())
    })
}

// ----- connection -----

/// Connects, and keeps reconnecting until `push_client_disconnect`. Returns at once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_connect(
    client: *const PushClient,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || unsafe { handle(client) }?.client.connect())
}

/// Closes the connection and stops reconnecting. Returns at once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_disconnect(
    client: *const PushClient,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || unsafe { handle(client) }?.client.disconnect())
}

/// The connection's state as `{"state": …}` (`attempt` and `retryInMs` while
/// reconnecting).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_connection_state(
    client: *const PushClient,
    state_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(state_json, "state_json")?;
        let this = unsafe { handle(client) }?;
        put_json(out, &json::connection_state(this.client.connection_state()));
        Ok(())
    })
}

/// Maximum bytes per image on the current connection; zero if unknown or offline.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_attachment_max_bytes(
    client: *const PushClient,
    max_bytes: *mut u64,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = buffer(max_bytes, "max_bytes")?;
        let this = unsafe { handle(client) }?;
        unsafe { *out = this.client.attachment_max_bytes().unwrap_or(0) };
        Ok(())
    })
}

/// Waits until connected, up to `timeout_ms` (`offline` if not).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_wait_connected(
    client: *const PushClient,
    timeout_ms: u32,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let this = unsafe { handle(client) }?;
        let timeout = Duration::from_millis(u64::from(timeout_ms));
        wait(this.client.wait_connected(timeout))
    })
}

/// Encrypts the local database with a new key of `PUSH_DATABASE_KEY_LEN` bytes, or with
/// NULL decrypts it (a non-zero length with a NULL key is `invalid`). The next open needs the new key.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_change_database_key(
    client: *const PushClient,
    database_key: *const u8,
    database_key_len: usize,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let this = unsafe { handle(client) }?;
        let key = unsafe { bytes(database_key, database_key_len) }?
            .map(DatabaseKey::from_bytes)
            .transpose()?;
        wait(this.client.change_database_key(key.as_ref()))
    })
}

// ----- local data -----

unsafe fn conversation_id(value: *const c_char) -> Result<ConversationId, SdkError> {
    json::id(
        unsafe { text(value, "conversation_id") }?,
        "conversation_id",
    )
}

unsafe fn user_id(value: *const c_char) -> Result<UserId, SdkError> {
    json::id(unsafe { text(value, "user_id") }?, "user_id")
}

unsafe fn client_msg_id(value: *const c_char, what: &str) -> Result<ClientMsgId, SdkError> {
    json::id(unsafe { text(value, what) }?, what)
}

/// Every conversation this device knows, as a JSON array, most recently changed first.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_conversations(
    client: *const PushClient,
    conversations_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(conversations_json, "conversations_json")?;
        let this = unsafe { handle(client) }?;
        let conversations = this.client.conversations()?;
        put_json(out, &json::list(&conversations, json::conversation));
        Ok(())
    })
}

/// One conversation as JSON, or `null` if this device does not know it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_conversation(
    client: *const PushClient,
    conversation_id_text: *const c_char,
    conversation_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(conversation_json, "conversation_json")?;
        let this = unsafe { handle(client) }?;
        let id = unsafe { conversation_id(conversation_id_text) }?;
        let found = this.client.conversation(id)?;
        put_json(
            out,
            &found
                .as_ref()
                .map_or(serde_json::Value::Null, json::conversation),
        );
        Ok(())
    })
}

/// Up to `limit` stored messages before `*before_seq` (NULL: the newest, then those still
/// in the outbox), oldest first, as a JSON array.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_messages(
    client: *const PushClient,
    conversation_id_text: *const c_char,
    before_seq: *const i64,
    limit: u32,
    messages_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(messages_json, "messages_json")?;
        let this = unsafe { handle(client) }?;
        let id = unsafe { conversation_id(conversation_id_text) }?;
        let before = unsafe { before_seq.as_ref() }.copied();
        let messages = this.client.messages(id, before, limit)?;
        put_json(out, &json::list(&messages, json::message));
        Ok(())
    })
}

/// The user's relationships as this device knows them, as a JSON array.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_contacts(
    client: *const PushClient,
    contacts_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(contacts_json, "contacts_json")?;
        let this = unsafe { handle(client) }?;
        let contacts = this.client.contacts()?;
        put_json(out, &json::list(&contacts, json::contact));
        Ok(())
    })
}

// ----- sending -----

/// Queues a text message; `*message_json` gets the local echo (its `clientMsgId` is the
/// handle for edit, delete and cancel). Sent once connected, in order.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_send(
    client: *const PushClient,
    conversation_id_text: *const c_char,
    message_text: *const c_char,
    message_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(message_json, "message_json")?;
        let this = unsafe { handle(client) }?;
        let id = unsafe { conversation_id(conversation_id_text) }?;
        let body = unsafe { text(message_text, "text") }?;
        let message = this.client.send(id, body)?;
        put_json(out, &json::message(&message));
        Ok(())
    })
}

/// Queues a card: `rich_json` is a RICH body `{"tpl", "params", "fallback"}`, checked as
/// an envelope (`invalid` otherwise). `*message_json` gets the local echo, as with
/// `push_client_send`; the server checks the template and may refuse it later.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_send_rich(
    client: *const PushClient,
    conversation_id_text: *const c_char,
    rich_json: *const c_char,
    message_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(message_json, "message_json")?;
        let this = unsafe { handle(client) }?;
        let id = unsafe { conversation_id(conversation_id_text) }?;
        let body = unsafe { text(rich_json, "rich_json") }?;
        let message = this.client.send_rich(id, body)?;
        put_json(out, &json::message(&message));
        Ok(())
    })
}

/// Queues an answer to a card: `answer_json` is an ANSWER body `{"card", "values",
/// "fallback"}` naming a card held in the conversation, from someone else and not
/// answered yet (`invalid` otherwise). `*message_json` gets the local echo.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_send_answer(
    client: *const PushClient,
    conversation_id_text: *const c_char,
    answer_json: *const c_char,
    message_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(message_json, "message_json")?;
        let this = unsafe { handle(client) }?;
        let id = unsafe { conversation_id(conversation_id_text) }?;
        let body = unsafe { text(answer_json, "answer_json") }?;
        let message = this.client.send_answer(id, body)?;
        put_json(out, &json::message(&message));
        Ok(())
    })
}

/// Changes the text of one of the user's messages, or a card's RICH body (not an answer,
/// nor an answered card); `*change_id` gets the id of the change.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_edit(
    client: *const PushClient,
    conversation_id_text: *const c_char,
    target_client_msg_id: *const c_char,
    message_text: *const c_char,
    change_id: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(change_id, "change_id")?;
        let this = unsafe { handle(client) }?;
        let id = unsafe { conversation_id(conversation_id_text) }?;
        let target = unsafe { client_msg_id(target_client_msg_id, "target_client_msg_id") }?;
        let body = unsafe { text(message_text, "text") }?;
        let change = this.client.edit(id, target, body)?;
        unsafe { *out = owned(change.to_string()) };
        Ok(())
    })
}

/// Deletes one of the user's messages; `*change_id` gets the id of the change.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_delete(
    client: *const PushClient,
    conversation_id_text: *const c_char,
    target_client_msg_id: *const c_char,
    change_id: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(change_id, "change_id")?;
        let this = unsafe { handle(client) }?;
        let id = unsafe { conversation_id(conversation_id_text) }?;
        let target = unsafe { client_msg_id(target_client_msg_id, "target_client_msg_id") }?;
        let change = this.client.delete(id, target)?;
        unsafe { *out = owned(change.to_string()) };
        Ok(())
    })
}

/// Takes back a message never sent; `*cancelled` says whether it was.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_cancel(
    client: *const PushClient,
    conversation_id_text: *const c_char,
    message_client_msg_id: *const c_char,
    cancelled: *mut bool,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = buffer(cancelled, "cancelled")?;
        let this = unsafe { handle(client) }?;
        let id = unsafe { conversation_id(conversation_id_text) }?;
        let message = unsafe { client_msg_id(message_client_msg_id, "client_msg_id") }?;
        let taken_back = this.client.cancel(id, message)?;
        unsafe { *out = taken_back };
        Ok(())
    })
}

/// Marks the conversation read up to `seq`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_mark_read(
    client: *const PushClient,
    conversation_id_text: *const c_char,
    seq: i64,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let this = unsafe { handle(client) }?;
        let id = unsafe { conversation_id(conversation_id_text) }?;
        this.client.mark_read(id, seq)
    })
}

// ----- image attachments -----

unsafe fn message_id(value: *const c_char) -> Result<MessageId, SdkError> {
    json::id(unsafe { text(value, "message_id") }?, "message_id")
}

unsafe fn attachment_id(value: *const c_char) -> Result<AttachmentId, SdkError> {
    json::id(unsafe { text(value, "attachment_id") }?, "attachment_id")
}

/// Queues a text message with 1 to 4 images: `images_json` is `[{"mediaType", "data"}]`,
/// `data` the image's bytes as base64 (PNG, JPEG, WebP or GIF, at most the advertised
/// attachment limit each, or 10 MiB when unknown);
/// `caption` may be NULL or empty. All are checked first (`invalid`). `*message_json` gets
/// the local echo, as with `push_client_send`; the images are uploaded, then the message
/// sent, once connected. Its `attachments` come with the server's delivery of it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_send_images(
    client: *const PushClient,
    conversation_id_text: *const c_char,
    images_json: *const c_char,
    caption: *const c_char,
    message_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(message_json, "message_json")?;
        let this = unsafe { handle(client) }?;
        let id = unsafe { conversation_id(conversation_id_text) }?;
        let images: serde_json::Value =
            serde_json::from_str(unsafe { text(images_json, "images_json") }?)
                .map_err(|_| SdkError::Invalid("images_json is not JSON".to_owned()))?;
        let images = json::images(images)?;
        let caption = if caption.is_null() {
            ""
        } else {
            unsafe { text(caption, "caption") }?
        };
        let message = wait(this.client.send_images(id, images, caption))?;
        put_json(out, &json::message(&message));
        Ok(())
    })
}

/// A short-lived link to the full image of an attachment on a message, as `{"url",
/// "expiresAt"}`: an absolute URL that needs no token until it expires (5 minutes by
/// default). Never log or share it; ask again once it expired. `not_available`: the server
/// takes no signature in a URL.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_attachment_link(
    client: *const PushClient,
    message_id_text: *const c_char,
    attachment_id_text: *const c_char,
    link_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(link_json, "link_json")?;
        let this = unsafe { handle(client) }?;
        let message = unsafe { message_id(message_id_text) }?;
        let attachment = unsafe { attachment_id(attachment_id_text) }?;
        let link = wait(this.client.attachment_link(message, attachment))?;
        put_json(out, &json::attachment_link(&link));
        Ok(())
    })
}

/// Downloads the full image of an attachment on a message (with the access token, so no URL
/// carries a credential), checked against its stored size and SHA-256. `*data` gets the bytes
/// and `*data_len` their length; free them with `push_bytes_free(data, data_len)`.
/// `not_found`: the image is gone (its message was deleted).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_download_attachment(
    client: *const PushClient,
    message_id_text: *const c_char,
    attachment_id_text: *const c_char,
    data: *mut *mut u8,
    data_len: *mut usize,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(data, "data")?;
        let out_len = buffer(data_len, "data_len")?;
        let this = unsafe { handle(client) }?;
        let message = unsafe { message_id(message_id_text) }?;
        let attachment = unsafe { attachment_id(attachment_id_text) }?;
        let image = wait(this.client.download_attachment(message, attachment))?;
        let image = image.into_boxed_slice();
        unsafe { *out_len = image.len() };
        unsafe { *out = Box::into_raw(image).cast::<u8>() };
        Ok(())
    })
}

// ----- requests (blocking) -----

/// Lists the conversations from the server, stores what changed and returns all, as a
/// JSON array.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_list_conversations(
    client: *const PushClient,
    conversations_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(conversations_json, "conversations_json")?;
        let this = unsafe { handle(client) }?;
        let conversations = wait(this.client.list_conversations())?;
        put_json(out, &json::list(&conversations, json::conversation));
        Ok(())
    })
}

/// Loads up to `limit` older messages before `*before_seq` (NULL: the newest) from the
/// server and stores them; oldest first, as a JSON array.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_fetch_history(
    client: *const PushClient,
    conversation_id_text: *const c_char,
    before_seq: *const i64,
    limit: u32,
    messages_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(messages_json, "messages_json")?;
        let this = unsafe { handle(client) }?;
        let id = unsafe { conversation_id(conversation_id_text) }?;
        let before = unsafe { before_seq.as_ref() }.copied();
        let messages = wait(this.client.fetch_history(id, before, limit))?;
        put_json(out, &json::list(&messages, json::message));
        Ok(())
    })
}

/// The direct conversation with an accepted contact, created the first time, as JSON.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_open_direct(
    client: *const PushClient,
    peer_user_id: *const c_char,
    conversation_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(conversation_json, "conversation_json")?;
        let this = unsafe { handle(client) }?;
        let peer = unsafe { user_id(peer_user_id) }?;
        let conversation = wait(this.client.open_direct(peer))?;
        put_json(out, &json::conversation(&conversation));
        Ok(())
    })
}

/// Hides a direct conversation from the user's own listings, on all of their devices (a
/// new message shows it again); writes the conversation as JSON. `invalid` for a group.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_hide_conversation(
    client: *const PushClient,
    conversation_id_text: *const c_char,
    conversation_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(conversation_json, "conversation_json")?;
        let this = unsafe { handle(client) }?;
        let id = unsafe { conversation_id(conversation_id_text) }?;
        let conversation = wait(this.client.hide_conversation(id))?;
        put_json(out, &json::conversation(&conversation));
        Ok(())
    })
}

/// Shows a hidden direct conversation again, on all of the user's devices; writes the
/// conversation as JSON.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_unhide_conversation(
    client: *const PushClient,
    conversation_id_text: *const c_char,
    conversation_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(conversation_json, "conversation_json")?;
        let this = unsafe { handle(client) }?;
        let id = unsafe { conversation_id(conversation_id_text) }?;
        let conversation = wait(this.client.unhide_conversation(id))?;
        put_json(out, &json::conversation(&conversation));
        Ok(())
    })
}
/// Lists the user's relationships from the server, as a JSON array.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_list_contacts(
    client: *const PushClient,
    contacts_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(contacts_json, "contacts_json")?;
        let this = unsafe { handle(client) }?;
        let contacts = wait(this.client.list_contacts())?;
        put_json(out, &json::list(&contacts, json::contact));
        Ok(())
    })
}

/// What a contact call does.
#[derive(Clone, Copy)]
enum ContactCall {
    Request,
    Accept,
    Decline,
    Block,
    Unblock,
}

unsafe fn contact_call(
    client: *const PushClient,
    call: ContactCall,
    user: *const c_char,
    contact_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(contact_json, "contact_json")?;
        let this = unsafe { handle(client) }?;
        let user = unsafe { user_id(user) }?;
        let client = &this.client;
        let contact = wait(async move {
            match call {
                ContactCall::Request => client.request_contact(user).await,
                ContactCall::Accept => client.accept_contact(user).await,
                ContactCall::Decline => client.decline_contact(user).await,
                ContactCall::Block => client.block(user).await,
                ContactCall::Unblock => client.unblock(user).await,
            }
        })?;
        put_json(out, &json::contact(&contact));
        Ok(())
    })
}

/// Asks another user to become a contact; `*contact_json` gets the relationship now.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_request_contact(
    client: *const PushClient,
    user: *const c_char,
    contact_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    unsafe { contact_call(client, ContactCall::Request, user, contact_json, error) }
}

/// Accepts a contact request.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_accept_contact(
    client: *const PushClient,
    user: *const c_char,
    contact_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    unsafe { contact_call(client, ContactCall::Accept, user, contact_json, error) }
}

/// Declines a contact request.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_decline_contact(
    client: *const PushClient,
    user: *const c_char,
    contact_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    unsafe { contact_call(client, ContactCall::Decline, user, contact_json, error) }
}

/// Blocks a user.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_block(
    client: *const PushClient,
    user: *const c_char,
    contact_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    unsafe { contact_call(client, ContactCall::Block, user, contact_json, error) }
}

/// Unblocks a user.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_unblock(
    client: *const PushClient,
    user: *const c_char,
    contact_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    unsafe { contact_call(client, ContactCall::Unblock, user, contact_json, error) }
}

/// Creates an invite code valid for `expires_in_s` seconds and `max_uses` uses, as JSON.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_create_invite(
    client: *const PushClient,
    expires_in_s: u32,
    max_uses: u32,
    invite_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(invite_json, "invite_json")?;
        let this = unsafe { handle(client) }?;
        let invite = wait(this.client.create_invite(expires_in_s, max_uses))?;
        put_json(out, &json::invite(&invite));
        Ok(())
    })
}

/// Redeems an invite code; `*inviter_user_id` gets its creator, now a contact.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_redeem_invite(
    client: *const PushClient,
    code: *const c_char,
    inviter_user_id: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(inviter_user_id, "inviter_user_id")?;
        let this = unsafe { handle(client) }?;
        let code = unsafe { text(code, "code") }?;
        let inviter = wait(this.client.redeem_invite(code))?;
        unsafe { *out = owned(inviter.to_string()) };
        Ok(())
    })
}

/// Revokes one of the user's invites.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_revoke_invite(
    client: *const PushClient,
    code: *const c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let this = unsafe { handle(client) }?;
        let code = unsafe { text(code, "code") }?;
        wait(this.client.revoke_invite(code))
    })
}

/// The profiles among `count` user ids the user may see, as a JSON array.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_profiles(
    client: *const PushClient,
    user_ids: *const *const c_char,
    count: usize,
    profiles_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(profiles_json, "profiles_json")?;
        let this = unsafe { handle(client) }?;
        let ids = if count == 0 {
            &[][..]
        } else if user_ids.is_null() {
            return Err(SdkError::Invalid("user_ids is NULL".to_owned()));
        } else {
            unsafe { std::slice::from_raw_parts(user_ids, count) }
        };
        let ids = ids
            .iter()
            .map(|id| unsafe { user_id(*id) })
            .collect::<Result<Vec<_>, _>>()?;
        let profiles = wait(this.client.profiles(ids))?;
        put_json(out, &json::list(&profiles, json::profile));
        Ok(())
    })
}

/// The profile with a handle, as JSON.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_lookup(
    client: *const PushClient,
    handle_name: *const c_char,
    profile_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(profile_json, "profile_json")?;
        let this = unsafe { handle(client) }?;
        let handle_name = unsafe { text(handle_name, "handle_name") }?;
        let profile = wait(this.client.lookup(handle_name))?;
        put_json(out, &json::profile(&profile));
        Ok(())
    })
}

/// Changes the user's display name, handle or both; NULL leaves one as it is (at least
/// one must be given). `*profile_json` gets the profile after the change.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_update_profile(
    client: *const PushClient,
    display_name: *const c_char,
    handle_name: *const c_char,
    profile_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(profile_json, "profile_json")?;
        let this = unsafe { handle(client) }?;
        let display_name = if display_name.is_null() {
            None
        } else {
            Some(unsafe { text(display_name, "display_name") }?)
        };
        let handle_name = if handle_name.is_null() {
            None
        } else {
            Some(unsafe { text(handle_name, "handle_name") }?)
        };
        let profile = wait(this.client.update_profile(display_name, handle_name))?;
        put_json(out, &json::profile(&profile));
        Ok(())
    })
}

/// The owner's agents and effective limit, as a JSON object `{agents, limit}`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_owned_agents(
    client: *const PushClient,
    agents_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(agents_json, "agents_json")?;
        let this = unsafe { handle(client) }?;
        let agents = wait(this.client.owned_agents())?;
        put_json(out, &json::owned_agents(&agents));
        Ok(())
    })
}

/// Lists the signed-in account's devices.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_devices(
    client: *const PushClient,
    devices_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(devices_json, "devices_json")?;
        let this = unsafe { handle(client) }?;
        let devices = wait(this.client.devices())?;
        put_json(out, &json::list(&devices, json::device));
        Ok(())
    })
}

/// Revokes one of the account's devices.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_revoke_device(
    client: *const PushClient,
    device_id: *const c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let this = unsafe { handle(client) }?;
        let device: DeviceId = json::id(unsafe { text(device_id, "device_id") }?, "device_id")?;
        wait(this.client.revoke_device(device))
    })
}

// ----- activity and presence -----

/// Tells the other members of a conversation what the user is doing there: `state` is
/// `typing`, `working`, `waiting` or `idle`; `label` (may be NULL) is a short plain text,
/// ignored with `idle`. Fire and forget: returns once queued, `offline` unless connected.
/// Send it again every 10 to 20 s while it lasts, and `idle` when it ends.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_send_activity(
    client: *const PushClient,
    conversation_id_text: *const c_char,
    state: *const c_char,
    label: *const c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let this = unsafe { handle(client) }?;
        let id = unsafe { conversation_id(conversation_id_text) }?;
        let state = json::activity_state(unsafe { text(state, "state") }?)?;
        let label = if label.is_null() {
            None
        } else {
            Some(unsafe { text(label, "label") }?)
        };
        wait(this.client.send_activity(id, state, label))
    })
}

/// The presence of `count` user ids (1 to 100), one per distinct user in the order asked,
/// as a JSON array. Anyone whose presence the user may not see is `unknown`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_get_presence(
    client: *const PushClient,
    user_ids: *const *const c_char,
    count: usize,
    presences_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(presences_json, "presences_json")?;
        let this = unsafe { handle(client) }?;
        let ids = if count == 0 {
            &[][..]
        } else if user_ids.is_null() {
            return Err(SdkError::Invalid("user_ids is NULL".to_owned()));
        } else {
            unsafe { std::slice::from_raw_parts(user_ids, count) }
        };
        let ids = ids
            .iter()
            .map(|id| unsafe { user_id(*id) })
            .collect::<Result<Vec<_>, _>>()?;
        let presences = wait(this.client.get_presence(&ids))?;
        put_json(out, &json::list(&presences, json::presence));
        Ok(())
    })
}

/// Switches sharing the user's presence on or off; `*sharing` gets the setting now.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_set_presence_sharing(
    client: *const PushClient,
    share: bool,
    sharing: *mut bool,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = buffer(sharing, "sharing")?;
        let this = unsafe { handle(client) }?;
        let now = wait(this.client.set_presence_sharing(share))?;
        unsafe { *out = now };
        Ok(())
    })
}

/// Whether the user shares their presence (on unless switched off), in `*sharing`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_presence_sharing(
    client: *const PushClient,
    sharing: *mut bool,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = buffer(sharing, "sharing")?;
        let this = unsafe { handle(client) }?;
        let now = wait(this.client.presence_sharing())?;
        unsafe { *out = now };
        Ok(())
    })
}
