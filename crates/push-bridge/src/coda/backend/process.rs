//! The Coda process of a session. A second `initialize` without a session id changes
//! nothing in a running Coda: its conversation stays. So a new session takes a new process,
//! and the owner's model and effort go with it.

use std::ffi::OsString;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use serde_json::json;

use super::{CALL_TIMEOUT, CodaBackend, Session, lock, optional_text, reply};
use crate::backend::{BackendError, BackendEvent, CommandReply, ErrorKind, StartOptions};
use crate::coda::mcp_config::{USER_MCP_DIR_ENV, write_backend_mcp_config};
use crate::coda::own_tools::OwnTools;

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

    /// The environment for a new Coda process: with tools, `CODA_USER_MCP_DIR` once its
    /// `.mcp.json` is written (a failure is logged; Coda then starts without the tools and
    /// takes no contacts' texts until a later start writes it).
    fn spawn_env(&self) -> Vec<(OsString, OsString)> {
        self.tools_written.store(false, Ordering::SeqCst);
        let (dir, user_file, tools) = match (&self.tools, &self.connections) {
            (Some((link, user_file)), _) => (&link.dir, user_file, Some(link)),
            (None, Some(connections)) => (&connections.dir, &connections.user_file, None),
            (None, None) => {
                return Vec::new();
            }
        };
        let servers = self
            .connections
            .as_ref()
            .map(|c| c.servers())
            .unwrap_or_default();
        match write_backend_mcp_config(dir, user_file.as_deref(), tools, &servers) {
            Ok(dir) => {
                self.tools_written.store(tools.is_some(), Ordering::SeqCst);
                vec![(USER_MCP_DIR_ENV.into(), dir.into_os_string())]
            }
            Err(error) => {
                tracing::warn!(
                    event = "coda_mcp_write_failed",
                    kind = ?error.kind(),
                    "cannot write Coda's .mcp.json: Coda starts without the bridge's tools \
                     and takes no texts from contacts"
                );
                if self.connections.is_some() {
                    let _=self.events.send(BackendEvent::Error("Tray connections could not be configured; MCP is disabled for this backend launch. Check the bridge folder permissions.".into()));
                    vec![("CODA_SERVE_DISABLE_MCP".into(), "1".into())]
                } else {
                    Vec::new()
                }
            }
        }
    }

    /// The bridge's tools for the process that starts in `folder` now.
    fn own_tools_in(&self, folder: &Path) -> Option<OwnTools> {
        let (link, _) = self.tools.as_ref()?;
        let is_written = self.tools_written.load(Ordering::SeqCst);
        is_written.then(|| OwnTools::of_process(link, folder))?
    }

    async fn spawn(&self, options: &StartOptions) -> Result<Arc<Session>, BackendError> {
        let folder = &options.folder;
        let env = self.spawn_env();
        *lock(&self.own_tools) = self.own_tools_in(folder);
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
        session.sync_audit_line(&self.recorded).await;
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
