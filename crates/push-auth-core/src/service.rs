//! The auth operations (spec §5.1–§5.4), over the `auth` schema.
//!
//! Every change and the outbox event announcing it commit in one transaction. Password
//! hashing runs on blocking threads behind a [`HashGate`]: at most `hash_concurrency`
//! at a time, because each hash takes tens of milliseconds and 19 MiB of memory, and at
//! most `hash_queue` waiting, each for at most `hash_wait`, so a flood fails fast with a
//! retryable `unavailable`.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use push_credentials::ReloadableSecret;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::entra::EntraSignIn;
use crate::error::AuthError;
use crate::identity::{Admission, Authenticator};
use crate::links::{LinkClaims, LinkError, LinkSigner, Purpose, password_stamp};
use crate::outbox::{self, Email, Event, LINK_MINUTES};
use crate::password::{Checked, HashGate, Passwords};
use crate::rules;
use crate::tokens::AccessTokens;

/// How long a registration token is valid, in seconds (spec §5.1: 5 minutes).
pub const REGISTRATION_TOKEN_SECONDS: i64 = 5 * 60;
/// How long an email link is valid, in seconds (spec §5.1: 30 minutes).
pub const LINK_SECONDS: i64 = LINK_MINUTES as i64 * 60;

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

/// The substitutable parts of sign-in (spec D6): an external authenticator and an
/// admission.
#[derive(Debug, Clone, Default)]
struct Identity {
    entra_app: Option<crate::entra::EntraAppSignIn>,
    agent_key: Option<crate::agent_key::AgentKeySignIn>,
    external: Option<Arc<dyn Authenticator>>,
    admission: Option<Arc<dyn Admission>>,
}

/// The auth service.
#[derive(Debug, Clone)]
pub struct Auth {
    pub(crate) pool: PgPool,
    passwords: Arc<Passwords>,
    hashing: Arc<HashGate>,
    pub(crate) links: ReloadableSecret<LinkSigner>,
    pub(crate) tokens: ReloadableSecret<AccessTokens>,
    public_url: String,
    sign_in: SignIn,
    identity: Identity,
    pub(crate) agents_per_user: u32,
}

/// Seconds since the Unix epoch.
pub(crate) fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("the clock is after 1970")
        .as_secs() as i64
}

fn link_error(error: LinkError) -> AuthError {
    match error {
        LinkError::Expired => AuthError::LinkExpired,
        LinkError::Malformed | LinkError::Forged | LinkError::WrongPurpose => {
            AuthError::LinkInvalid
        }
    }
}

impl Auth {
    /// The service on `pool`, a pool of the migrated `push_auth` database.
    pub fn new(pool: PgPool, settings: Settings) -> Self {
        Self {
            pool,
            passwords: Arc::new(settings.passwords),
            hashing: Arc::new(HashGate::new(
                settings.hash_concurrency,
                settings.hash_queue,
                settings.hash_wait,
            )),
            links: ReloadableSecret::fixed(settings.links),
            tokens: ReloadableSecret::fixed(settings.tokens),
            public_url: settings.public_url.trim_end_matches('/').to_owned(),
            sign_in: SignIn::default(),
            identity: Identity::default(),
            agents_per_user: 2,
        }
    }

    /// The access-token issuer now, for the JWKS: a reloaded signing key takes effect at
    /// once.
    pub fn tokens(&self) -> Arc<AccessTokens> {
        self.tokens.current()
    }

    /// The link signer now.
    pub(crate) fn link_signer(&self) -> Arc<LinkSigner> {
        self.links.current()
    }

    /// The service issuing and checking access tokens with the current value of `tokens`,
    /// reloaded at run time, instead of `Settings::tokens`.
    pub fn with_reloadable_tokens(mut self, tokens: ReloadableSecret<AccessTokens>) -> Self {
        self.tokens = tokens;
        self
    }

    /// The service signing and checking links with the current value of `links`, reloaded
    /// at run time, instead of `Settings::links`.
    pub fn with_reloadable_links(mut self, links: ReloadableSecret<LinkSigner>) -> Self {
        self.links = links;
        self
    }

    /// The database pool, for readiness checks.
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// The service offering `sign_in` instead of email and password only.
    pub fn with_sign_in(mut self, sign_in: SignIn) -> Self {
        self.sign_in = sign_in;
        self
    }

    /// Whether email and password sign-in is offered.
    pub fn password_enabled(&self) -> bool {
        self.sign_in.password
    }

    /// The Entra ID token checker, when Entra ID sign-in is offered.
    pub fn entra(&self) -> Option<&EntraSignIn> {
        self.sign_in.entra.as_ref()
    }

    /// The service also offering `authenticator`'s sign-in at
    /// `/v1/auth/{its provider id}` (spec D6, D7).
    pub fn with_external(mut self, authenticator: Arc<dyn Authenticator>) -> Self {
        self.identity.external = Some(authenticator);
        self
    }

    /// Offers app-only sign-in for human-enrolled identities; never auto-provisions.
    pub fn with_entra_app(mut self, authenticator: crate::entra::EntraAppSignIn) -> Self {
        self.identity.entra_app = Some(authenticator);
        self
    }

    /// Offers agent key-pair sign-in for enrolled agents; never provisions an account.
    pub fn with_agent_key(mut self, authenticator: crate::agent_key::AgentKeySignIn) -> Self {
        self.identity.agent_key = Some(authenticator);
        self
    }

    /// Whether `agent-key` is offered.
    pub(crate) fn agent_key_offered(&self) -> bool {
        self.identity.agent_key.is_some()
    }

    /// Default maximum active and unexpired pending agents per human owner; zero
    /// disables enrollment deployment-wide, even when an owner has an override.
    pub fn with_agents_per_user(mut self, maximum: u32) -> Self {
        self.agents_per_user = maximum;
        self
    }

    pub(crate) fn app_tenants(&self) -> Option<&[Uuid]> {
        self.identity.entra_app.as_ref().map(|app| app.tenants())
    }

    /// The service asking `admission` before any account is found or created (spec D4).
    pub fn with_admission(mut self, admission: Arc<dyn Admission>) -> Self {
        self.identity.admission = Some(admission);
        self
    }

    /// Every authenticator offered, in this order: Entra ID, `entra-app`, `agent-key`, then
    /// the external one.
    pub fn authenticators(&self) -> Vec<Arc<dyn Authenticator>> {
        let mut offered: Vec<Arc<dyn Authenticator>> = Vec::new();
        if let Some(entra) = &self.sign_in.entra {
            offered.push(Arc::new(entra.clone()));
        }
        if let Some(app) = &self.identity.entra_app {
            offered.push(Arc::new(app.clone()));
        }
        if let Some(key) = &self.identity.agent_key {
            offered.push(Arc::new(key.clone()));
        }
        if let Some(external) = &self.identity.external {
            offered.push(external.clone());
        }
        offered
    }

    /// The authenticator of `provider`, if it is offered.
    pub fn authenticator(&self, provider: &str) -> Option<Arc<dyn Authenticator>> {
        self.authenticators()
            .into_iter()
            .find(|authenticator| authenticator.provider() == provider)
    }

    /// Whether `route` is the external authenticator's sign-in route, unless its provider
    /// id is `entra` (whose route keeps Entra ID's events).
    pub(crate) fn is_external_route(&self, route: &str) -> bool {
        (self.identity.entra_app.is_some() && route == "/v1/auth/entra-app")
            || self.identity.external.as_ref().is_some_and(|external| {
                external.provider() != crate::identity::ENTRA_PROVIDER
                    && route.strip_prefix("/v1/auth/") == Some(external.provider())
            })
    }

    /// The public base URL, without a trailing `/`.
    pub(crate) fn public_url(&self) -> &str {
        &self.public_url
    }

    /// Whether an external token validator checks the tokens of `provider`: only the
    /// built-in `entra` and `entra-app` can use one, never an external authenticator.
    pub(crate) fn external_validation(&self, provider: &str) -> bool {
        match provider {
            crate::identity::ENTRA_PROVIDER => self
                .sign_in
                .entra
                .as_ref()
                .is_some_and(EntraSignIn::uses_validator),
            crate::identity::ENTRA_APP_PROVIDER => self
                .identity
                .entra_app
                .as_ref()
                .is_some_and(crate::entra::EntraAppSignIn::uses_validator),
            _ => false,
        }
    }

    /// The admission every sign-in by token passes, if any.
    pub fn admission(&self) -> Option<&Arc<dyn Admission>> {
        self.identity.admission.as_ref()
    }

    // The permit moves into the blocking closure: a cancelled request must not free the
    // slot while its hash is still running.
    async fn hash(&self, password: String) -> Result<String, AuthError> {
        let permit = self
            .hashing
            .enter()
            .await
            .map_err(|_| AuthError::Unavailable)?;
        let passwords = Arc::clone(&self.passwords);
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            passwords.hash(&password)
        })
        .await
        .map_err(|_| AuthError::Unavailable)
    }

    /// Checks `password` against `stored`, or spends the same time when there is no
    /// account (`stored` is `None`), so both answers take equally long.
    pub(crate) async fn check_password(
        &self,
        password: String,
        stored: Option<String>,
    ) -> Result<Checked, AuthError> {
        let permit = self
            .hashing
            .enter()
            .await
            .map_err(|_| AuthError::Unavailable)?;
        let passwords = Arc::clone(&self.passwords);
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            match stored {
                Some(stored) => passwords.check(&password, &stored),
                None => {
                    passwords.check_nothing(&password);
                    Checked::Wrong
                }
            }
        })
        .await
        .map_err(|_| AuthError::Unavailable)
    }

    fn verify_link(&self, user_id: Uuid, email: &str, password_hash: &str) -> String {
        let token = self.link_signer().sign(&LinkClaims {
            sub: user_id,
            purpose: Purpose::Verify,
            exp: unix_now() + LINK_SECONDS,
            email: Some(email.to_owned()),
            pw: Some(password_stamp(password_hash)),
            xid: None,
            sx: None,
        });
        format!("{}/v1/auth/verify?token={token}", self.public_url)
    }

    /// Creates an unverified account and writes its verification email to the outbox
    /// (spec §5.2). The answer is the same, in the same time, whether or not the email
    /// has an account. An existing unverified account starts over: the new password,
    /// handle and display name replace the old ones and a new link is sent, which the
    /// links sent before cannot outlive (they bind the old password hash) — otherwise
    /// whoever signed up first with someone else's address would own the account that
    /// person verifies. A verified account changes nothing and gets an "account exists"
    /// email. A handle held by any account, this email's own included, is reported as
    /// taken (handles are public through lookup anyway), so that answer never depends on
    /// the email either.
    pub async fn signup(&self, signup: Signup) -> Result<(), AuthError> {
        let email = rules::email(&signup.email)?;
        let handle = rules::handle(&signup.handle)?;
        let display_name = rules::display_name(&signup.display_name)?;
        rules::password(&signup.password)?;
        // Hashed before anything else, whether or not the account will be created.
        let password_hash = self.hash(signup.password).await?;

        crate::agents::expire(&self.pool).await?;
        let mut tx = self.pool.begin().await?;
        let taken: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM auth.user_account WHERE handle = $1::citext)",
        )
        .bind(&handle)
        .fetch_one(&mut *tx)
        .await?;
        if taken {
            return Err(AuthError::HandleTaken);
        }
        // One statement for a new account and for a new start of an unverified one, so
        // concurrent signups for one address cannot both insert. A verified account does
        // not match the WHERE, and no row comes back. A new start also restarts the
        // account's clock: the worker deletes accounts left unverified for long.
        let upserted = sqlx::query(
            "INSERT INTO auth.user_account (user_id, email, handle, display_name, password_hash) \
             VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT (email) DO UPDATE SET handle = EXCLUDED.handle, \
             display_name = EXCLUDED.display_name, password_hash = EXCLUDED.password_hash, \
             created_at = now() \
             WHERE auth.user_account.email_verified_at IS NULL \
             RETURNING user_id, email::text",
        )
        .bind(Uuid::now_v7())
        .bind(&email)
        .bind(&handle)
        .bind(&display_name)
        .bind(&password_hash)
        .fetch_optional(&mut *tx)
        .await;
        let upserted = match upserted {
            Ok(row) => row,
            Err(error) if is_violation(&error, "user_account_handle_key") => {
                return Err(AuthError::HandleTaken);
            }
            Err(error) => return Err(error.into()),
        };
        let event = match upserted {
            Some(account) => {
                let user_id: Uuid = account.get(0);
                let to: String = account.get(1);
                Event::EmailSend {
                    user_id,
                    email: Email::VerifyEmail {
                        link: self.verify_link(user_id, &to, &password_hash),
                        handle,
                    },
                    to,
                }
            }
            None => {
                let existing = sqlx::query(
                    "SELECT user_id, email::text, handle::text \
                     FROM auth.user_account WHERE email = $1::citext",
                )
                .bind(&email)
                .fetch_one(&mut *tx)
                .await?;
                Event::EmailSend {
                    user_id: existing.get(0),
                    to: existing.get(1),
                    email: Email::AccountExists {
                        handle: existing.get(2),
                    },
                }
            }
        };
        outbox::write(&mut tx, &event).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Opens a verification link: marks the email verified and writes `user.verified`
    /// (spec §5.2). Opening it again changes nothing. It never signs the user in.
    pub async fn verify_email(&self, token: &str) -> Result<(), AuthError> {
        let claims = self
            .link_signer()
            .verify(token, Purpose::Verify, unix_now())
            .map_err(link_error)?;
        let (Some(email), Some(stamp)) = (claims.email, claims.pw) else {
            return Err(AuthError::LinkInvalid);
        };
        let mut tx = self.pool.begin().await?;
        // The link binds the address it was sent to and the password hash of that moment:
        // a link for an old address of the account (after a future email change), or one
        // sent before a new signup replaced the password, verifies nothing.
        let account = sqlx::query(
            "SELECT password_hash, email_verified_at IS NOT NULL FROM auth.user_account \
             WHERE user_id = $1 AND email = $2::citext FOR UPDATE",
        )
        .bind(claims.sub)
        .bind(&email)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(account) = account else {
            return Err(AuthError::LinkInvalid);
        };
        let password_hash: String = account.get(0);
        if password_stamp(&password_hash) != stamp {
            return Err(AuthError::LinkInvalid);
        }
        if account.get::<bool, _>(1) {
            return Ok(());
        }
        sqlx::query("UPDATE auth.user_account SET email_verified_at = now() WHERE user_id = $1")
            .bind(claims.sub)
            .execute(&mut *tx)
            .await?;
        outbox::write(
            &mut tx,
            &Event::UserVerified {
                user_id: claims.sub,
            },
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Sends the verification email again if `email` has an unverified account. The
    /// answer is the same either way.
    pub async fn resend_verification(&self, email: &str) -> Result<(), AuthError> {
        let email = rules::email(email)?;
        let mut tx = self.pool.begin().await?;
        let account = sqlx::query(
            "SELECT user_id, email::text, handle::text, password_hash FROM auth.user_account \
             WHERE email = $1::citext AND email_verified_at IS NULL",
        )
        .bind(&email)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(account) = account {
            let user_id: Uuid = account.get(0);
            let to: String = account.get(1);
            let password_hash: String = account.get(3);
            let event = Event::EmailSend {
                user_id,
                email: Email::VerifyEmail {
                    link: self.verify_link(user_id, &to, &password_hash),
                    handle: account.get(2),
                },
                to,
            };
            outbox::write(&mut tx, &event).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Checks an email and password; the account's id and current password hash if they
    /// match and the email is verified. An unknown email and a wrong password are the
    /// same error and take the same time. A hash made with outdated parameters is
    /// replaced.
    pub(crate) async fn sign_in(
        &self,
        email: &str,
        password: &str,
    ) -> Result<(Uuid, String), AuthError> {
        let Ok(email) = rules::email(email) else {
            return Err(AuthError::InvalidCredentials);
        };
        let account = sqlx::query(
            "SELECT user_id, password_hash, email_verified_at IS NOT NULL \
             FROM auth.user_account WHERE email = $1::citext",
        )
        .bind(&email)
        .fetch_optional(&self.pool)
        .await?;
        // An account without a password (Entra ID) has no address either, so the email
        // never finds it; NULL is read safely all the same.
        let stored: Option<String> = account
            .as_ref()
            .and_then(|row| row.get::<Option<String>, _>(1));
        let checked = self
            .check_password(password.to_owned(), stored.clone())
            .await?;
        let (Some(account), Some(stored), Checked::Right { rehash }) = (account, stored, checked)
        else {
            return Err(AuthError::InvalidCredentials);
        };
        let user_id: Uuid = account.get(0);
        // Before any rehash: a new hash changes `pw` and would void pending links.
        if !account.get::<bool, _>(2) {
            return Err(AuthError::EmailNotVerified);
        }
        let mut current = stored;
        if rehash {
            let new_hash = self.hash(password.to_owned()).await?;
            // Only if the password did not change meanwhile.
            let replaced = sqlx::query(
                "UPDATE auth.user_account SET password_hash = $3 \
                 WHERE user_id = $1 AND password_hash = $2",
            )
            .bind(user_id)
            .bind(&current)
            .bind(&new_hash)
            .execute(&self.pool)
            .await?;
            if replaced.rows_affected() == 1 {
                current = new_hash;
            }
        }
        Ok((user_id, current))
    }

    /// `POST /v1/auth/login {email, password}`: a registration token, which can only
    /// register a device (spec §5.3). It binds the password hash, so a password reset
    /// makes it worthless.
    pub async fn login(&self, email: &str, password: &str) -> Result<RegistrationToken, AuthError> {
        let (user_id, password_hash) = self.sign_in(email, password).await?;
        let token = self.link_signer().sign(&LinkClaims {
            sub: user_id,
            purpose: Purpose::Register,
            exp: unix_now() + REGISTRATION_TOKEN_SECONDS,
            email: None,
            pw: Some(password_stamp(&password_hash)),
            xid: None,
            sx: None,
        });
        Ok(RegistrationToken {
            token,
            expires_in_s: REGISTRATION_TOKEN_SECONDS,
        })
    }

    /// Writes a password-reset email if `email` has an account (spec §5.4). The link
    /// binds a fingerprint of the current password hash. The answer is the same either
    /// way.
    pub async fn forgot_password(&self, email: &str) -> Result<(), AuthError> {
        let email = rules::email(email)?;
        let mut tx = self.pool.begin().await?;
        let account = sqlx::query(
            "SELECT user_id, email::text, password_hash FROM auth.user_account WHERE email = $1::citext",
        )
        .bind(&email)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(account) = account {
            let user_id: Uuid = account.get(0);
            let token = self.link_signer().sign(&LinkClaims {
                sub: user_id,
                purpose: Purpose::Reset,
                exp: unix_now() + LINK_SECONDS,
                email: None,
                pw: Some(password_stamp(account.get(2))),
                xid: None,
                sx: None,
            });
            let link = format!("{}/v1/auth/password/reset?token={token}", self.public_url);
            let event = Event::EmailSend {
                user_id,
                to: account.get(1),
                email: Email::ResetPassword { link },
            };
            outbox::write(&mut tx, &event).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Opens a reset link: sets the new password, revokes every refresh token of the
    /// account and writes `user.password_reset`, on which every device is kicked
    /// (spec §5.4). Setting the password changes the stamp, so the link works once. The
    /// link reached the address, so the email counts as verified from now on; if it was
    /// not, `user.verified` is written too. Returns the user's id.
    pub async fn reset_password(&self, token: &str, password: &str) -> Result<Uuid, AuthError> {
        let claims = self
            .link_signer()
            .verify(token, Purpose::Reset, unix_now())
            .map_err(link_error)?;
        rules::password(password)?;
        let new_hash = self.hash(password.to_owned()).await?;
        let mut tx = self.pool.begin().await?;
        let account = sqlx::query(
            "SELECT password_hash, email_verified_at IS NULL FROM auth.user_account \
             WHERE user_id = $1 FOR UPDATE",
        )
        .bind(claims.sub)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(account) = account else {
            return Err(AuthError::LinkInvalid);
        };
        let current: Option<String> = account.get(0);
        let matches = match (&claims.pw, &current) {
            (Some(stamp), Some(current)) => *stamp == password_stamp(current),
            _ => false,
        };
        if !matches {
            return Err(AuthError::LinkInvalid);
        }
        // The clock that sets the access tokens' `iat`: auth-svc (in `authenticate`) and
        // message-svc refuse every token issued no later than this second, and only those.
        let reset_at = unix_now();
        sqlx::query(
            "UPDATE auth.user_account SET password_hash = $2, \
             email_verified_at = coalesce(email_verified_at, now()), \
             password_reset_at = greatest(password_reset_at, $3) WHERE user_id = $1",
        )
        .bind(claims.sub)
        .bind(&new_hash)
        .bind(reset_at)
        .execute(&mut *tx)
        .await?;
        // Device rows first, in a fixed order, like every other change to a device's tokens.
        sqlx::query(
            "SELECT device_id FROM auth.device WHERE user_id = $1 AND revoked_at IS NULL \
             ORDER BY device_id FOR UPDATE",
        )
        .bind(claims.sub)
        .fetch_all(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE auth.refresh_token SET revoked_at = now() WHERE revoked_at IS NULL \
             AND device_id IN (SELECT device_id FROM auth.device WHERE user_id = $1)",
        )
        .bind(claims.sub)
        .execute(&mut *tx)
        .await?;
        if account.get::<bool, _>(1) {
            outbox::write(
                &mut tx,
                &Event::UserVerified {
                    user_id: claims.sub,
                },
            )
            .await?;
        }
        // The clock that sets the access tokens' `iat`: message-svc refuses every token
        // issued no later than this second, and only those.
        outbox::write(
            &mut tx,
            &Event::UserPasswordReset {
                user_id: claims.sub,
                reset_at,
            },
        )
        .await?;
        tx.commit().await?;
        Ok(claims.sub)
    }
}

/// Whether `error` violates the constraint `name`.
pub(crate) fn is_violation(error: &sqlx::Error, name: &str) -> bool {
    error
        .as_database_error()
        .and_then(|database| database.constraint())
        == Some(name)
}
