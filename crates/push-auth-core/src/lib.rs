//! push-auth: the auth service of push-messenger (spec §2, §5).
//!
//! It owns the `auth` schema in its own database (`push_auth`): accounts, devices and
//! refresh tokens, plus an outbox of events for the other services, written in the same
//! transaction as each change. Whose profiles a caller may see it asks message-svc, which
//! knows the contacts and conversations (spec §5.5).

pub mod admin;
mod admin_view;
mod agent_deletion;
pub mod agent_key;
mod agent_view;
mod agents;
pub mod api;
mod audit;
mod audit_rules;
mod browser_sessions;
mod call_routes;
pub mod calls;
mod computers;
mod config;
mod contact_pauses;
mod db;
mod devices;
mod directory;
pub mod entra;
mod error;
mod error_codes;
mod external;
mod ice_servers;
pub mod identity;
mod invitation_routes;
pub mod invitations;
mod join_policy;
pub mod limits;
pub mod links;
pub mod oidc;
pub mod outbox;
mod own_profile;
mod owner_inbound;
mod owner_routes;
pub mod owners;
pub mod password;
mod people;
mod profiles;
mod push_routes;
pub mod push_subscriptions;
pub mod rules;
mod secrets;
mod server;
mod service;
mod session_routes;
mod sign_in;
mod signing_keys;
mod startup;
pub mod stops;
pub mod templates;
pub mod tokens;
pub mod turn;

pub use admin::{AdminApi, UserSelector, admin_router};
pub use agent_key::{AgentKeySettings, AgentKeySignIn};
/// The attribute an [`Authenticator`] or `Admission` implementation needs, so a binary of
/// one's own uses the same version.
pub use async_trait::async_trait;
pub use browser_sessions::{BrowserSessions, MAX_IDLE_HOURS, MAX_LONGEST_HOURS};
pub use calls::{CallLog, GrpcCalls, NoCalls};
pub use config::{Config, ConfigError, MigrateConfig};
pub use contact_pauses::{ContactPauses, GrpcContactPauses, NoContactPauses};
pub use db::{
    MIGRATOR, grant_worker_access, grant_worker_access_on, is_role_name, migrate_database,
};
pub use devices::{
    Caller, DeviceInfo, MAX_ACTIVE_DEVICES, REFRESH_GRACE, REFRESH_REPEAT_WINDOW, Tokens,
};
pub use directory::{Directory, GrpcDirectory, NoDirectory};
pub use error::AuthError;
pub use external::{EntraRegistration, ExternalRegistration, NewAccount};
pub use identity::{
    AGENT_KEY_PROVIDER, Admission, AdmissionDecision, AuthenticationError, Authenticator,
    ENTRA_PROVIDER, Principal, RequestMeta,
};
pub use join_policy::JoinPolicy;
pub use owners::{AgentOwnerApi, GrpcAgentOwners, NoAgentOwners};
pub use profiles::{OwnProfile, PublicProfile};
pub use push_subscriptions::{GrpcPushSubscriptions, NoPushSubscriptions, PushSubscriptions};
pub use server::{Overrides, init_logging, migrate, serve, serve_with, terminated};
pub use service::{
    Auth, LINK_SECONDS, REGISTRATION_TOKEN_SECONDS, RegistrationToken, Settings, SignIn, Signup,
};
pub use stops::AgentStopApi;
pub use templates::{GrpcTemplates, NoTemplates, TemplateRegistry};

#[cfg(test)]
mod tests;
