//! Web Push: messages that reach a browser while the web app is closed.
//!
//! [`encrypt`] seals a message so that only the subscribed browser can read it (RFC 8291),
//! and [`vapid`] signs the header that names this server to the push service (RFC 8292).

pub mod encrypt;
pub mod vapid;

#[cfg(test)]
mod testing;
