//! Files (docs/attachments.md): what the server offers, sending files and saving a received
//! attachment in a folder.

use napi::Env;
use napi::bindgen_prelude::{Buffer, Object};
use napi_derive::napi;
use push_sdk::{MessageId, OutgoingFile};
use push_sdk_ffi::json;
use serde_json::Value;

use crate::client::NativeClient;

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
