//! Promises settled from SDK threads, and how a [`NativeClient`] runs its calls.

use std::future::Future;
use std::sync::{Arc, Mutex};

use napi::bindgen_prelude::{Object, ToNapiValue};
use napi::{Env, JsDeferred, Status};
use push_sdk::{Client, Events, SdkError};
use push_sdk_ffi::json;

use crate::client::NativeClient;
use crate::pending::Tracked;

type Resolver<T> = Box<dyn FnOnce(Env) -> napi::Result<T> + Send>;

/// A promise to settle from any thread. If it is dropped unsettled — the client closed
/// while the call ran, so its task was dropped — it rejects with `closed`: a promise never
/// stays pending, which would also keep Node's event loop alive.
pub struct Settle<T: ToNapiValue + Send + 'static> {
    deferred: Option<JsDeferred<T, Resolver<T>>>,
}

/// The rejection for `error`: an `Error` whose message is the error's JSON.
pub fn failure(error: &SdkError) -> napi::Error {
    napi::Error::new(Status::GenericFailure, json::error(error).to_string())
}

impl<T: ToNapiValue + Send + 'static> Settle<T> {
    pub fn new(env: &Env) -> napi::Result<(Self, Object<'_>)> {
        let (deferred, promise) = env.create_deferred()?;
        Ok((
            Self {
                deferred: Some(deferred),
            },
            promise,
        ))
    }

    pub fn finish(mut self, result: Result<T, SdkError>) {
        if let Some(deferred) = self.deferred.take() {
            match result {
                Ok(value) => deferred.resolve(Box::new(move |_| Ok(value))),
                Err(error) => deferred.reject(failure(&error)),
            }
        }
    }
}

impl<T: ToNapiValue + Send + 'static> Drop for Settle<T> {
    fn drop(&mut self) {
        if let Some(deferred) = self.deferred.take() {
            deferred.reject(failure(&SdkError::Closed));
        }
    }
}

impl NativeClient {
    pub fn new((client, events): (Client, Events)) -> Self {
        Self {
            client: Mutex::new(Some(client)),
            events: Mutex::new(Some(events)),
            pending: Arc::default(),
        }
    }

    pub(crate) fn client(&self) -> napi::Result<Client> {
        self.client
            .lock()
            .ok()
            .and_then(|client| client.clone())
            .ok_or_else(|| failure(&SdkError::Closed))
    }

    /// Runs `work` on the client's runtime; its result settles the promise.
    pub(crate) fn promise<'env, T, F>(
        &self,
        env: &'env Env,
        work: impl FnOnce(Client) -> F,
    ) -> napi::Result<Object<'env>>
    where
        T: ToNapiValue + Send + 'static,
        F: Future<Output = Result<T, SdkError>> + Send + 'static,
    {
        let client = self.client()?;
        let registration = self
            .pending
            .register()
            .ok_or_else(|| failure(&SdkError::Closed))?;
        let id = registration.id();
        let (settle, promise) = Settle::new(env)?;
        let future = work(client.clone());
        // A task dropped unfinished (aborted by `close`, or never started) drops `settle`,
        // which rejects with `closed`.
        let task = Tracked::new(async move { settle.finish(future.await) }, registration);
        if let Ok(handle) = client.spawn(task) {
            self.pending.started(id, handle);
        }
        Ok(promise)
    }

    /// A call answered at once.
    pub(crate) fn now<T>(
        &self,
        work: impl FnOnce(&Client) -> Result<T, SdkError>,
    ) -> napi::Result<T> {
        work(&self.client()?).map_err(|error| failure(&error))
    }
}
