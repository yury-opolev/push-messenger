//! The services on the `Directory` listener: everything auth-svc asks.

use std::sync::Arc;

use push_domain::{Clock, Messaging, Notifier, Store};
use push_proto::internal::v1::agent_owners_server::AgentOwnersServer;
use push_proto::internal::v1::calls_server::CallsServer;
use push_proto::internal::v1::contact_pauses_server::ContactPausesServer;
use push_proto::internal::v1::directory_server::DirectoryServer;
use push_proto::internal::v1::push_subscriptions_server::PushSubscriptionsServer;
use push_proto::internal::v1::templates_server::TemplatesServer;
use tonic::service::{Interceptor, Routes};

use crate::calls::{CallHistory, CallHistoryApi};
use crate::contact_requests::ContactPausesApi;
use crate::grpc::DirectoryApi;
use crate::owners::AgentOwnersApi;
use crate::push_rpc::PushSubscriptionsApi;
use crate::templates::TemplatesApi;

/// What auth-svc asks message-svc.
pub(crate) struct DirectoryApis<S, C, N> {
    directory: DirectoryApi<S, C, N>,
    templates: TemplatesApi<S, C, N>,
    owners: AgentOwnersApi<S, C, N>,
    calls: CallHistoryApi<S, C, N>,
    push: PushSubscriptionsApi<S, C>,
    pauses: ContactPausesApi<S, C, N>,
}

impl<S, C, N> DirectoryApis<S, C, N>
where
    S: Store + 'static,
    C: Clock + 'static,
    N: Notifier + 'static,
{
    pub fn new(
        messaging: &Arc<Messaging<S, C, N>>,
        history: &Arc<CallHistory<S, C, N>>,
        owners: AgentOwnersApi<S, C, N>,
        push: PushSubscriptionsApi<S, C>,
    ) -> Self {
        Self {
            directory: DirectoryApi::new(Arc::clone(messaging)),
            templates: TemplatesApi::new(Arc::clone(messaging)),
            owners,
            calls: CallHistoryApi::new(Arc::clone(history)),
            push,
            pauses: ContactPausesApi::new(Arc::clone(messaging)),
        }
    }

    /// Every service behind `guard`, auth-svc's internal token.
    pub fn routes(self, guard: impl Interceptor + Clone + Send + Sync + 'static) -> Routes {
        Routes::new(DirectoryServer::with_interceptor(
            self.directory,
            guard.clone(),
        ))
        .add_service(TemplatesServer::with_interceptor(
            self.templates,
            guard.clone(),
        ))
        .add_service(AgentOwnersServer::with_interceptor(
            self.owners,
            guard.clone(),
        ))
        .add_service(CallsServer::with_interceptor(self.calls, guard.clone()))
        .add_service(PushSubscriptionsServer::with_interceptor(
            self.push,
            guard.clone(),
        ))
        .add_service(ContactPausesServer::with_interceptor(self.pauses, guard))
    }
}
