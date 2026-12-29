//! The operator route that ends a pause of contact requests, and message-svc's `ContactPauses`
//! API behind it (docs/contact-requests.md).

use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use push_proto::id_bytes;
use push_proto::internal::v1::contact_pauses_server::{self, ContactPausesServer};
use push_proto::internal::v1::{EndContactPauseReply, EndContactPauseRequest};
use serde_json::json;
use tokio::net::TcpListener;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{Request, Response, Status};
use uuid::Uuid;

use super::admin::admin_call;
use super::operator_accounts::{TOKEN, handle_of, operate};
use super::{Offer, capture_logs, captured_logs, entra_user, security_events, world};
use crate::AuthError;
use crate::admin::{AdminApi, admin_router};
use crate::contact_pauses::{ContactPauses, GrpcContactPauses, NoContactPauses};
use crate::directory::message_svc;
use crate::limits::{Limits, MemoryCounter};

const END: &str = "/v1/admin/users/end-contact-pause";
const SVC_TOKEN: &str = "directory-token-of-the-pause-tests-0123";
const UNTIL: &str = "2026-12-31T09:00:00+00:00";

/// Users whose contact requests are paused until [`UNTIL`].
#[derive(Debug, Default)]
struct Paused(Mutex<Vec<Uuid>>);

#[async_trait::async_trait]
impl ContactPauses for Paused {
    async fn end(&self, user: Uuid) -> Result<Option<DateTime<Utc>>, AuthError> {
        let mut paused = self.0.lock().unwrap();
        let before = paused.len();
        paused.retain(|other| *other != user);
        Ok((paused.len() < before).then(|| UNTIL.parse().unwrap()))
    }
}

#[tokio::test]
async fn an_operator_ends_a_pause_by_handle_and_a_second_time_changes_nothing() {
    capture_logs();
    let world = world(Offer::Entra).await;
    let person = entra_user(&world.auth, Uuid::now_v7()).await;
    let pauses = Arc::new(Paused(Mutex::new(vec![person.user_id])));
    let limits = Limits::new(Arc::new(MemoryCounter::default()));
    let admin = AdminApi::new(world.auth.clone(), limits.clone(), TOKEN);
    let router = admin_router(admin.with_contact_pauses(pauses));
    let body = json!({"handle": handle_of(&world, &person).await});

    let (status, _) = admin_call(&router, None, "POST", END, body.clone()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let ended = operate(&router, "POST", END, body.clone()).await;
    let again = operate(&router, "POST", END, body.clone()).await;

    let answer = |until| json!({"user_id": person.user_id, "paused_until": until});
    assert_eq!(ended, (StatusCode::OK, answer(json!(UNTIL))));
    assert_eq!(again, (StatusCode::OK, answer(json!(null))));
    let mine = person.user_id.to_string();
    let logged: Vec<_> = security_events()
        .into_iter()
        .filter(|event| event["event"] == "auth.admin.contact_pause_ended")
        .filter(|event| event["user_id"] == mine)
        .collect();
    let paused: Vec<_> = logged.iter().map(|event| &event["was_paused"]).collect();
    assert_eq!(paused, [&json!(true), &json!(false)]);
    assert_eq!(logged[0]["actor"], "admin_token");
    assert_eq!(logged[0]["selector"], "handle");
    assert!(!captured_logs().contains(TOKEN));
    let nobody = operate(&router, "POST", END, json!({"handle": "nobody_here"})).await;
    assert_eq!(nobody.0, StatusCode::NOT_FOUND);
    let without = admin_router(AdminApi::new(world.auth.clone(), limits, TOKEN));
    let unavailable = operate(&without, "POST", END, body).await;
    assert_eq!(unavailable.0, StatusCode::SERVICE_UNAVAILABLE);
}

/// A message-svc where only this user is paused.
struct Svc(Uuid);

#[tonic::async_trait]
impl contact_pauses_server::ContactPauses for Svc {
    async fn end(
        &self,
        request: Request<EndContactPauseRequest>,
    ) -> Result<Response<EndContactPauseReply>, Status> {
        let presented = request.metadata().get("authorization").cloned();
        if presented.is_none_or(|value| value != format!("Bearer {SVC_TOKEN}").as_str()) {
            return Err(Status::unauthenticated("wrong token"));
        }
        let paused = request.into_inner().user_id == id_bytes(self.0);
        Ok(Response::new(EndContactPauseReply {
            paused_until: paused.then_some(1_790_000_000_000_000),
        }))
    }
}

#[tokio::test]
async fn message_svc_is_asked_with_the_token_and_its_refusal_is_unavailable() {
    let (paused, other) = (Uuid::now_v7(), Uuid::now_v7());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(
        tonic::transport::Server::builder()
            .add_service(ContactPausesServer::new(Svc(paused)))
            .serve_with_incoming(TcpListenerStream::new(listener)),
    );
    let client = |token| GrpcContactPauses::over(message_svc(&url, token).unwrap());

    let pauses = client(SVC_TOKEN);
    let until = DateTime::from_timestamp(1_790_000_000, 0);
    assert_eq!(pauses.end(paused).await, Ok(until));
    assert_eq!(pauses.end(other).await, Ok(None));
    let wrong = client("another-token-of-the-right-length-0123");
    assert_eq!(wrong.end(paused).await, Err(AuthError::Unavailable));
    let none = NoContactPauses.end(paused).await;
    assert_eq!(none, Err(AuthError::Unavailable));
}
