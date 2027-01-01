//! push-gateway: terminates client WebSockets (spec §2). It decodes frames, forwards them
//! to message-svc over gRPC, and pushes new entries to connected devices when Redis rings
//! their user's channel. It holds no database credentials and no business rules.

mod activity;
mod attachments;
mod call_frame;
mod config;
mod connection_log;
mod drain;
mod fallback;
mod hub;
mod limits;
mod limits_config;
mod offer;
mod presence;
mod reactions;
mod receipts;
mod server;
mod session;
mod socket;
mod tokens;

pub use activity::{ACTIVITY_TTL, ActivityLimiter};
pub use config::{Config, ConfigError};
pub use hub::{Hub, Membership, Signal};
pub use limits::{
    Action, Counter, FrameBudget, Limit, Limits, Outcome, RedisCounter, Refused, Scope, Subject,
};
pub use limits_config::LimitsConfig;
pub use server::{init_logging, log_filter, serve, terminated};
pub use session::{RetryDelay, Session, Step};
pub use tokens::{Claims, LEEWAY, REFETCH_INTERVAL, TokenError, Verifier};
