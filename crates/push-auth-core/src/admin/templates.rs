//! The template routes of the admin API (spec 2026-10-26 rich message templates, D5):
//! list, show and review the templates message-svc keeps.

use axum::Json;
use axum::body::to_bytes;
use axum::extract::rejection::{PathRejection, QueryRejection};
use axum::extract::{Path, Query, Request, State};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{AdminApi, MAX_BODY_BYTES, invalid};
use crate::error::AuthError;
use crate::rules::Invalid;
use crate::templates::{ReviewAction, TemplateStatus, TemplateSummary};

/// Longest template ref accepted in a path; message-svc checks the ref's rules.
const MAX_REF_CHARS: usize = 160;

#[derive(Deserialize)]
pub(super) struct StatusQuery {
    #[serde(default)]
    status: Option<String>,
}

/// `GET /v1/admin/templates?status=pending|approved|rejected|revoked` (absent: every
/// status), newest submission first: `{templates: [summary]}`.
pub(super) async fn list_templates(
    State(admin): State<AdminApi>,
    query: Result<Query<StatusQuery>, QueryRejection>,
    request: Request,
) -> Result<Response, AuthError> {
    admin.admit(request.headers(), request.extensions()).await?;
    let bad_status = || {
        AuthError::Invalid(Invalid {
            field: "status",
            reason: "expected pending, approved, rejected or revoked",
        })
    };
    let status = match query.map(|Query(query)| query.status) {
        Ok(None) => None,
        Ok(Some(name)) => Some(TemplateStatus::parse(&name).ok_or_else(bad_status)?),
        Err(_) => return Err(bad_status()),
    };
    let templates: Vec<Value> = admin
        .templates
        .list(status, 0)
        .await?
        .iter()
        .map(TemplateSummary::to_json)
        .collect();
    Ok(Json(json!({ "templates": templates })).into_response())
}

/// `GET /v1/admin/templates/{ref}`: the summary's fields, `definition`, `outline` and
/// `events`, the audit trail.
pub(super) async fn show_template(
    State(admin): State<AdminApi>,
    path: Result<Path<String>, PathRejection>,
    request: Request,
) -> Result<Response, AuthError> {
    admin.admit(request.headers(), request.extensions()).await?;
    let template = template_ref(path)?;
    let detail = admin.templates.get(&template).await?;
    Ok(Json(detail.to_json()).into_response())
}

pub(super) async fn approve_template(
    State(admin): State<AdminApi>,
    path: Result<Path<String>, PathRejection>,
    request: Request,
) -> Result<Response, AuthError> {
    review(admin, path, request, ReviewAction::Approve).await
}

pub(super) async fn reject_template(
    State(admin): State<AdminApi>,
    path: Result<Path<String>, PathRejection>,
    request: Request,
) -> Result<Response, AuthError> {
    review(admin, path, request, ReviewAction::Reject).await
}

pub(super) async fn revoke_template(
    State(admin): State<AdminApi>,
    path: Result<Path<String>, PathRejection>,
    request: Request,
) -> Result<Response, AuthError> {
    review(admin, path, request, ReviewAction::Revoke).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewBody {
    reviewer: String,
    #[serde(default)]
    note: Option<String>,
}

/// `POST /v1/admin/templates/{ref}/approve|reject|revoke` with `{reviewer, note?}`: the
/// reviewed version's summary. message-svc checks the reviewer label (1 to 64 printable
/// characters) and keeps it in the audit trail.
async fn review(
    admin: AdminApi,
    path: Result<Path<String>, PathRejection>,
    request: Request,
    action: ReviewAction,
) -> Result<Response, AuthError> {
    let ip = admin.admit(request.headers(), request.extensions()).await?;
    let template = template_ref(path)?;
    let bytes = to_bytes(request.into_body(), MAX_BODY_BYTES)
        .await
        .map_err(|_| invalid("expected a JSON object of at most 4 KiB"))?;
    let body: ReviewBody = serde_json::from_slice(&bytes)
        .map_err(|_| invalid("expected {\"reviewer\", \"note\"?} and nothing else"))?;
    let summary = admin
        .templates
        .review(&template, action, &body.reviewer, body.note.as_deref())
        .await?;
    tracing::warn!(
        target: "security",
        event = "auth.admin.template_reviewed",
        template = summary.template.as_str(),
        action = action.as_str(),
        status = summary.status.as_str(),
        reviewer = body.reviewer.as_str(),
        ip = ip.map(tracing::field::display),
        "an operator reviewed a template"
    );
    Ok(Json(summary.to_json()).into_response())
}

/// The `{ref}` of a path, decoded: letters, digits and `.`, `_`, `-`, `@` only, so no
/// decoded `/` or `%` reaches message-svc; it checks the ref's own rules.
fn template_ref(path: Result<Path<String>, PathRejection>) -> Result<String, AuthError> {
    let bad = || {
        AuthError::Invalid(Invalid {
            field: "template",
            reason: "expected a template ref, <publisher>.<name>@<version>",
        })
    };
    let Path(template) = path.map_err(|_| bad())?;
    let allowed = |byte: u8| byte.is_ascii_alphanumeric() || b"._-@".contains(&byte);
    if (1..=MAX_REF_CHARS).contains(&template.len()) && template.bytes().all(allowed) {
        Ok(template)
    } else {
        Err(bad())
    }
}
