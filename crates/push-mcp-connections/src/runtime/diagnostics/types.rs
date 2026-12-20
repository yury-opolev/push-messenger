use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Discovery,
    AuthorizeOpened,
    Callback,
    TokenExchange,
    IdVerify,
    KeyWrite,
    FileWrite,
    Retire,
    Cleanup,
    IndexRead,
    RecordRead,
    Decrypt,
    BindingCheck,
    Refresh,
    ReSave,
    AdapterConnect,
    UpstreamRequest,
}

impl Stage {
    pub fn as_str(self) -> &'static str {
        const NAMES: &[(Stage, &str)] = &[
            (Stage::Discovery, "discovery"),
            (Stage::AuthorizeOpened, "authorize_opened"),
            (Stage::Callback, "callback"),
            (Stage::TokenExchange, "token_exchange"),
            (Stage::IdVerify, "id_verify"),
            (Stage::KeyWrite, "key_write"),
            (Stage::FileWrite, "file_write"),
            (Stage::Retire, "retire"),
            (Stage::Cleanup, "cleanup"),
            (Stage::IndexRead, "index_read"),
            (Stage::RecordRead, "record_read"),
            (Stage::Decrypt, "decrypt"),
            (Stage::BindingCheck, "binding_check"),
            (Stage::Refresh, "refresh"),
            (Stage::ReSave, "re_save"),
            (Stage::AdapterConnect, "adapter_connect"),
            (Stage::UpstreamRequest, "upstream_request"),
        ];
        NAMES
            .iter()
            .find_map(|(stage, text)| (*stage == self).then_some(*text))
            .unwrap_or("discovery")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Started,
    Ok,
    Failed,
    Cancelled,
    Refused,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Started => "started",
            Self::Ok => "ok",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Refused => "refused",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OAuthError {
    InvalidRequest,
    InvalidClient,
    InvalidGrant,
    UnauthorizedClient,
    UnsupportedGrantType,
    InvalidScope,
    InvalidTarget,
    AccessDenied,
    ServerError,
    TemporarilyUnavailable,
    InteractionRequired,
    LoginRequired,
    ConsentRequired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    Storage,
    SecureStoreUnavailable,
    SecureStoreWrite,
    SecureStoreDelete,
    InvalidCredential,
    BindingMismatch,
    Http,
    Transport,
    Identity,
    InvalidResponse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RejectedField {
    State,
    Code,
    Issuer,
    Redirect,
    Error,
    ErrorDescription,
    ErrorUri,
    Parameters,
    Resource,
    Binding,
    TokenType,
    ExpiresIn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Description {
    #[serde(rename = "The application cannot request a token for itself.")]
    TokenForSelf,
    #[serde(rename = "The request requires a client secret or client assertion.")]
    ClientCredentialRequired,
    #[serde(rename = "The request requires user interaction.")]
    UserInteractionRequired,
    #[serde(rename = "The user or administrator has not consented to the application.")]
    ConsentRequired,
}

impl Description {
    pub fn for_code(code: u32) -> Option<Self> {
        match code {
            90009 => Some(Self::TokenForSelf),
            7000218 => Some(Self::ClientCredentialRequired),
            50076 => Some(Self::UserInteractionRequired),
            65001 => Some(Self::ConsentRequired),
            _ => None,
        }
    }
}
