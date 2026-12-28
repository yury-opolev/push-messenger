//! Who asks for a download: the caller of a bearer access token, or the holder of a signed
//! link, whose signature is in the URL or in a header. A request in two forms at once is
//! refused, so it is always clear which one counts, and so is a form that is switched off.

use std::collections::HashMap;

use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use push_proto::internal::v1::{DownloadCaller, DownloadRequest, LinkForm};
use push_proto::{DownloadMethods, SIGNATURE_HEADER, id_bytes};
use uuid::Uuid;

use super::upload_file::bad_request;
use super::{Attachments, authenticated, bearer_token, forbidden, refusal};
use crate::tokens::Claims;

/// How a request asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Form {
    Token,
    Header,
    Query,
}

impl Form {
    /// The form of a request, or the answer to one that mixes two. `query` is `None` when it
    /// cannot be read, which only a broken link has.
    fn of(
        headers: &HeaderMap,
        query: Option<&HashMap<String, String>>,
    ) -> Result<Self, Box<Response>> {
        let has = |part: &str| query.is_none_or(|query| query.contains_key(part));
        let in_header = headers.contains_key(SIGNATURE_HEADER);
        let is_link = in_header || ["sig", "exp", "u"].into_iter().any(has);
        if is_link && bearer_token(headers).is_some() {
            return Err(bad_request("send an access token or a link, not both"));
        }
        if in_header && has("sig") {
            return Err(bad_request(
                "send the signature in the URL or in the header, not both",
            ));
        }
        Ok(match (is_link, in_header) {
            (false, _) => Self::Token,
            (true, true) => Self::Header,
            (true, false) => Self::Query,
        })
    }

    fn is_on(self, methods: DownloadMethods) -> bool {
        match self {
            Self::Token => methods.token,
            Self::Header => methods.header,
            Self::Query => methods.query,
        }
    }

    /// What message-svc is told of a link, so that it can check the form itself.
    fn of_link(self) -> LinkForm {
        match self {
            Self::Token => LinkForm::Unspecified,
            Self::Header => LinkForm::Header,
            Self::Query => LinkForm::Query,
        }
    }

    /// `response` with what a cache must know: the URL of a token's or a header's download
    /// does not say by itself whom it is for. No cache keeps a token's download, not even of
    /// an image. A refusal is never cached anyway.
    pub(super) fn mark(self, mut response: Response) -> Response {
        let is_success = response.status().is_success();
        let headers = response.headers_mut();
        let varies_by = match self {
            Self::Token => "Authorization",
            Self::Header => SIGNATURE_HEADER,
            Self::Query => return response,
        };
        headers.insert(header::VARY, HeaderValue::from_static(varies_by));
        if is_success && self == Self::Token {
            let never = HeaderValue::from_static("private, no-store");
            headers.insert(header::CACHE_CONTROL, never);
        }
        response
    }
}

/// The refusal of a form that is off, here or at message-svc.
pub(super) fn switched_off() -> Response {
    refusal(
        StatusCode::FORBIDDEN,
        "download_method_off",
        "this server does not take downloads in this form",
    )
}

/// A link's parts as the request has them, checked by message-svc.
pub(super) struct Link {
    form: Form,
    expires_at: i64,
    user: Uuid,
    signature: String,
}

impl Link {
    /// The link of a request in `form`, if its parts are all there and well formed.
    fn read(form: Form, headers: &HeaderMap, query: &HashMap<String, String>) -> Option<Self> {
        let signature = match form {
            Form::Header => headers.get(SIGNATURE_HEADER)?.to_str().ok()?,
            _ => query.get("sig")?.as_str(),
        };
        Some(Self {
            form,
            expires_at: query.get("exp")?.parse().ok()?,
            user: Uuid::parse_str(query.get("u")?).ok()?,
            signature: Some(signature).filter(|part| !part.is_empty())?.to_owned(),
        })
    }
}

pub(super) enum Access {
    Token(Claims),
    Link(Link),
}

impl Access {
    /// Reads who asks, or the answer that refuses them. `query` is `None` when it cannot be
    /// read.
    pub(super) async fn read(
        attachments: &Attachments,
        headers: &HeaderMap,
        query: Option<HashMap<String, String>>,
    ) -> Result<Self, Box<Response>> {
        let form = Form::of(headers, query.as_ref())?;
        if !form.is_on(attachments.methods) {
            return Err(Box::new(switched_off()));
        }
        if form == Form::Token {
            let claims = authenticated(&attachments.verifier, headers).await?;
            return Ok(Self::Token(claims));
        }
        query
            .and_then(|query| Link::read(form, headers, &query))
            .map(Self::Link)
            .ok_or_else(|| Box::new(forbidden()))
    }

    pub(super) fn form(&self) -> Form {
        match self {
            Self::Token(_) => Form::Token,
            Self::Link(link) => link.form,
        }
    }

    /// Whose downloads this one counts among.
    pub(super) fn user(&self) -> Uuid {
        match self {
            Self::Token(claims) => claims.user,
            Self::Link(link) => link.user,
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
            Self::Link(link) => DownloadRequest {
                expires_at: link.expires_at,
                user_id: id_bytes(link.user),
                signature: link.signature,
                link_form: link.form.of_link().into(),
                ..request
            },
        }
    }
}
