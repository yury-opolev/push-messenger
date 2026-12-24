//! Emoji reactions (docs/reactions.md).

use napi::Env;
use napi::bindgen_prelude::Object;
use napi_derive::napi;
use push_sdk_ffi::json;

use crate::client::NativeClient;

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
