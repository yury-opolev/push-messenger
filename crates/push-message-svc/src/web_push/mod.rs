//! Web Push: messages that reach a browser while the web app is closed.
//!
//! [`encrypt`] seals a message so that only the subscribed browser can read it (RFC 8291),
//! and [`vapid`] signs the header that names this server to the push service (RFC 8292).
//!
//! [`who`] tells the device who calls or writes, in a form that only the device can read.
//!
//! [`courier`] finds the devices of a person and sends to them, and [`crew`] holds the limits for
//! that work. Calls have one of each, and messages have another.
//!
//! A user chooses the address of a subscription, so this server could be made to call a
//! machine it should not reach. Two guards stand against that. [`endpoint`] takes only names of
//! known push services and never an IP address. The client in [`send`] looks a name up and
//! connects only to its public addresses. With an egress [`proxy`], the client connects to that
//! alone, and the proxy has to refuse the addresses that are not public.

mod address;
pub(crate) mod counters;
pub(crate) mod courier;
pub(crate) mod crew;
pub mod encrypt;
pub mod endpoint;
pub(crate) mod names;
pub mod proxy;
mod resolver;
pub mod send;
pub(crate) mod target;
mod tokens;
pub mod vapid;
pub mod who;

#[cfg(test)]
pub(crate) mod testing;
