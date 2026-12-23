//! Web Push: messages that reach a browser while the web app is closed.
//!
//! [`encrypt`] seals a message so that only the subscribed browser can read it (RFC 8291),
//! and [`vapid`] signs the header that names this server to the push service (RFC 8292).
//!
//! [`who`] tells the device who calls, in a form that only the device can read.
//!
//! A user chooses the address of a subscription, so this server could be made to call a
//! machine it should not reach. [`endpoint`] takes only addresses of known push services, and
//! the client in [`send`] connects only to public addresses.

mod address;
pub mod encrypt;
pub mod endpoint;
mod resolver;
pub mod send;
pub mod vapid;
pub mod who;

#[cfg(test)]
mod testing;
