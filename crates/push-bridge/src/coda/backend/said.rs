//! Coda's events that need nothing of what was before.

use std::collections::VecDeque;
use std::time::Duration;

use serde_json::Value;
use tokio::time::Instant;

use super::{is_urgent, optional_text, text};
use crate::backend::BackendEvent;
use crate::render::shown_line;

/// The same notice is said again after this, with how often it came meanwhile.
const QUIET: Duration = Duration::from_secs(60);
/// Notices of each kind that are remembered: the oldest are forgotten first.
const MAX_TOLD: usize = 64;
/// Characters of a hook's command.
const HOOK: usize = 80;

/// What Coda said already.
#[derive(Default)]
pub(super) struct Said {
    /// The keys of what is so until Coda says otherwise.
    states: VecDeque<String>,
    events: VecDeque<Told>,
}

/// Something that happened, and can happen again and again.
struct Told {
    key: String,
    text: String,
    since: Instant,
    /// How often it came since then.
    more: usize,
}

/// A notice of the engine, in the words of the terminal.
struct Notice {
    /// The same key is the same notice.
    key: String,
    text: String,
    /// It is so from now on. Coda can say it again, and the chat has it once.
    is_state: bool,
}

impl Notice {
    /// Changing numbers do not make it another notice.
    fn event(text: String) -> Self {
        Self {
            key: without_numbers(&text),
            text,
            is_state: false,
        }
    }

    fn state(text: String) -> Self {
        Self {
            is_state: true,
            ..Self::event(text)
        }
    }

    /// Numbers in `name`, such as a model's, are part of it.
    fn of(self, name: &str) -> Self {
        Self {
            key: format!("{name}: {}", self.key),
            ..self
        }
    }
}

impl Said {
    /// What `method` says, when it is for the chat, and the repeats whose minute is over.
    pub(super) fn event(&mut self, method: &str, params: &Value) -> Vec<BackendEvent> {
        let mut events = self.repeats();
        match method {
            "event/assistantTextComplete" => events.push(BackendEvent::TextEnded),
            "event/error" => events.push(BackendEvent::Error(text(params, "message"))),
            "event/agentMessage" => events.push(BackendEvent::AgentMessage {
                cursor: params.get("cursor").and_then(Value::as_u64).unwrap_or(0),
                label: text(params, "label"),
                text: text(params, "text"),
                urgent: is_urgent(params),
            }),
            "event/lifecycle" => {
                tracing::debug!(lifecycle = %text(params, "lifecycle"), "Coda lifecycle");
            }
            "event/limitReached" => {
                events.push(BackendEvent::TextEnded);
                events.extend(self.tell(limit(params)));
            }
            _ => events.extend(notice(method, params).and_then(|notice| self.tell(notice))),
        }
        events
    }

    fn tell(&mut self, notice: Notice) -> Option<BackendEvent> {
        let Notice {
            key,
            text,
            is_state,
        } = notice;
        if text.trim().is_empty() || self.is_told(&key, is_state) {
            return None;
        }
        if is_state {
            remember(&mut self.states, key);
        } else {
            let told = Told {
                key,
                text: text.clone(),
                since: Instant::now(),
                more: 0,
            };
            remember(&mut self.events, told);
        }
        Some(BackendEvent::Note(text))
    }

    /// A repeat is counted.
    fn is_told(&mut self, key: &str, is_state: bool) -> bool {
        if is_state {
            return self.states.iter().any(|told| told == key);
        }
        let told = self.events.iter_mut().find(|told| told.key == key);
        told.map(|told| told.more += 1).is_some()
    }

    /// What came again in the minute that is over. What did not is forgotten.
    fn repeats(&mut self) -> Vec<BackendEvent> {
        let mut repeats = Vec::new();
        self.events.retain_mut(|told| {
            if told.since.elapsed() < QUIET {
                return true;
            }
            let more = std::mem::take(&mut told.more);
            if more > 0 {
                let times = if more == 1 { "time" } else { "times" };
                let text = format!("{} ({more} more {times})", told.text);
                repeats.push(BackendEvent::Note(text));
                told.since = Instant::now();
            }
            more > 0
        });
        repeats
    }
}

fn remember<T>(told: &mut VecDeque<T>, new: T) {
    if told.len() == MAX_TOLD {
        told.pop_front();
    }
    told.push_back(new);
}

/// What a task is called; `None`: nobody gave it a name.
pub(super) fn task_title(params: &Value) -> Option<String> {
    optional_text(params, "title").filter(|title| !title.trim().is_empty())
}

/// `text` with one `#` for each number.
fn without_numbers(text: &str) -> String {
    let mut short = String::with_capacity(text.len());
    for c in text.chars() {
        if !c.is_numeric() {
            short.push(c);
        } else if !short.ends_with('#') {
            short.push('#');
        }
    }
    short
}

fn limit(params: &Value) -> Notice {
    let text = text(params, "message");
    let is_empty = text.trim().is_empty();
    Notice::event(if is_empty {
        "A limit was reached.".to_owned()
    } else {
        text
    })
}

fn notice(method: &str, params: &Value) -> Option<Notice> {
    let hook = || shown_line(&text(params, "hookCommand"), HOOK);
    match method {
        "event/notice" => Some(Notice::state(text(params, "message"))),
        "event/compaction" => compaction(params).map(Notice::event),
        "event/compactionCancelled" => {
            let text = format!("Compaction cancelled by hook: {}", hook());
            Some(Notice::event(text))
        }
        "event/contextWindow" => {
            let notice = context_window(params).map(Notice::state);
            notice.map(|notice| notice.of(&text(params, "model")))
        }
        // The same hook changes every prompt.
        "event/promptRewritten" => {
            let text = format!("Prompt rewritten by hook: {}", hook());
            Some(Notice::state(text))
        }
        // An allowed tool runs, and the chat has it as a step.
        "event/permissionDecided" if text(params, "decision") != "allow" => {
            let tool = text(params, "toolName");
            let text = format!("{tool} (decided by hook) \u{2192} denied");
            Some(Notice::event(text).of(&tool))
        }
        "event/subagentBlocked" => {
            let text = format!("Subagent blocked: {}", text(params, "reason"));
            Some(Notice::event(text))
        }
        _ => None,
    }
}

/// `/compact` answers by itself, so only a compaction that nobody asked for is said.
fn compaction(params: &Value) -> Option<String> {
    let outcome = text(params, "outcome");
    let is_said = matches!(outcome.as_str(), "compacted" | "failed" | "not_compacted");
    (is_said && text(params, "trigger") != "manual").then(|| text(params, "message"))
}

fn context_window(params: &Value) -> Option<String> {
    if text(params, "source") == "fallback" {
        let (window, threshold) = (
            size(params, "contextWindow"),
            size(params, "compactionThreshold"),
        );
        return Some(format!(
            "Context window for {} is unknown; assuming {window} tokens (fallback). \
             Auto-compaction triggers at ~{threshold} tokens. \
             Set compactByModel in settings to override.",
            text(params, "model")
        ));
    }
    let tier = optional_text(params, "requestedTier")?;
    let note = optional_text(params, "tierNote")?.replace('_', " ");
    Some(format!(
        "Context tier {tier} is not in effect ({note}); using the provider window. \
         See /context tier."
    ))
}

/// `900`, `128K`, `1M`.
fn size(params: &Value, name: &str) -> String {
    let count = params.get(name).and_then(Value::as_u64).unwrap_or(0);
    match count {
        1_000_000.. => format!("{}M", count / 1_000_000),
        1_000.. => format!("{}K", count / 1_000),
        _ => count.to_string(),
    }
}

#[cfg(test)]
mod tests;
