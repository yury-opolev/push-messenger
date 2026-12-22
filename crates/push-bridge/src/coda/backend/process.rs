//! The Coda process of a session. A second `initialize` without a session id changes
//! nothing in a running Coda: its conversation stays. So a new session takes a new process,
//! and the owner's model and effort go with it.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use serde_json::json;

use super::{CALL_TIMEOUT, CodaBackend, Session, lock, optional_text, reply};
use crate::backend::{BackendError, BackendEvent, CommandReply, ErrorKind, StartOptions};

/// What the owner chose for the running process (`/model`, `/effort`).
#[derive(Clone, Default)]
pub(super) struct Choice {
    model: Option<String>,
    effort: Option<String>,
}

impl CodaBackend {
    /// The process for `options`: the running one in its folder, but for a new session only
    /// if it has opened none yet.
    pub(super) async fn process_for(
        &self,
        options: &StartOptions,
    ) -> Result<Arc<Session>, BackendError> {
        let current = lock(&self.active).clone();
        let same_folder = current.filter(|session| session.folder == options.folder);
        if let Some(session) = &same_folder
            && session.is_running()
            && (options.session.is_some() || !session.is_opened.load(Ordering::SeqCst))
        {
            return Ok(Arc::clone(session));
        }
        let choice = same_folder.map(|session| lock(&session.choice).clone());
        let old = lock(&self.active).take();
        if let Some(old) = old {
            old.retire().await;
        }
        let session = self.spawn(options).await?;
        *lock(&session.choice) = choice.unwrap_or_default();
        *lock(&self.active) = Some(Arc::clone(&session));
        Ok(session)
    }

    async fn spawn(&self, options: &StartOptions) -> Result<Arc<Session>, BackendError> {
        let folder = &options.folder;
        let env = self.spawn_env(folder);
        let mode = options.permission_mode;
        let spawned = self
            .launcher
            .spawn(folder, mode, &env)
            .await
            .map_err(|error| BackendError {
                method: "spawn".to_owned(),
                code: "spawn".to_owned(),
                message: format!("cannot start Coda: {error}"),
                kind: ErrorKind::NotRunning,
            })?;
        let events = self.events.clone();
        Ok(Session::launch(spawned, folder.to_owned(), mode, events))
    }

    /// `session` opened its session. A new process gets the owner's choice again: the model
    /// first, because it brings an effort of its own.
    pub(super) async fn opened(&self, session: &Session) {
        if session.is_opened.swap(true, Ordering::SeqCst) {
            return;
        }
        let choice = std::mem::take(&mut *lock(&session.choice));
        if let Some(model) = choice.model {
            self.say_if_lost(Self::set_model(session, model.clone()).await, &model);
        }
        if let Some(effort) = choice.effort {
            self.say_if_lost(Self::set_effort(session, effort.clone()).await, &effort);
        }
    }

    fn say_if_lost(&self, result: Result<CommandReply, BackendError>, chosen: &str) {
        if let Err(error) = result {
            tracing::warn!(event = "coda_choice_lost", code = error.code.as_str());
            let _ = self.events.send(BackendEvent::Error(format!(
                "\"{chosen}\" could not be set again in the new session: {error}"
            )));
        }
    }

    /// `/model <id>`; a later process of the folder gets it too.
    pub(super) async fn set_model(
        session: &Session,
        model: String,
    ) -> Result<CommandReply, BackendError> {
        let params = json!({ "model": model });
        let result = Self::simple(session, "session/setModel", params, Some(CALL_TIMEOUT)).await?;
        let shown = optional_text(&result, "model").unwrap_or_else(|| model.clone());
        lock(&session.choice).model = Some(model);
        Ok(reply(format!("Model: {shown}.")))
    }

    /// `/effort <level>`; a later process of the folder gets it too.
    pub(super) async fn set_effort(
        session: &Session,
        effort: String,
    ) -> Result<CommandReply, BackendError> {
        let params = json!({ "effort": effort });
        let result = Self::simple(session, "session/setEffort", params, Some(CALL_TIMEOUT)).await?;
        let shown = optional_text(&result, "applied").unwrap_or_else(|| effort.clone());
        lock(&session.choice).effort = Some(effort);
        Ok(reply(format!("Effort: {shown}.")))
    }
}

#[cfg(test)]
mod tests;
