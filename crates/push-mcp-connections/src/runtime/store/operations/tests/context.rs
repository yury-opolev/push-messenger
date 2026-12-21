use crate::runtime::tests::diagnostic_events::Events;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::thread::ThreadId;
use tracing::Subscriber;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id};
use tracing_core::span::Current;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Identity {
    pub connection: String,
    pub epoch: u64,
    pub attempt: String,
}

impl Visit for Identity {
    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "connection" => self.connection = value.to_owned(),
            "attempt" => self.attempt = value.to_owned(),
            _ => {}
        }
    }
    fn record_u64(&mut self, field: &Field, value: u64) {
        if field.name() == "epoch" {
            self.epoch = value;
        }
    }
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "attempt" {
            self.attempt = format!("{value:?}");
        }
    }
}

struct Span {
    metadata: &'static tracing::Metadata<'static>,
    identity: Identity,
}

#[derive(Clone, Default)]
pub(super) struct Context {
    pub events: Events,
    spans: Arc<Mutex<HashMap<u64, Span>>>,
    entered: Arc<Mutex<HashMap<ThreadId, Vec<Id>>>>,
    pub identities: Arc<Mutex<Vec<Identity>>>,
}

impl Subscriber for Context {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        self.events.enabled(metadata)
    }
    fn new_span(&self, attributes: &Attributes<'_>) -> Id {
        let id = self.events.new_span(attributes);
        let mut identity = Identity::default();
        attributes.record(&mut identity);
        self.spans.lock().unwrap().insert(
            id.into_u64(),
            Span {
                metadata: attributes.metadata(),
                identity,
            },
        );
        id
    }
    fn record(&self, id: &Id, values: &tracing::span::Record<'_>) {
        self.events.record(id, values);
    }
    fn record_follows_from(&self, id: &Id, follows: &Id) {
        self.events.record_follows_from(id, follows);
    }
    fn event(&self, event: &tracing::Event<'_>) {
        self.events.event(event);
        if let Some(id) = self
            .entered
            .lock()
            .unwrap()
            .get(&std::thread::current().id())
            .and_then(|stack| stack.last())
            && let Some(span) = self.spans.lock().unwrap().get(&id.into_u64())
        {
            self.identities.lock().unwrap().push(span.identity.clone());
        }
    }
    fn enter(&self, id: &Id) {
        self.entered
            .lock()
            .unwrap()
            .entry(std::thread::current().id())
            .or_default()
            .push(id.clone());
    }
    fn exit(&self, _: &Id) {
        self.entered
            .lock()
            .unwrap()
            .get_mut(&std::thread::current().id())
            .unwrap()
            .pop();
    }
    fn current_span(&self) -> Current {
        let entered = self.entered.lock().unwrap();
        let Some(id) = entered
            .get(&std::thread::current().id())
            .and_then(|stack| stack.last())
        else {
            return Current::none();
        };
        let spans = self.spans.lock().unwrap();
        let span = spans.get(&id.into_u64()).unwrap();
        Current::new(id.clone(), span.metadata)
    }
}
