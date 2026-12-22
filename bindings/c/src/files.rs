//! Files (docs/attachments.md): sending files, saving a received attachment in a folder,
//! and what the server offers. Requests are structs, so no function takes more than five
//! parameters.

use std::ffi::c_char;
use std::path::Path;

use push_sdk::SdkError;
use push_sdk_ffi::json;

use crate::{PushClient, PushError, buffer, guard, handle, owned, place, put_json, text, wait};

/// What `push_client_send_files` sends: the conversation's id, the files as JSON
/// `[{"name", "path"?, "data"?}]` (each file has a `path`, read when it is uploaded, or
/// its bytes as base64 `data`) and a caption that may be NULL or empty.
#[repr(C)]
pub struct PushSendFiles {
    pub conversation_id: *const c_char,
    pub files_json: *const c_char,
    pub caption: *const c_char,
}

/// What `push_client_save_attachment` saves: an attachment's message and id, and the folder
/// to save it in.
#[repr(C)]
pub struct PushSaveAttachment {
    pub message_id: *const c_char,
    pub attachment_id: *const c_char,
    pub directory: *const c_char,
}

/// Maximum bytes per file on the current connection; zero if unknown or offline.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_attachment_max_file_bytes(
    client: *const PushClient,
    max_bytes: *mut u64,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = buffer(max_bytes, "max_bytes")?;
        let this = unsafe { handle(client) }?;
        unsafe { *out = this.client.attachment_max_file_bytes().unwrap_or(0) };
        Ok(())
    })
}

/// The bytes of file storage the user has left. `*limited` is false when the server sets
/// no quota (or is unknown): `*remaining` is then zero and means nothing.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_attachment_quota_remaining(
    client: *const PushClient,
    remaining: *mut u64,
    limited: *mut bool,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let (out, flag) = (buffer(remaining, "remaining")?, buffer(limited, "limited")?);
        let this = unsafe { handle(client) }?;
        let left = this.client.attachment_quota_remaining();
        unsafe { *out = left.unwrap_or(0) };
        unsafe { *flag = left.is_some() };
        Ok(())
    })
}

/// Queues a text message with files (see `PushSendFiles`). All are checked first
/// (`invalid`). `*message_json` gets the local echo, as with `push_client_send`; the files
/// are uploaded (with their SHA-256, in resumable chunks above 8 MiB), then the message
/// sent, once connected. Without `"files": true` in the config it fails with
/// `not_available`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_send_files(
    client: *const PushClient,
    request: *const PushSendFiles,
    message_json: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(message_json, "message_json")?;
        let this = unsafe { handle(client) }?;
        let request = unsafe { request.as_ref() }
            .ok_or_else(|| SdkError::Invalid("request is NULL".to_owned()))?;
        let conversation = json::id(
            unsafe { text(request.conversation_id, "conversation_id") }?,
            "conversation_id",
        )?;
        let files: serde_json::Value =
            serde_json::from_str(unsafe { text(request.files_json, "files_json") }?)
                .map_err(|_| SdkError::Invalid("files_json is not JSON".to_owned()))?;
        let caption = if request.caption.is_null() {
            ""
        } else {
            unsafe { text(request.caption, "caption") }?
        };
        let files = json::files(files)?;
        let message = wait(this.client.send_files(conversation, files, caption))?;
        put_json(out, &json::message(&message));
        Ok(())
    })
}

/// Saves an attachment in an existing folder under its cleaned name (a taken name gets a
/// number; nothing is overwritten), checked against its SHA-256 and the response's
/// digest: a mismatch is `integrity_error` and leaves nothing in the folder. `*path` gets
/// the file's path; free it with `push_string_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn push_client_save_attachment(
    client: *const PushClient,
    request: *const PushSaveAttachment,
    path: *mut *mut c_char,
    error: *mut *mut PushError,
) -> i32 {
    guard(error, || {
        let out = place(path, "path")?;
        let this = unsafe { handle(client) }?;
        let request = unsafe { request.as_ref() }
            .ok_or_else(|| SdkError::Invalid("request is NULL".to_owned()))?;
        let message = json::id(
            unsafe { text(request.message_id, "message_id") }?,
            "message_id",
        )?;
        let attachment = json::id(
            unsafe { text(request.attachment_id, "attachment_id") }?,
            "attachment_id",
        )?;
        let directory = unsafe { text(request.directory, "directory") }?;
        let saved = wait(
            this.client
                .save_attachment(message, attachment, Path::new(directory)),
        )?;
        unsafe { *out = owned(saved.to_string_lossy().into_owned()) };
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use std::ffi::CString;
    use std::ptr;
    use std::time::Duration;

    use super::*;
    use crate::tests::{code, memory_store, open, servers, sign_in};
    use crate::{
        PUSH_OK, push_client_connect, push_client_destroy, push_client_open_direct,
        push_client_wait_connected, push_string_free,
    };

    fn call_send(
        client: *mut PushClient,
        conversation: &CString,
        files: &str,
    ) -> (i32, *mut c_char, *mut PushError) {
        let files = CString::new(files).unwrap();
        let request = PushSendFiles {
            conversation_id: conversation.as_ptr(),
            files_json: files.as_ptr(),
            caption: c"see".as_ptr(),
        };
        let (mut message, mut error) = (ptr::null_mut(), ptr::null_mut());
        let status = unsafe { push_client_send_files(client, &request, &mut message, &mut error) };
        (status, message, error)
    }

    fn string_at(place: *mut c_char) -> String {
        let value = unsafe { std::ffi::CStr::from_ptr(place) }
            .to_string_lossy()
            .into_owned();
        unsafe { push_string_free(place) };
        value
    }

    #[test]
    fn files_are_sent_saved_and_limited_through_structs() {
        let servers = servers();
        let client = open(&servers, memory_store());
        sign_in(client);
        let mut error = ptr::null_mut();
        assert_eq!(unsafe { push_client_connect(client, &mut error) }, PUSH_OK);
        assert_eq!(
            unsafe { push_client_wait_connected(client, 10_000, &mut error) },
            PUSH_OK
        );
        let (mut limit, mut remaining, mut limited) = (7u64, 7u64, true);
        let status =
            unsafe { push_client_attachment_max_file_bytes(client, &mut limit, &mut error) };
        assert_eq!((status, limit), (PUSH_OK, 25 * 1024 * 1024));
        let status = unsafe {
            push_client_attachment_quota_remaining(client, &mut remaining, &mut limited, &mut error)
        };
        assert_eq!((status, remaining, limited), (PUSH_OK, 0, false));

        let mut opened = ptr::null_mut();
        let peer = c"0199e1c2-0000-7000-8000-000000000001";
        let status =
            unsafe { push_client_open_direct(client, peer.as_ptr(), &mut opened, &mut error) };
        assert_eq!(status, PUSH_OK);
        let conversation: serde_json::Value = serde_json::from_str(&string_at(opened)).unwrap();
        let conversation = CString::new(conversation["id"].as_str().unwrap()).unwrap();

        // Bad input is refused before anything is queued, and leaves its place NULL.
        for bad in ["[{", "[]", r#"[{"name":"a"}]"#] {
            let (status, message, failure) = call_send(client, &conversation, bad);
            assert_ne!(status, PUSH_OK, "{bad}");
            assert!(message.is_null());
            assert_eq!(code(failure), "invalid");
        }
        let (mut message, mut failure) = (ptr::null_mut(), ptr::null_mut());
        let status =
            unsafe { push_client_send_files(client, ptr::null(), &mut message, &mut failure) };
        assert_ne!(status, PUSH_OK);
        assert_eq!(code(failure), "invalid");

        let (status, message, _) = call_send(
            client,
            &conversation,
            r#"[{"name":"../notes.txt","data":"aGVsbG8="}]"#,
        );
        assert_eq!(status, PUSH_OK);
        let echo: serde_json::Value = serde_json::from_str(&string_at(message)).unwrap();
        assert_eq!(echo["body"], "see");
        let files = &servers.gateway.attachments.files.files;
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while files.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            assert!(std::time::Instant::now() < deadline, "the file is uploaded");
            std::thread::sleep(Duration::from_millis(20));
        }

        // Saved from the message the server delivers back.
        let (message_id, attachment_id) = loop {
            let mut listed = ptr::null_mut();
            let status = unsafe {
                crate::push_client_messages(
                    client,
                    conversation.as_ptr(),
                    ptr::null(),
                    10,
                    &mut listed,
                    &mut error,
                )
            };
            assert_eq!(status, PUSH_OK);
            let listed: serde_json::Value = serde_json::from_str(&string_at(listed)).unwrap();
            let found = listed.as_array().unwrap().iter().find_map(|message| {
                let attachment = message["attachments"].get(0)?;
                Some((
                    message["messageId"].as_str()?.to_owned(),
                    attachment["id"].as_str()?.to_owned(),
                ))
            });
            if let Some(found) = found {
                break found;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the attachment arrives"
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        let directory = std::env::temp_dir().join(format!("push-sdk-c-{}", std::process::id()));
        std::fs::create_dir(&directory).unwrap();
        let (message_id, attachment_id) = (
            CString::new(message_id).unwrap(),
            CString::new(attachment_id).unwrap(),
        );
        let directory_text = CString::new(directory.to_str().unwrap()).unwrap();
        let save = PushSaveAttachment {
            message_id: message_id.as_ptr(),
            attachment_id: attachment_id.as_ptr(),
            directory: directory_text.as_ptr(),
        };
        let mut path = ptr::null_mut();
        let status = unsafe { push_client_save_attachment(client, &save, &mut path, &mut error) };
        assert_eq!(status, PUSH_OK);
        let saved = std::path::PathBuf::from(string_at(path));
        assert_eq!(saved.file_name().unwrap(), "notes.txt.bin");
        assert_eq!(std::fs::read(&saved).unwrap(), b"hello");
        let status =
            unsafe { push_client_save_attachment(client, ptr::null(), &mut path, &mut error) };
        assert_ne!(status, PUSH_OK);
        assert!(path.is_null());
        assert_eq!(code(error), "invalid");
        std::fs::remove_dir_all(&directory).unwrap();
        unsafe { push_client_destroy(client) };
    }
}
