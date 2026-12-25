//! Who asks for a download: the caller of a bearer access token, or the holder of a signed
//! link. A request that shows both is refused, so it is always clear which one counts.

use std::collections::HashMap;

use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::Response;
use push_proto::id_bytes;
use push_proto::internal::v1::{DownloadCaller, DownloadRequest};
use uuid::Uuid;

use super::upload_file::bad_request;
use super::{authenticated, bearer_token, forbidden};
use crate::tokens::{Claims, Verifier};

/// The query parameters of a link.
const LINK_PARTS: [&str; 3] = ["exp", "u", "sig"];

pub(super) enum Access {
    Token(Claims),
    Link {
        expires_at: i64,
        user: Uuid,
        signature: String,
    },
}

impl Access {
    /// Reads who asks, or the answer that refuses them. `query` is `None` when it cannot be
    /// read.
    pub(super) async fn read(
        verifier: &Verifier,
        headers: &HeaderMap,
        query: Option<HashMap<String, String>>,
    ) -> Result<Self, Box<Response>> {
        let has_link = query
            .as_ref()
            .is_none_or(|query| LINK_PARTS.iter().any(|part| query.contains_key(*part)));
        if !has_link {
            return authenticated(verifier, headers).await.map(Self::Token);
        }
        if bearer_token(headers).is_some() {
            return Err(bad_request("send an access token or a link, not both"));
        }
        query
            .and_then(|query| Self::link(&query))
            .ok_or_else(|| Box::new(forbidden()))
    }

    /// The parts of a link's query, if they are all there and well formed.
    fn link(query: &HashMap<String, String>) -> Option<Self> {
        Some(Self::Link {
            expires_at: query.get("exp")?.parse().ok()?,
            user: Uuid::parse_str(query.get("u")?).ok()?,
            signature: query.get("sig").filter(|sig| !sig.is_empty())?.clone(),
        })
    }

    pub(super) fn is_token(&self) -> bool {
        matches!(self, Self::Token(_))
    }

    /// Whose downloads this one counts among.
    pub(super) fn user(&self) -> Uuid {
        match self {
            Self::Token(claims) => claims.user,
            Self::Link { user, .. } => *user,
        }
    }

    /// `request` with who asks for it.
    pub(super) fn authorize(self, request: DownloadRequest) -> DownloadRequest {
        match self {
            Self::Token(claims) => DownloadRequest {
                caller: Some(DownloadCaller {
                    user_id: id_bytes(claims.user),
                    device_id: id_bytes(claims.device),
                    issued_at: claims.issued_at,
                }),
                ..request
            },
            Self::Link {
                expires_at,
                user,
                signature,
            } => DownloadRequest {
                expires_at,
                user_id: id_bytes(user),
                signature,
                ..request
            },
        }
    }
}

/// `response` to a caller with a token: no cache keeps it, not even an image, because the URL
/// alone does not say whom it is for. A refusal is never cached anyway.
pub(super) fn for_the_caller_only(mut response: Response) -> Response {
    let is_success = response.status().is_success();
    let headers = response.headers_mut();
    headers.insert(header::VARY, HeaderValue::from_static("Authorization"));
    if is_success {
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
    }
    response
}
