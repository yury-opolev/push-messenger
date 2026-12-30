//! A contact's text for Coda: a prompt, or a steer while a turn runs.

use std::time::Duration;

use serde_json::{Value, json};

use super::{CodaBackend, Session, lock, refused};
use crate::backend::{BackendError, ErrorKind, SteerOutcome, Taken};

/// How often a contact's text is tried as a prompt, then a steer, while Coda is busy.
const CONTACT_ATTEMPTS: usize = 3;
/// How long a contact's text waits for a turn that is ending.
const TURN_ENDING_WAIT: Duration = Duration::from_millis(500);

impl CodaBackend {
    /// The framed `text` as a prompt; while a turn runs, as a steer.
    pub(super) async fn contact_text(
        &self,
        text: String,
        taken: Taken,
    ) -> Result<(), BackendError> {
        let mut taken = Some(taken);
        let framed = json!({ "text": text });
        let session = self.session("session/prompt")?;
        for _ in 0..CONTACT_ATTEMPTS {
            // The next process is another conversation, maybe one without approvals.
            if !session.is_running() {
                return Err(gone());
            }
            let current = self.session("session/prompt")?;
            let prompt = current.prompt_until_taken(framed.clone(), &mut taken);
            match prompt.await {
                Err(error) if error.kind == ErrorKind::Busy => {}
                other => return other,
            }
            match self.steer_params(framed.clone()).await? {
                SteerOutcome::Accepted => return Ok(()),
                SteerOutcome::NoActiveTurn => {}
                SteerOutcome::TurnEnding => tokio::time::sleep(TURN_ENDING_WAIT).await,
                SteerOutcome::Rejected(reason) => return Err(refused("session/steer", reason)),
            }
        }
        Err(BackendError {
            method: "session/prompt".to_owned(),
            code: "busy".to_owned(),
            message: "Coda stayed busy".to_owned(),
            kind: ErrorKind::Busy,
        })
    }
}

impl Session {
    /// One `session/prompt` with `params`, answered when its turn ends. `taken` goes once a
    /// turn starts meanwhile: a prompt that Coda refuses as busy is refused at once.
    pub(super) async fn prompt_until_taken(
        &self,
        params: Value,
        taken: &mut Option<Taken>,
    ) -> Result<(), BackendError> {
        let mut turns = lock(&self.tracker).turns.subscribe();
        let prompt = self.prompt(params);
        tokio::pin!(prompt);
        tokio::select! {
            biased;
            result = &mut prompt => return result,
            _ = turns.changed() => drop(taken.take()),
        }
        prompt.await
    }
}

fn gone() -> BackendError {
    BackendError {
        method: "session/prompt".to_owned(),
        code: "exited".to_owned(),
        message: "Coda was started again meanwhile".to_owned(),
        kind: ErrorKind::NotRunning,
    }
}

#[cfg(test)]
mod tests;
