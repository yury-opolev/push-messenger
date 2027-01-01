//! The `PushSubscriptions` service: auth-svc's calls about the web push subscription of a
//! signed-in device. The device id comes from the access token that auth-svc checked.
//!
//! Without [`WebPushSettings`] every call is `UNIMPLEMENTED`, which is also the answer of a
//! message-svc that does not have the service. Refusals name the wrong field and never repeat
//! its value, and nothing here logs an address or a key.

use push_domain::{
    Clock, DeviceId, PushKind, PushKinds, PushSubscription, PushSubscriptionStore, PushTarget,
    SessionKinds, UserId,
};
use push_proto::internal::v1::{
    DeletePushSubscriptionReply, PushDevice, PushSubscriptionState, PushSwitches,
    PutPushSubscriptionReply, PutPushSubscriptionRequest, push_subscriptions_server,
};
use tonic::{Request, Response, Status};

use crate::convert::{domain_error, invalid, parse_id};
use crate::web_push::encrypt::{InvalidKeys, SubscriberKeys, seal};
use crate::web_push::endpoint::{Endpoint, Services};
use crate::web_push::who::new_who_key;

/// What web push needs to take subscriptions; without it the feature is off.
#[derive(Debug, Clone)]
pub struct WebPushSettings {
    /// The public key of the server's VAPID identity, in base64url: `Vapid::public_key`.
    pub public_key: String,
    /// The push services that are switched on.
    pub services: Services,
}

/// The `PushSubscriptions` service, guarded by auth-svc's internal token as `Directory` is.
pub struct PushSubscriptionsApi<S, C> {
    store: S,
    clock: C,
    settings: Option<WebPushSettings>,
}

impl<S, C> PushSubscriptionsApi<S, C> {
    /// The service over `store`; `None` keeps the feature off.
    pub fn new(store: S, clock: C, settings: Option<WebPushSettings>) -> Self {
        Self {
            store,
            clock,
            settings,
        }
    }

    fn settings(&self) -> Result<&WebPushSettings, Status> {
        self.settings
            .as_ref()
            .ok_or_else(|| Status::unimplemented("web push is off"))
    }
}

/// The device a call is about, with its user.
fn device_of(device: Option<PushDevice>) -> Result<(DeviceId, UserId), Status> {
    let device = device.ok_or_else(|| invalid("device is required"))?;
    Ok((
        parse_id(&device.device_id, "device_id", DeviceId)?,
        parse_id(&device.user_id, "user_id", UserId)?,
    ))
}

/// The address and the keys, once a message can be sent with them. The address is kept in its
/// normal form: many spellings lead to one browser, and one browser belongs to one device.
fn checked_target(
    request: &PutPushSubscriptionRequest,
    services: &Services,
) -> Result<PushTarget, Status> {
    let endpoint = Endpoint::parse(&request.endpoint, services)
        .map_err(|refused| invalid(format!("endpoint: {refused}")))?;
    let keys =
        SubscriberKeys::new(&request.p256dh, &request.auth).map_err(|error| match error {
            InvalidKeys::PublicKey => invalid(format!("p256dh: {error}")),
            InvalidKeys::AuthSecret => invalid(format!("auth: {error}")),
        })?;
    // Only using the key shows whether it is a point on the curve.
    seal(&[], &keys).map_err(|_| invalid("p256dh: the public key is not on the curve"))?;
    Ok(PushTarget {
        endpoint: endpoint.as_str().to_owned(),
        p256dh: request.p256dh.clone(),
        auth: request.auth.clone(),
    })
}

fn kinds_of(switches: PushSwitches) -> PushKinds {
    PushKinds {
        calls: switches.calls,
        missed_calls: switches.missed_calls,
        messages: switches.messages,
        sessions: SessionKinds::chosen(
            switches.session_questions,
            switches.session_finished,
            switches.session_messages,
        ),
    }
}

/// What counts now, also where nobody chose.
fn switches_of(kinds: PushKinds) -> PushSwitches {
    PushSwitches {
        calls: kinds.calls,
        missed_calls: kinds.missed_calls,
        messages: kinds.messages,
        session_questions: Some(kinds.include(PushKind::SessionQuestion)),
        session_finished: Some(kinds.include(PushKind::SessionFinished)),
        session_messages: Some(kinds.include(PushKind::SessionMessage)),
    }
}

#[tonic::async_trait]
impl<S, C> push_subscriptions_server::PushSubscriptions for PushSubscriptionsApi<S, C>
where
    S: PushSubscriptionStore + 'static,
    C: Clock + 'static,
{
    async fn get(
        &self,
        request: Request<PushDevice>,
    ) -> Result<Response<PushSubscriptionState>, Status> {
        let settings = self.settings()?;
        let (device, user) = device_of(Some(request.into_inner()))?;
        let stored = self
            .store
            .push_subscription(device, user, self.clock.now())
            .await
            .map_err(domain_error)?;
        Ok(Response::new(PushSubscriptionState {
            public_key: settings.public_key.clone(),
            switches: stored.map(|stored| switches_of(stored.kinds)),
            has_session_switches: true,
        }))
    }

    async fn put(
        &self,
        request: Request<PutPushSubscriptionRequest>,
    ) -> Result<Response<PutPushSubscriptionReply>, Status> {
        let settings = self.settings()?;
        let request = request.into_inner();
        let (device, user) = device_of(request.device.clone())?;
        let subscription = PushSubscription {
            device,
            user,
            target: checked_target(&request, &settings.services)?,
            who_key: new_who_key().map_err(|_| Status::unavailable("no random numbers"))?,
            kinds: kinds_of(request.switches.unwrap_or_default()),
        };
        let who_key = self
            .store
            .put_push_subscription(subscription, self.clock.now())
            .await
            .map_err(domain_error)?;
        Ok(Response::new(PutPushSubscriptionReply {
            who_key: who_key.0.to_vec(),
        }))
    }

    async fn delete(
        &self,
        request: Request<PushDevice>,
    ) -> Result<Response<DeletePushSubscriptionReply>, Status> {
        self.settings()?;
        let (device, user) = device_of(Some(request.into_inner()))?;
        self.store
            .delete_push_subscription(device, user)
            .await
            .map_err(domain_error)?;
        Ok(Response::new(DeletePushSubscriptionReply {}))
    }
}

#[cfg(test)]
mod tests;
