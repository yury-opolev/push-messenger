//! What goes both ways in a session: its requests to the owner, and the owner's prompts.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::{
    CALL_TIMEOUT, METHOD_NOT_FOUND, REQUEST_DECLINED, Session, flag, is_refusal, lock,
    optional_text, text,
};
use crate::backend::{
    Answer, BackendError, BackendEvent, BackendRequest, ErrorKind, RequestKind, Responder,
    SteerOutcome,
};

/// Which answer a request from Coda takes.
#[derive(Clone, Copy)]
pub(super) enum Expect {
    Permission,
    Question,
    Plan,
}

/// The reply to send for `answer`; `None` declines.
pub(super) fn reply_for(expect: Expect, answer: Answer) -> Option<Value> {
    match (expect, answer) {
        (Expect::Permission, Answer::Permission(allow)) => Some(json!({ "allow": allow })),
        (Expect::Question, Answer::Question(answer)) if !answer.trim().is_empty() => {
            Some(json!({ "answer": answer }))
        }
        (Expect::Plan, Answer::Plan(approve)) => Some(json!({ "approve": approve })),
        _ => None,
    }
}

/// What the request `method` asks, and which answer it takes; `None` for another method.
pub(super) fn asked(method: &str, params: &Value) -> Option<(Expect, RequestKind)> {
    Some(match method {
        "request/permission" => (
            Expect::Permission,
            RequestKind::Permission {
                tool: text(params, "toolName"),
                preview: text(params, "inputPreview"),
            },
        ),
        "request/question" => (
            Expect::Question,
            RequestKind::Question {
                question: text(params, "question"),
                options: params
                    .get("options")
                    .and_then(Value::as_array)
                    .map(|options| {
                        options
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default(),
                multi_select: flag(params, "multiSelect"),
                allow_free_text: flag(params, "allowFreeText"),
            },
        ),
        "request/planApproval" => (
            Expect::Plan,
            RequestKind::Plan {
                plan: text(params, "plan"),
            },
        ),
        _ => return None,
    })
}

impl Session {
    pub(super) fn on_request(self: &Arc<Self>, id: Value, method: &str, params: &Value) {
        let Some((expect, kind)) = asked(method, params) else {
            self.peer
                .respond_error(id, METHOD_NOT_FOUND, "method not found");
            return;
        };
        let key = self.next_request.fetch_add(1, Ordering::Relaxed);
        let (decline, declined) = oneshot::channel();
        lock(&self.requests).insert(key, decline);
        let (responder, answer) = Responder::new();
        let _ = self
            .events
            .send(BackendEvent::Request(BackendRequest { kind, responder }));
        let session = Arc::clone(self);
        tokio::spawn(async move {
            let answer = tokio::select! {
                answer = answer => answer.ok(),
                _ = declined => None,
                () = session.peer.closed() => return,
            };
            lock(&session.requests).remove(&key);
            match answer.and_then(|answer| reply_for(expect, answer)) {
                Some(reply) => session.peer.respond(id, reply),
                None => session.peer.respond_error(id, REQUEST_DECLINED, "declined"),
            }
        });
    }

    /// Declines every open request from Coda.
    pub(super) fn decline_open_requests(&self) {
        for (_, decline) in lock(&self.requests).drain() {
            let _ = decline.send(());
        }
    }

    /// Runs one `session/prompt` with `params`; resolves when its turn ends.
    pub(super) async fn prompt(&self, params: Value) -> Result<(), BackendError> {
        const METHOD: &str = "session/prompt";
        lock(&self.tracker).prompt_pending = true;
        let result = self.call(METHOD, params, None).await;
        lock(&self.tracker).prompt_pending = false;
        let result = result?;
        if is_refusal(&result)
            && !flag(&result, "interrupted")
            && let Some(error) = optional_text(&result, "error")
        {
            return Err(BackendError {
                method: METHOD.to_owned(),
                code: "turn".to_owned(),
                message: error,
                kind: ErrorKind::Other,
            });
        }
        Ok(())
    }

    /// One `session/steer` with `params`.
    pub(super) async fn steer(&self, params: Value) -> Result<SteerOutcome, BackendError> {
        const METHOD: &str = "session/steer";
        let result = self.call(METHOD, params, Some(CALL_TIMEOUT)).await?;
        if flag(&result, "ok") {
            return Ok(SteerOutcome::Accepted);
        }
        Ok(match optional_text(&result, "rejectedReason").as_deref() {
            Some("noActiveTurn") => SteerOutcome::NoActiveTurn,
            Some("turnEnding") => SteerOutcome::TurnEnding,
            Some(reason) => SteerOutcome::Rejected(reason.to_owned()),
            None => SteerOutcome::Rejected("rejected".to_owned()),
        })
    }
}

/// What the tests of [`super`] use of this.
#[cfg(test)]
pub(super) mod tests {
    pub use crate::backend::{Answer, BackendRequest};
}
