use std::sync::{Arc, Mutex};

use push_proto::error_status;
use push_proto::internal::v1::calls_server::CallsServer;
use push_proto::internal::v1::push_subscriptions_server::{self, PushSubscriptionsServer};
use push_proto::v1::{Error, ErrorCode};
use tokio::net::TcpListener;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::transport::server::Router;
use tonic::{Request, Response};
use uuid::Uuid;

use super::*;

const TOKEN: &str = "directory-token-for-the-push-tests";
const SWITCHES: PushSwitches = PushSwitches {
    calls: true,
    missed_calls: false,
    messages: true,
    session_questions: Some(true),
    session_finished: None,
    session_messages: Some(false),
};

fn caller() -> Caller {
    Caller {
        user_id: Uuid::from_u128(1),
        device_id: Uuid::from_u128(2),
    }
}

fn subscription() -> NewPushSubscription {
    NewPushSubscription {
        endpoint: "https://push.example/secret-part".to_owned(),
        p256dh: vec![211; 65],
        auth: vec![212; 16],
        switches: SWITCHES,
    }
}

/// A message-svc that answers `refusal`, or takes everything and notes what it was sent.
#[derive(Clone, Default)]
struct Service {
    refusal: Option<Status>,
    stored: Arc<Mutex<Vec<internal::PutPushSubscriptionRequest>>>,
    deleted: Arc<Mutex<Vec<internal::PushDevice>>>,
}

impl Service {
    fn check<T>(&self, request: &Request<T>) -> Result<(), Status> {
        let bearer = format!("Bearer {TOKEN}");
        let presented = request.metadata().get("authorization");
        if presented.is_none_or(|value| value != bearer.as_str()) {
            return Err(Status::unauthenticated("wrong token"));
        }
        self.refusal.clone().map_or(Ok(()), Err)
    }
}

#[tonic::async_trait]
impl push_subscriptions_server::PushSubscriptions for Service {
    async fn get(
        &self,
        request: Request<internal::PushDevice>,
    ) -> Result<Response<internal::PushSubscriptionState>, Status> {
        self.check(&request)?;
        let device = request.into_inner();
        let mine = |stored: &&internal::PutPushSubscriptionRequest| {
            stored.device.as_ref() == Some(&device)
        };
        Ok(Response::new(internal::PushSubscriptionState {
            public_key: "public".to_owned(),
            switches: self
                .stored
                .lock()
                .unwrap()
                .iter()
                .find(mine)
                .and_then(|stored| stored.switches),
            has_session_switches: true,
        }))
    }

    async fn put(
        &self,
        request: Request<internal::PutPushSubscriptionRequest>,
    ) -> Result<Response<internal::PutPushSubscriptionReply>, Status> {
        self.check(&request)?;
        self.stored.lock().unwrap().push(request.into_inner());
        Ok(Response::new(internal::PutPushSubscriptionReply {
            who_key: vec![213; 32],
        }))
    }

    async fn delete(
        &self,
        request: Request<internal::PushDevice>,
    ) -> Result<Response<internal::DeletePushSubscriptionReply>, Status> {
        self.check(&request)?;
        self.deleted.lock().unwrap().push(request.into_inner());
        Ok(Response::new(internal::DeletePushSubscriptionReply {}))
    }
}

async fn serve(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(router.serve_with_incoming(TcpListenerStream::new(listener)));
    url
}

async fn client_of(service: Service) -> GrpcPushSubscriptions {
    let mut server = tonic::transport::Server::builder();
    let url = serve(server.add_service(PushSubscriptionsServer::new(service))).await;
    GrpcPushSubscriptions::new(&url, TOKEN).unwrap()
}

/// The errors of the three calls.
async fn refusals(client: &dyn PushSubscriptions) -> [AuthError; 3] {
    [
        client.get(caller()).await.unwrap_err(),
        client.put(caller(), subscription()).await.unwrap_err(),
        client.delete(caller()).await.unwrap_err(),
    ]
}

#[tokio::test]
async fn message_svc_is_asked_about_the_callers_device() {
    let service = Service::default();
    let client = client_of(service.clone()).await;
    let unsubscribed = PushState {
        public_key: "public".to_owned(),
        switches: None,
        has_session_switches: true,
    };
    assert_eq!(client.get(caller()).await, Ok(unsubscribed.clone()));

    let key = client.put(caller(), subscription()).await;

    assert_eq!(key, Ok(vec![213; 32]));
    let stored = service.stored.lock().unwrap()[0].clone();
    assert_eq!(stored.device, Some(device_of(caller())));
    assert_eq!(stored.endpoint, subscription().endpoint);
    assert_eq!(stored.p256dh, subscription().p256dh);
    assert_eq!(stored.auth, subscription().auth);
    let subscribed = PushState {
        switches: Some(SWITCHES),
        ..unsubscribed
    };
    assert_eq!(client.get(caller()).await, Ok(subscribed));
    assert_eq!(client.delete(caller()).await, Ok(()));
    assert_eq!(*service.deleted.lock().unwrap(), [device_of(caller())]);
}

#[tokio::test]
async fn it_is_not_found_while_web_push_is_off() {
    let off = Service {
        refusal: Some(Status::unimplemented("web push is off")),
        ..Service::default()
    };
    let not_found = [
        AuthError::NotFound,
        AuthError::NotFound,
        AuthError::NotFound,
    ];

    assert_eq!(refusals(&client_of(off).await).await, not_found);
    assert_eq!(refusals(&NoPushSubscriptions).await, not_found);
}

/// Another service of message-svc, whose methods are never called here.
struct Older;

#[tonic::async_trait]
impl internal::calls_server::Calls for Older {
    async fn history(
        &self,
        _: Request<internal::CallHistoryRequest>,
    ) -> Result<Response<internal::CallHistoryPage>, Status> {
        Err(Status::internal("not called"))
    }

    async fn hide(
        &self,
        _: Request<internal::HideCallRequest>,
    ) -> Result<Response<internal::HideCallResponse>, Status> {
        Err(Status::internal("not called"))
    }
}

#[tokio::test]
async fn it_is_not_found_with_a_message_svc_that_is_older() {
    let mut server = tonic::transport::Server::builder();
    let url = serve(server.add_service(CallsServer::new(Older))).await;
    let client = GrpcPushSubscriptions::new(&url, TOKEN).unwrap();

    let not_found = [
        AuthError::NotFound,
        AuthError::NotFound,
        AuthError::NotFound,
    ];
    assert_eq!(refusals(&client).await, not_found);
}

fn status(code: Code, error: ErrorCode, message: &str) -> Status {
    error_status(
        code,
        Error {
            code: error.into(),
            message: message.to_owned(),
            ..Error::default()
        },
    )
}

#[test]
fn a_wrong_field_is_named_in_words_of_our_own() {
    for field in ["endpoint", "p256dh", "auth"] {
        let message = format!("{field}: internal words");
        let status = status(Code::InvalidArgument, ErrorCode::Invalid, &message);

        let AuthError::Invalid(invalid) = refused("Put", &status) else {
            panic!("{field} is not reported as invalid");
        };
        assert_eq!(invalid.field, field);
        assert!(!invalid.reason.contains("internal"));
    }
}

#[test]
fn only_a_device_that_is_gone_must_sign_in_again() {
    let gone = status(Code::PermissionDenied, ErrorCode::UnknownDevice, "");
    let too_early = status(Code::Unavailable, ErrorCode::DeviceNotReady, "");
    let wrong_token = Status::unauthenticated("");
    let unknown_field = status(Code::InvalidArgument, ErrorCode::Invalid, "device_id: bad");

    assert_eq!(refused("Put", &gone), AuthError::Unauthorized);
    for status in [too_early, wrong_token, unknown_field] {
        let error = refused("Put", &status);
        assert_eq!(error, AuthError::Unavailable, "{status:?}");
        assert!(error.retryable());
    }
}

#[test]
fn debug_output_shows_no_secret() {
    let shown = format!("{:?}", subscription());
    for secret in ["push.example", "211", "212"] {
        assert!(!shown.contains(secret), "{shown}");
    }
}
