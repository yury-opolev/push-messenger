//! What a refused sender is answered, over the gRPC APIs, and what the security log says.

use std::io::Write;
use std::sync::Mutex;

use chrono::{DateTime, Utc};
use push_domain::{InMemoryStore, NoopNotifier, SystemClock, UserId};
use push_proto::internal::v1::contact_pauses_server::ContactPauses;
use push_proto::internal::v1::messaging_server::Messaging as MessagingRpc;
use push_proto::v1::{ContactRequest, request};
use push_proto::{error_from_status, id_bytes};

use super::*;
use crate::grpc::MessagingApi;
use crate::requests::test_calls::request_call;

type Svc = Messaging<InMemoryStore, SystemClock, NoopNotifier>;

/// A service that pauses a sender after two refusals.
fn service() -> Arc<Svc> {
    let limits = ContactRequestLimits {
        refused_max: 2,
        ..DEFAULT_LIMITS
    };
    let svc = Messaging::new(InMemoryStore::default(), SystemClock, NoopNotifier);
    Arc::new(svc.with_contact_request_limits(limits))
}

/// The status and the error of `sender`'s request to an id that nobody has.
async fn asked(svc: &Arc<Svc>, sender: UserId, knows_contact_refusals: bool) -> (Code, Error) {
    let body = request::Body::ContactRequest(ContactRequest {
        user_id: id_bytes(UserId::new().0),
    });
    let call = push_proto::internal::v1::RequestCall {
        knows_contact_refusals,
        ..request_call(sender, 7, Some(body))
    };
    let api = MessagingApi::new(Arc::clone(svc));
    let status = api.request(Request::new(call)).await.unwrap_err();
    (status.code(), error_from_status(&status))
}

#[tokio::test]
async fn a_new_client_gets_the_new_errors_and_an_older_one_those_it_knows() {
    let svc = service();
    let (new, old) = (UserId::new(), UserId::new());
    for user in [new, old] {
        svc.register_user(user).await.unwrap();
    }

    let (code, unavailable) = asked(&svc, new, true).await;
    let (_, not_allowed) = asked(&svc, old, false).await;

    assert_eq!(code, Code::FailedPrecondition);
    assert_eq!(unavailable.code(), ErrorCode::ContactUnavailable);
    assert_eq!(not_allowed.code(), ErrorCode::NotAllowed);
    assert_eq!(unavailable.message, "this person can't be contacted");
    assert_eq!(not_allowed.message, unavailable.message);

    asked(&svc, new, true).await;
    asked(&svc, old, false).await;
    let before = Utc::now();
    let (code, paused) = asked(&svc, new, true).await;
    let (_, limited) = asked(&svc, old, false).await;

    assert_eq!(code, Code::ResourceExhausted);
    assert_eq!(paused.code(), ErrorCode::ContactRequestsPaused);
    let until = DateTime::from_timestamp_micros(paused.paused_until.unwrap()).unwrap();
    assert!(until > before + TimeDelta::hours(47) && until < before + TimeDelta::hours(49));
    assert_eq!(limited.code(), ErrorCode::RateLimited);
    assert_eq!(limited.paused_until, None);
    for error in [unavailable, not_allowed, paused.clone(), limited.clone()] {
        assert!(!error.retryable, "{error:?}");
        assert_eq!(error.request_id, Some(7));
    }
    for error in [paused, limited] {
        assert!(error.retry_after_s.unwrap() > 47 * 3_600, "{error:?}");
    }
}

#[test]
fn an_older_client_keeps_every_other_error() {
    let error = Error {
        code: ErrorCode::NotContact.into(),
        ..Error::default()
    };
    assert_eq!(for_older_client(error.clone()), error);
}

#[tokio::test]
async fn an_operator_ends_a_pause() {
    let svc = service();
    let sender = UserId::new();
    svc.register_user(sender).await.unwrap();
    let api = ContactPausesApi::new(Arc::clone(&svc));
    let end = || {
        let user_id = id_bytes(sender.0);
        let request = Request::new(EndContactPauseRequest { user_id });
        async { api.end(request).await.unwrap().into_inner().paused_until }
    };
    assert_eq!(end().await, None);
    for _ in 0..2 {
        asked(&svc, sender, true).await;
    }

    assert!(end().await.is_some());

    let (_, again) = asked(&svc, sender, true).await;
    assert_eq!(again.code(), ErrorCode::ContactUnavailable);
    let malformed = Request::new(EndContactPauseRequest { user_id: vec![1] });
    let refused = api.end(malformed).await.unwrap_err();
    assert_eq!(refused.code(), Code::InvalidArgument);
}

#[test]
fn the_settings_have_defaults_and_limits() {
    let read = |name: &'static str, value: &'static str| {
        limits_from(&move |asked: &str| (asked == name).then(|| value.to_owned()))
    };
    assert_eq!(limits_from(&|_| None).unwrap(), DEFAULT_LIMITS);
    let off = read("PUSH_CONTACT_REFUSED_MAX", "0").unwrap();
    assert_eq!(off.refused_max, 0);
    let week = read("PUSH_CONTACT_PAUSE_HOURS", "168").unwrap();
    assert_eq!(week.pause, TimeDelta::days(7));
    let hour = read("PUSH_CONTACT_REFUSED_PERIOD_HOURS", "1").unwrap();
    assert_eq!(hour.period, TimeDelta::hours(1));
    for (name, value) in [
        ("PUSH_CONTACT_REFUSED_MAX", "1001"),
        ("PUSH_CONTACT_REFUSED_PERIOD_HOURS", "0"),
        ("PUSH_CONTACT_PAUSE_HOURS", "8761"),
        ("PUSH_CONTACT_PAUSE_HOURS", "soon"),
    ] {
        let refused = read(name, value).unwrap_err().to_string();
        assert!(refused.contains(name), "{refused}");
    }
}

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn the_start_of_a_pause_is_logged_and_sent_to_nobody() {
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_writer(move || writer.clone())
        .finish();
    // A second dispatcher keeps the callsite's interest from being cached as "never".
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    let _guard = tracing::subscriber::set_default(subscriber);
    let user = UserId::new();

    let paused = Event::ContactRequestsPaused {
        user,
        until: Utc::now(),
        refused: 5,
    };
    let sent = crate::notify::notifications(&[paused], None);

    assert!(sent.is_empty());
    let log = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    let user = user.0.to_string();
    for part in ["contacts.requests_paused", "security", user.as_str()] {
        assert!(log.contains(part), "{log}");
    }
}
