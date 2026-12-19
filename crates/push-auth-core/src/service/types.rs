//! The plain types the service is built from and takes: its settings, a signup, a
//! registration token and the sign-in methods on offer.

use std::time::Duration;

use crate::entra::EntraSignIn;
use crate::links::LinkSigner;
use crate::password::Passwords;
use crate::tokens::AccessTokens;

/// What the service is built from.
#[derive(Debug, Clone)]
pub struct Settings {
    /// The public base URL that email links start with, such as
    /// `https://api.example.com`; never taken from a request's `Host` header.
    pub public_url: String,
    pub passwords: Passwords,
    pub links: LinkSigner,
    pub tokens: AccessTokens,
    /// Most password hashes computed at once.
    pub hash_concurrency: usize,
    /// Most requests waiting for a hash slot; more are refused at once.
    pub hash_queue: usize,
    /// Longest wait for a hash slot.
    pub hash_wait: Duration,
}

/// A new account.
#[derive(Debug, Clone)]
pub struct Signup {
    pub email: String,
    pub password: String,
    pub handle: String,
    pub display_name: String,
}

/// Proof that an account may register one device (spec §5.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistrationToken {
    pub token: String,
    pub expires_in_s: i64,
}

/// Which ways to sign in the service offers (spec 2026-10-19 D9).
#[derive(Debug, Clone)]
pub struct SignIn {
    /// Email and password: signup, links, login.
    pub password: bool,
    /// Microsoft Entra ID, with its token checker.
    pub entra: Option<EntraSignIn>,
}

impl Default for SignIn {
    /// Email and password only: today's behaviour.
    fn default() -> Self {
        Self {
            password: true,
            entra: None,
        }
    }
}
