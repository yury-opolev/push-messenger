use super::Handle;
use push_mcp_connections::runtime::diagnostics::{Attempt, Details, Outcome, Record, Stage};
use tracing::field::{Field, Visit};
use tracing_subscriber::registry::LookupSpan;

pub(super) struct VerboseLayer {
    pub(super) handle: Handle,
}

impl<S> tracing_subscriber::Layer<S> for VerboseLayer
where
    S: tracing::Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    fn on_new_span(
        &self,
        attributes: &tracing::span::Attributes<'_>,
        id: &tracing::span::Id,
        context: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let metadata = attributes.metadata();
        if metadata.name() != "connection_attempt" || !metadata.target().starts_with("push_") {
            return;
        }
        let mut fields = IdentityFields::default();
        attributes.record(&mut fields);
        if let Some(identity) = fields.finish()
            && let Some(span) = context.span(id)
        {
            span.extensions_mut().insert(identity);
        }
    }

    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        context: tracing_subscriber::layer::Context<'_, S>,
    ) {
        if !event.metadata().target().starts_with("push_") {
            return;
        }
        let mut fields = EventFields::default();
        event.record(&mut fields);
        let Some(scope) = context.event_scope(event) else {
            return;
        };
        let identity = scope
            .from_root()
            .filter_map(|span| span.extensions().get::<Attempt>().cloned())
            .last();
        if let Some(record) = fields.finish(identity)
            && self.handle.record(&record).is_err()
        {
            eprintln!("push-agent-tray: cannot write private diagnostics");
        }
    }
}

#[derive(Default)]
struct IdentityFields {
    connection: Option<String>,
    epoch: Option<u64>,
    attempt: Option<String>,
}

impl IdentityFields {
    fn finish(self) -> Option<Attempt> {
        let identity = serde_json::from_value::<Attempt>(serde_json::json!({
            "connection": self.connection?,
            "epoch": self.epoch?,
            "attempt": self.attempt?,
        }))
        .ok()?;
        identity.valid().then_some(identity)
    }
}

impl Visit for IdentityFields {
    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "connection" if value.len() == 64 => self.connection = Some(value.to_owned()),
            "attempt" if value.len() <= 45 => self.attempt = Some(value.to_owned()),
            _ => {}
        }
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        if field.name() == "epoch" {
            self.epoch = Some(value);
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "attempt" {
            self.record_str(field, &format!("{value:?}"));
        }
    }
}

#[derive(Default)]
struct EventFields {
    recognized: bool,
    stage: Option<Stage>,
    outcome: Option<Outcome>,
    detail: Option<Details>,
}

impl Visit for EventFields {
    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "event" => self.recognized = value == "tray_diagnostic",
            "stage" if value.len() <= 32 => {
                self.stage = serde_json::from_value(value.into()).ok();
            }
            "outcome" if value.len() <= 16 => {
                self.outcome = serde_json::from_value(value.into()).ok();
            }
            "detail" if value.len() <= 4096 => {
                self.detail = serde_json::from_str::<Details>(value)
                    .ok()
                    .filter(Details::valid);
            }
            _ => {}
        }
    }

    fn record_debug(&mut self, _: &Field, _: &dyn std::fmt::Debug) {}
}

impl EventFields {
    fn finish(self, identity: Option<Attempt>) -> Option<Record> {
        if !self.recognized {
            return None;
        }
        Some(Record {
            timestamp: push_mcp_connections::runtime::now(),
            identity: identity?,
            stage: self.stage?,
            outcome: self.outcome?,
            detail: self.detail?,
        })
    }
}

#[cfg(test)]
mod tests;
