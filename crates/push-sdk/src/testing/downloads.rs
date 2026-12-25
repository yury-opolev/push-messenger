//! The downloads of [`super::AutoGateway`]: with an access token, or by link.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use axum::extract::{Path, RawQuery};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use uuid::Uuid;

use super::{FakeAttachments, attachment_error, files};

/// The knobs and the record of the downloads.
#[derive(Default)]
pub struct FakeDownloads {
    /// The server is older than downloads with a token: only links are taken.
    pub links_only: AtomicBool,
    /// Downloads with a token refused `401 token_expired`.
    pub expire_tokens_next: AtomicUsize,
    /// What each download showed, in order.
    pub shown: Mutex<Vec<Shown>>,
}

/// The credentials of one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    pub authorization: Option<String>,
    pub query: Option<String>,
}

/// The parts of a download that the fake reads.
pub(super) type Asked = (Path<String>, RawQuery, HeaderMap);

/// Why the request is refused before its attachment is looked up, if it is.
fn refused(attachments: &FakeAttachments, shown: &Shown) -> Option<Response> {
    let gets = &attachments.gets;
    let forbidden = || Some(attachment_error(StatusCode::FORBIDDEN, "forbidden"));
    if shown.query.is_some() {
        let forbid = FakeAttachments::take(&attachments.forbid_downloads_next);
        return if forbid { forbidden() } else { None };
    }
    if gets.links_only.load(Ordering::SeqCst) {
        return forbidden();
    }
    if shown.authorization.is_none() {
        return Some(attachment_error(
            StatusCode::UNAUTHORIZED,
            "unauthenticated",
        ));
    }
    FakeAttachments::take(&gets.expire_tokens_next)
        .then(|| attachment_error(StatusCode::UNAUTHORIZED, "token_expired"))
}

pub(super) fn answer(
    attachments: &FakeAttachments,
    (Path(id), RawQuery(query), headers): Asked,
) -> Response {
    let authorization = headers.get(header::AUTHORIZATION);
    let shown = Shown {
        authorization: authorization.map(|value| value.to_str().unwrap().to_owned()),
        query,
    };
    attachments.gets.shown.lock().unwrap().push(shown.clone());
    if let Some(refused) = refused(attachments, &shown) {
        return refused;
    }
    let stored = attachments.stored.lock().unwrap();
    let upload = Uuid::parse_str(&id)
        .ok()
        .and_then(|id| stored.get(&id))
        .filter(|upload| upload.message.is_some());
    let Some(upload) = upload else {
        return attachment_error(StatusCode::NOT_FOUND, "not_found");
    };
    attachments.downloads.fetch_add(1, Ordering::SeqCst);
    let content_type = [("content-type", upload.media_type.clone())];
    let mut bytes = upload.bytes.clone();
    if FakeAttachments::take(&attachments.corrupt_downloads_next)
        && let Some(last) = bytes.last_mut()
    {
        *last ^= 0xff;
    }
    let headers = files::download_headers(upload);
    (StatusCode::OK, content_type, headers, bytes).into_response()
}
