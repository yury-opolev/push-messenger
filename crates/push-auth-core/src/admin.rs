//! The operator's admin API (spec D15): `POST /v1/admin/users/revoke-sessions` signs a user
//! out of every device, named by id, handle, Entra ID identity or external identity; other
//! routes set a person's agent limit and admin flag, disable and enable a person and make an
//! invitation; the template routes (spec 2026-10-26 rich message templates, D5) list, show
//! and review templates. The routes of an admin (a person) are in `admin_view`. This API
//! is served only on its own listener (`PUSH_AUTH_ADMIN_ADDR`), and only
//! when `PUSH_AUTH_ADMIN_TOKEN` is set; the chart never routes it through the Ingress. The
//! token is compared in constant time over SHA-256 digests and never logged. Calls with the
//! token are rate limited per IP; failed attempts have a limit of their own per IP, so they
//! never use up the token holder's.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::body::{Bytes, to_bytes};
use axum::extract::rejection::QueryRejection;
use axum::extract::{ConnectInfo, Query, Request, State};
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL};
use axum::http::{Extensions, HeaderMap, HeaderValue};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use push_credentials::ReloadableSecret;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::contact_pauses::{ContactPauses, NoContactPauses};
use crate::error::AuthError;
use crate::identity::{MAX_ISSUER_CHARS, MAX_SUBJECT_CHARS, is_provider_id};
use crate::limits::{Action, Limits};
use crate::rules::{self, Invalid};
use crate::service::Auth;
use crate::templates::{NoTemplates, TemplateRegistry};

mod accounts;
mod contact_pause;
mod templates;

/// Largest request body.
const MAX_BODY_BYTES: usize = 4 * 1024;

/// Whom to sign out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserSelector {
    Id(Uuid),
    /// A normalised handle.
    Handle(String),
    Entra {
        tenant_id: Uuid,
        object_id: Uuid,
    },
    /// An identity of any provider (spec 2026-10-19 pluggable identity, D8).
    External {
        provider: String,
        issuer: String,
        subject: String,
    },
}

impl UserSelector {
    /// The kind, for the security log (never the value).
    fn kind(&self) -> &'static str {
        match self {
            Self::Id(_) => "user_id",
            Self::Handle(_) => "handle",
            Self::Entra { .. } => "entra",
            Self::External { .. } => "external",
        }
    }
}

/// The admin tokens a call may present: SHA-256 of `PUSH_AUTH_ADMIN_TOKEN` and, while a
/// rollover overlaps, of `PUSH_AUTH_ADMIN_TOKEN_SECONDARY`.
#[derive(Clone, PartialEq, Eq)]
pub struct AdminTokens {
    primary: [u8; 32],
    secondary: Option<[u8; 32]>,
}

impl std::fmt::Debug for AdminTokens {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("AdminTokens(<redacted>)")
    }
}

impl AdminTokens {
    pub fn new(primary: &str, secondary: Option<&str>) -> Self {
        Self {
            primary: Sha256::digest(primary.as_bytes()).into(),
            secondary: secondary.map(|token| Sha256::digest(token.as_bytes()).into()),
        }
    }

    /// Whether `presented` is one of the tokens, compared in constant time.
    fn admits(&self, presented: &str) -> bool {
        let digest: [u8; 32] = Sha256::digest(presented.as_bytes()).into();
        let same = |expected: &[u8; 32]| {
            digest
                .iter()
                .zip(expected)
                .fold(0u8, |difference, (a, b)| difference | (a ^ b))
                == 0
        };
        let secondary = self.secondary.as_ref().is_some_and(same);
        same(&self.primary) | secondary
    }
}

/// What the admin handlers share.
#[derive(Clone)]
pub struct AdminApi {
    auth: Auth,
    limits: Limits,
    /// The accepted tokens, read at each call.
    tokens: ReloadableSecret<AdminTokens>,
    /// message-svc's template registry.
    templates: Arc<dyn TemplateRegistry>,
    /// message-svc's pauses of contact requests.
    contact_pauses: Arc<dyn ContactPauses>,
}

impl std::fmt::Debug for AdminApi {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("AdminApi(<redacted>)")
    }
}

impl AdminApi {
    /// The admin API without a template registry: its template routes answer 503 until
    /// [`Self::with_templates`] gives it one.
    pub fn new(auth: Auth, limits: Limits, token: &str) -> Self {
        Self {
            auth,
            limits,
            tokens: ReloadableSecret::fixed(AdminTokens::new(token, None)),
            templates: Arc::new(NoTemplates),
            contact_pauses: Arc::new(NoContactPauses),
        }
    }

    /// Also accepts `token`, the standby admin token of a secret rollover.
    pub fn with_secondary_token(mut self, token: &str) -> Self {
        let mut tokens = AdminTokens::clone(&self.tokens.current());
        tokens.secondary = Some(Sha256::digest(token.as_bytes()).into());
        self.tokens = ReloadableSecret::fixed(tokens);
        self
    }

    /// Accepts the current value of `tokens` instead, reloaded at run time.
    pub fn with_reloadable_tokens(mut self, tokens: ReloadableSecret<AdminTokens>) -> Self {
        self.tokens = tokens;
        self
    }

    /// Ends pauses of contact requests through `pauses`; without it that route answers 503.
    pub fn with_contact_pauses(mut self, pauses: Arc<dyn ContactPauses>) -> Self {
        self.contact_pauses = pauses;
        self
    }

    /// Reviews templates in `templates`.
    pub fn with_templates(mut self, templates: Arc<dyn TemplateRegistry>) -> Self {
        self.templates = templates;
        self
    }

    /// Admits a request if it presents the admin token and the caller is within its rate
    /// limit: the caller's IP. A refusal is logged and counted on its own, so callers
    /// without the token can lock only their own guesses out, never the token's holder.
    async fn admit(
        &self,
        headers: &HeaderMap,
        extensions: &Extensions,
    ) -> Result<Option<IpAddr>, AuthError> {
        let ip = extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ConnectInfo(peer)| peer.ip());
        let presented = headers
            .get(AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .map(str::trim);
        if !self.authorized(presented) {
            tracing::warn!(
                target: "security",
                event = "auth.admin.token.refused",
                ip = ip.map(tracing::field::display),
                token_presented = presented.is_some(),
                "an admin call was refused"
            );
            self.limits
                .check(Action::ADMIN_AUTH_FAILURE, ip, None)
                .await?;
            return Err(AuthError::Unauthorized);
        }
        self.limits.check(Action::ADMIN, ip, None).await?;
        Ok(ip)
    }

    /// Whether `presented` is an admin token; constant time over the digests of every
    /// configured token, so neither the content, the length nor which token matched leaks.
    fn authorized(&self, presented: Option<&str>) -> bool {
        presented.is_some_and(|presented| self.tokens.current().admits(presented))
    }
}

const REVOKE_SESSIONS_PATH: &str = "/v1/admin/users/revoke-sessions";
const AGENT_LIMIT_PATH: &str = "/v1/admin/users/agent-limit";
const ADMIN_FLAG_PATH: &str = "/v1/admin/users/admin";
const DISABLE_PATH: &str = "/v1/admin/users/disable";
const ENABLE_PATH: &str = "/v1/admin/users/enable";
const DELETE_AGENT_PATH: &str = "/v1/admin/users/delete-agent";
const END_CONTACT_PAUSE_PATH: &str = "/v1/admin/users/end-contact-pause";
const OPERATOR_INVITATIONS_PATH: &str = "/v1/admin/operator-invitations";
const TEMPLATES_PATH: &str = "/v1/admin/templates";
const TEMPLATE_PATH: &str = "/v1/admin/templates/{template}";
const APPROVE_PATH: &str = "/v1/admin/templates/{template}/approve";
const REJECT_PATH: &str = "/v1/admin/templates/{template}/reject";
const REVOKE_PATH: &str = "/v1/admin/templates/{template}/revoke";

/// Every path [`admin_router`] serves. The router uses the same path constants, but a new
/// route can still be added without a table entry, so a test checks that each entry is
/// served. None is served on the public listener.
#[cfg(test)]
pub(crate) const OPERATOR_PATHS: &[&str] = &[
    REVOKE_SESSIONS_PATH,
    AGENT_LIMIT_PATH,
    ADMIN_FLAG_PATH,
    DISABLE_PATH,
    ENABLE_PATH,
    DELETE_AGENT_PATH,
    END_CONTACT_PAUSE_PATH,
    OPERATOR_INVITATIONS_PATH,
    TEMPLATES_PATH,
    TEMPLATE_PATH,
    APPROVE_PATH,
    REJECT_PATH,
    REVOKE_PATH,
];

/// The admin router; serve it with `into_make_service_with_connect_info::<SocketAddr>()`.
pub fn admin_router(admin: AdminApi) -> Router {
    Router::new()
        .route(REVOKE_SESSIONS_PATH, post(revoke_sessions))
        .route(AGENT_LIMIT_PATH, post(set_agent_limit).get(get_agent_limit))
        .route(
            ADMIN_FLAG_PATH,
            post(accounts::set_admin).get(accounts::get_admin),
        )
        .route(DISABLE_PATH, post(accounts::disable_person))
        .route(ENABLE_PATH, post(accounts::enable_person))
        .route(DELETE_AGENT_PATH, post(accounts::delete_agent))
        .route(
            END_CONTACT_PAUSE_PATH,
            post(contact_pause::end_contact_pause),
        )
        .route(
            OPERATOR_INVITATIONS_PATH,
            post(accounts::operator_invitation),
        )
        .route(TEMPLATES_PATH, get(templates::list_templates))
        .route(TEMPLATE_PATH, get(templates::show_template))
        .route(APPROVE_PATH, post(templates::approve_template))
        .route(REJECT_PATH, post(templates::reject_template))
        .route(REVOKE_PATH, post(templates::revoke_template))
        .layer(axum::middleware::map_response(
            |mut response: Response| async move {
                response
                    .headers_mut()
                    .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
                response
            },
        ))
        .with_state(admin)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RevokeBody {
    #[serde(default)]
    user_id: Option<Uuid>,
    #[serde(default)]
    handle: Option<String>,
    #[serde(default)]
    entra: Option<EntraSubject>,
    #[serde(default)]
    external: Option<ExternalSubject>,
}

impl RevokeBody {
    fn selector(self) -> Result<UserSelector, AuthError> {
        match (self.user_id, self.handle, self.entra, self.external) {
            (Some(id), None, None, None) => Ok(UserSelector::Id(id)),
            (None, Some(handle), None, None) => Ok(UserSelector::Handle(rules::handle(&handle)?)),
            (None, None, Some(entra), None) => Ok(UserSelector::Entra {
                tenant_id: entra.tenant_id,
                object_id: entra.object_id,
            }),
            (None, None, None, Some(external)) => external_selector(external),
            _ => Err(invalid(
                "give exactly one of user_id, handle, entra or external",
            )),
        }
    }
}

async fn set_agent_limit(
    State(admin): State<AdminApi>,
    request: Request,
) -> Result<Response, AuthError> {
    let ip = admin.admit(request.headers(), request.extensions()).await?;
    let bytes = read_body(request).await?;
    let mut body: serde_json::Map<String, Value> = serde_json::from_slice(&bytes)
        .map_err(|_| invalid("expected a user selector and agent_limit"))?;
    let value = body
        .remove("agent_limit")
        .ok_or_else(|| invalid("agent_limit is required; use null to clear"))?;
    let limit =
        if value.is_null() {
            None
        } else {
            Some(
                value.as_u64().filter(|n| *n <= 100).ok_or_else(|| {
                    invalid("agent_limit must be an integer from 0 to 100 or null")
                })? as i32,
            )
        };
    let selector = serde_json::from_value::<RevokeBody>(Value::Object(body))
        .map_err(|_| invalid("expected exactly one user selector"))?
        .selector()?;
    let user_id = admin.auth.find_user(&selector).await?;
    let (answer, old) = admin.auth.agent_allowance(user_id, Some(limit)).await?;
    tracing::warn!(
        target: "security", event = "auth.admin.agent_limit_changed",
        actor = "admin_token", %user_id, old_value = %json!(old), new_value = %json!(limit),
        selector = selector.kind(), ip = ip.map(tracing::field::display),
        "an operator changed an owned-agent limit"
    );
    Ok(Json(answer).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentLimitQuery {
    user_id: Option<Uuid>,
    handle: Option<String>,
}

impl AgentLimitQuery {
    /// The one account the query names, by id or by handle.
    fn selector(self) -> Result<UserSelector, AuthError> {
        match (self.user_id, self.handle) {
            (Some(id), None) => Ok(UserSelector::Id(id)),
            (None, Some(handle)) => Ok(UserSelector::Handle(rules::handle(&handle)?)),
            _ => Err(invalid("give exactly one of user_id or handle")),
        }
    }
}

async fn get_agent_limit(
    State(admin): State<AdminApi>,
    query: Result<Query<AgentLimitQuery>, QueryRejection>,
    request: Request,
) -> Result<Response, AuthError> {
    let ip = admin.admit(request.headers(), request.extensions()).await?;
    let Query(query) = query.map_err(|_| invalid("expected user_id or handle"))?;
    let selector = query.selector()?;
    let user_id = admin.auth.find_user(&selector).await?;
    let (answer, _) = admin.auth.agent_allowance(user_id, None).await?;
    tracing::info!(
        target: "security", event = "auth.admin.agent_limit_read",
        actor = "admin_token", %user_id, selector = selector.kind(),
        ip = ip.map(tracing::field::display), "an operator read an owned-agent limit"
    );
    Ok(Json(answer).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExternalSubject {
    provider: String,
    issuer: String,
    subject: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EntraSubject {
    tenant_id: Uuid,
    object_id: Uuid,
}

/// The whole body of `request`, at most [`MAX_BODY_BYTES`].
async fn read_body(request: Request) -> Result<Bytes, AuthError> {
    to_bytes(request.into_body(), MAX_BODY_BYTES)
        .await
        .map_err(|_| invalid("expected a JSON object of at most 4 KiB"))
}

/// The one account the body of `request` names; any other field is refused.
async fn read_selector(request: Request) -> Result<UserSelector, AuthError> {
    serde_json::from_slice::<RevokeBody>(&read_body(request).await?)
        .map_err(|_| invalid("expected exactly one of user_id, handle, entra or external"))?
        .selector()
}

fn invalid(reason: &'static str) -> AuthError {
    AuthError::Invalid(Invalid {
        field: "body",
        reason,
    })
}

/// `POST /v1/admin/users/revoke-sessions` with exactly one of `{user_id}`, `{handle}`,
/// `{entra: {tenant_id, object_id}}`, `{external: {provider, issuer, subject}}`:
/// `{user_id, devices_revoked}`.
async fn revoke_sessions(
    State(admin): State<AdminApi>,
    request: Request,
) -> Result<Response, AuthError> {
    let ip = admin.admit(request.headers(), request.extensions()).await?;
    let selector = read_selector(request).await?;
    let user_id = admin.auth.find_user(&selector).await?;
    let revoked = admin.auth.revoke_user_sessions(user_id).await?;
    tracing::warn!(
        target: "security",
        event = "auth.admin.sessions_revoked",
        %user_id,
        devices = revoked,
        selector = selector.kind(),
        ip = ip.map(tracing::field::display),
        "an operator signed a user out of every device"
    );
    Ok(Json(json!({"user_id": user_id, "devices_revoked": revoked})).into_response())
}

/// An `external` selector that can name an identity: a provider id, an issuer of 1 to 256
/// and a subject of 1 to 128 characters.
fn external_selector(external: ExternalSubject) -> Result<UserSelector, AuthError> {
    let fits = |value: &str, most: usize| (1..=most).contains(&value.chars().count());
    if !is_provider_id(&external.provider)
        || !fits(&external.issuer, MAX_ISSUER_CHARS)
        || !fits(&external.subject, MAX_SUBJECT_CHARS)
    {
        return Err(invalid(
            "external needs a provider id, an issuer of 1 to 256 and a subject of 1 to 128 characters",
        ));
    }
    Ok(UserSelector::External {
        provider: external.provider,
        issuer: external.issuer,
        subject: external.subject,
    })
}

impl Auth {
    /// The account `selector` names; `UserNotFound` if none.
    pub async fn find_user(&self, selector: &UserSelector) -> Result<Uuid, AuthError> {
        let found: Option<Uuid> = match selector {
            UserSelector::Id(id) => {
                sqlx::query_scalar("SELECT user_id FROM auth.user_account WHERE user_id = $1")
                    .bind(id)
                    .fetch_optional(&self.pool)
                    .await?
            }
            UserSelector::Handle(handle) => {
                sqlx::query_scalar(
                    "SELECT user_id FROM auth.user_account WHERE handle = $1::citext",
                )
                .bind(handle)
                .fetch_optional(&self.pool)
                .await?
            }
            UserSelector::Entra {
                tenant_id,
                object_id,
            } => {
                sqlx::query_scalar(
                    "SELECT user_id FROM auth.external_identity \
                     WHERE provider = 'entra' AND issuer = $1 AND subject = $2",
                )
                .bind(tenant_id.to_string())
                .bind(object_id.to_string())
                .fetch_optional(&self.pool)
                .await?
            }
            UserSelector::External {
                provider,
                issuer,
                subject,
            } => {
                sqlx::query_scalar(
                    "SELECT user_id FROM auth.external_identity \
                     WHERE provider = $1 AND issuer = $2 AND subject = $3",
                )
                .bind(provider)
                .bind(issuer)
                .bind(subject)
                .fetch_optional(&self.pool)
                .await?
            }
        };
        found.ok_or(AuthError::UserNotFound)
    }
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Method, Request, StatusCode};
    use sqlx::PgPool;
    use tower::ServiceExt;

    use super::*;
    use crate::limits::MemoryCounter;
    use crate::service::SignIn;

    const PRIMARY: &str = "primary-admin-token-0123456789-abcdefghijkl";
    const SECONDARY: &str = "secondary-admin-token-0123456789-abcdefghij";

    fn router(secondary: Option<&str>) -> Router {
        // Never connected: the template routes do not touch the database.
        let pool = PgPool::connect_lazy("postgres://nobody:nothing@127.0.0.1:1/none").unwrap();
        let mut admin = AdminApi::new(
            crate::tests::service(pool, SignIn::default()),
            Limits::new(Arc::new(MemoryCounter::default())),
            PRIMARY,
        );
        if let Some(secondary) = secondary {
            admin = admin.with_secondary_token(secondary);
        }
        admin_router(admin)
    }

    async fn status(router: &Router, bearer: Option<&str>) -> StatusCode {
        let mut request = Request::builder()
            .method(Method::GET)
            .uri("/v1/admin/templates");
        if let Some(token) = bearer {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        router
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap()
            .status()
    }

    #[tokio::test]
    async fn admin_accepts_primary_and_secondary_tokens_and_refuses_others() {
        let overlap = router(Some(SECONDARY));
        // An admitted call reaches the template registry, which is absent here.
        assert_eq!(
            status(&overlap, Some(PRIMARY)).await,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            status(&overlap, Some(SECONDARY)).await,
            StatusCode::SERVICE_UNAVAILABLE
        );
        for refused in [Some("another-token"), Some(""), None] {
            assert_eq!(status(&overlap, refused).await, StatusCode::UNAUTHORIZED);
        }
        let single = router(None);
        assert_eq!(
            status(&single, Some(PRIMARY)).await,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            status(&single, Some(SECONDARY)).await,
            StatusCode::UNAUTHORIZED
        );
    }
}
