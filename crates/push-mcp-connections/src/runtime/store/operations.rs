use super::super::diagnostics::{self, Details, Outcome, Stage};
use super::*;

pub(in crate::runtime) fn store_result<T>(
    stage: Stage,
    result: Result<T, String>,
) -> Result<T, String> {
    let detail = result
        .as_ref()
        .err()
        .map(|error| Details::storage(error))
        .unwrap_or_default();
    diagnostics::emit(
        stage,
        if result.is_ok() {
            Outcome::Ok
        } else {
            Outcome::Failed
        },
        detail,
    );
    result
}

async fn native_io<T: Send + 'static>(
    operation: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let span = tracing::Span::current();
    let dispatch = tracing::dispatcher::get_default(Clone::clone);
    tokio::task::spawn_blocking(move || {
        tracing::dispatcher::with_default(&dispatch, || span.in_scope(operation))
    })
    .await
    .map_err(|_| "OS secure store unavailable")?
}

trait EnvelopeFactory: Send + Sync {
    type Keys: envelope::Keys + 'static;
    type Factory: FnOnce() -> Result<envelope::Envelope<Self::Keys>, String> + Send + 'static;
    fn factory(&self) -> Self::Factory;
}

impl EnvelopeFactory for SecureStore {
    type Keys = PlatformKeys;
    type Factory = fn() -> Result<envelope::Envelope<PlatformKeys>, String>;

    fn factory(&self) -> Self::Factory {
        native
    }
}

#[async_trait::async_trait]
impl<S: EnvelopeFactory> TokenStore for S {
    async fn cleanup(&self) -> Result<(), String> {
        let factory = self.factory();
        store_result(
            Stage::Cleanup,
            native_io(move || factory()?.cleanup()).await,
        )
    }
    async fn get(&self, key: &str) -> Result<Option<String>, String> {
        let key = key.to_owned();
        let factory = self.factory();
        native_io(move || factory()?.get(&key)).await
    }
    async fn set(&self, key: &str, value: &str) -> Result<(), String> {
        let key = key.to_owned();
        let value = Zeroizing::new(value.to_owned());
        let factory = self.factory();
        native_io(move || factory()?.set(&key, &value)).await
    }
    async fn clear(&self, key: &str) -> Result<(), String> {
        let key = key.to_owned();
        let factory = self.factory();
        store_result(
            Stage::Cleanup,
            native_io(move || factory()?.clear(&key)).await,
        )
    }
}

#[cfg(test)]
mod tests;
