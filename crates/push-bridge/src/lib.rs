//! The agent bridge: reaches a local AI coding agent from push-messenger as a private
//! agent contact. A backend-independent core drives a small [`backend::Backend`] trait;
//! Coda is the first backend; [`echo`] is a deterministic test agent.

pub mod actions;
pub mod agent_client;
pub mod attach;
pub mod backend;
pub mod backoff;
pub mod bridge_options;
pub mod cards;
pub mod claude;
pub mod coda;
pub mod commands;
pub mod computer;
pub mod config;
pub mod control;
pub mod core;
pub mod echo;
pub mod enroll_code;
pub mod exe;
pub mod files;
pub mod folders;
pub mod forward;
pub mod images;
pub mod logging;
pub mod mask;
pub mod messenger;
pub mod mode_setting;
pub mod own_agent_setting;
pub mod peek;
mod private;
pub mod recorded;
pub mod render;
pub mod rich_body;
pub mod session_name;
pub mod setup;
pub mod signer;
pub mod state;
pub mod status_lines;
pub mod test_backend;
pub mod tools;
pub mod trail;
pub mod unhandled;
pub mod voice;
pub mod whole_file;
mod writer;

#[cfg(test)]
pub(crate) mod test_dir;
#[cfg(test)]
pub(crate) mod test_logs;
