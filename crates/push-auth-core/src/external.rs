//! External accounts (spec 2026-10-19 Entra ID sign-in D5 to D8; pluggable identity D2,
//! D8): found by `(provider, issuer, subject)`, created on the first sign-in with
//! `user.verified` in the same transaction, never linked to an email/password account;
//! registration tokens bound to the identity; device sign-ins that renew the session.

use rand::RngCore;
use serde_json::Map;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::browser_sessions::SessionKind;
use crate::devices::{Tokens, lock_active_device};
use crate::entra::EntraIdentity;
use crate::error::AuthError;
use crate::identity::{
    ENTRA_PROVIDER, MAX_ISSUER_CHARS, MAX_SUBJECT_CHARS, Principal, informational, is_provider_id,
};
use crate::invitations::{claim_invitation, log_invited};
use crate::links::{LinkClaims, Purpose};
use crate::outbox::{self, Event};
use crate::rules;
use crate::service::{Auth, REGISTRATION_TOKEN_SECONDS, RegistrationToken, unix_now};

/// What an external sign-in without a device gives: the account and a registration token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalRegistration {
    pub user_id: Uuid,
    pub registration: RegistrationToken,
}

/// Plan 13A's name of [`ExternalRegistration`].
pub type EntraRegistration = ExternalRegistration;

/// What a sign-in brings for the account it may create; an existing account ignores it.
#[derive(Clone, Copy, Default)]
pub struct NewAccount<'a> {
    /// The handle asked for; without it a random `u…` handle is chosen.
    pub handle: Option<&'a str>,
    /// The one-time code of an invitation, which the `invite` policy needs.
    pub invitation_code: Option<&'a str>,
}

impl std::fmt::Debug for NewAccount<'_> {
    /// Says whether there is a code, never the code.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewAccount")
            .field("handle", &self.handle)
            .field("has_invitation_code", &self.invitation_code.is_some())
            .finish()
    }
}

/// An external account: the user and the identity row that names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ExternalAccount {
    user_id: Uuid,
    identity_id: Uuid,
}

/// Attempts at a free generated handle.
const HANDLE_ATTEMPTS: usize = 5;

impl Principal {
    /// The principal as the account store takes it, if it names `provider` and keeps the
    /// rules (spec D2): a provider id, an issuer of 1 to 256 and a subject of 1 to 128
    /// characters without control characters. A name or an address that is not
    /// informational is dropped.
    pub(crate) fn checked(&self, provider: &str) -> Option<Self> {
        let fits = |value: &str, most: usize| {
            let count = value.chars().count();
            (1..=most).contains(&count) && !value.chars().any(char::is_control)
        };
        let keeps = self.provider == provider
            && is_provider_id(&self.provider)
            && fits(&self.issuer, MAX_ISSUER_CHARS)
            && fits(&self.subject, MAX_SUBJECT_CHARS);
        keeps.then(|| Self {
            provider: self.provider.clone(),
            issuer: self.issuer.clone(),
            subject: self.subject.clone(),
            name: informational(self.name.as_deref()),
            email: informational(self.email.as_deref()),
            claims: self.claims.clone(),
        })
    }
}

impl Auth {
    /// `POST /v1/auth/{provider} {token}`: the account of `principal`, created on its first
    /// sign-in, and a registration token bound to the identity and to the end of the
    /// session it starts. `new_account` describes the account to create (it is ignored once
    /// the account exists). `Unauthorized` unless the principal's provider is offered and
    /// the principal keeps the rules. `entra-app` and `agent-key` are linked-only: an
    /// unlinked principal is refused before any account insertion. Under the `invite`
    /// policy a new account needs a waiting invitation and uses it up:
    /// `InvitationRequired` without a code, `InvitationInvalid` for any other code.
    pub async fn join_external(
        &self,
        principal: &Principal,
        new_account: NewAccount<'_>,
    ) -> Result<ExternalRegistration, AuthError> {
        let (principal, max_session) = self.offered(principal)?;
        let account = self.external_account(&principal, new_account).await?;
        let mut tx = self.pool.begin().await?;
        self.lock_enabled_account(&mut tx, account.user_id).await?;
        let now = unix_now();
        let token = self.link_signer().sign(&LinkClaims {
            sub: account.user_id,
            purpose: Purpose::Register,
            exp: now + REGISTRATION_TOKEN_SECONDS,
            email: None,
            pw: None,
            xid: Some(account.identity_id),
            sx: Some(now + max_session),
        });
        tx.commit().await?;
        Ok(ExternalRegistration {
            user_id: account.user_id,
            registration: RegistrationToken {
                token,
                expires_in_s: REGISTRATION_TOKEN_SECONDS,
            },
        })
    }

    /// `POST /v1/auth/{provider} {token, device_id}` for an active device of the account:
    /// a new session for it and new tokens; its earlier refresh tokens are revoked. A new
    /// person's account is made as in [`Auth::join_external`] and stays, although the
    /// answer is then `DeviceNotFound`.
    pub async fn join_external_device(
        &self,
        principal: &Principal,
        new_account: NewAccount<'_>,
        device_id: Uuid,
    ) -> Result<Tokens, AuthError> {
        self.join_external_device_as(principal, new_account, device_id, SessionKind::Ordinary)
            .await
    }

    /// [`Auth::join_external_device`] for a session of `kind`.
    pub(crate) async fn join_external_device_as(
        &self,
        principal: &Principal,
        new_account: NewAccount<'_>,
        device_id: Uuid,
        kind: SessionKind,
    ) -> Result<Tokens, AuthError> {
        let (principal, max_session) = self.offered(principal)?;
        let account = self.external_account(&principal, new_account).await?;
        let now = unix_now();
        let times = self.new_session(kind, now, Some(now + max_session))?;
        let mut tx = self.pool.begin().await?;
        self.lock_enabled_account(&mut tx, account.user_id).await?;
        // The account lock serializes disabling; the device lock orders token changes.
        let device = (account.user_id, device_id);
        kind.check_platform(&lock_active_device(&mut tx, device).await?)?;
        let tokens = self.start_session(&mut tx, device, times).await?;
        tx.commit().await?;
        Ok(tokens)
    }

    /// [`Auth::join_external`] without an invitation.
    pub async fn sign_in_external(
        &self,
        principal: &Principal,
        handle: Option<&str>,
    ) -> Result<ExternalRegistration, AuthError> {
        let new_account = NewAccount {
            handle,
            invitation_code: None,
        };
        self.join_external(principal, new_account).await
    }

    /// [`Auth::join_external_device`] without an invitation.
    pub async fn sign_in_external_device(
        &self,
        principal: &Principal,
        handle: Option<&str>,
        device_id: Uuid,
    ) -> Result<Tokens, AuthError> {
        let new_account = NewAccount {
            handle,
            invitation_code: None,
        };
        self.join_external_device(principal, new_account, device_id)
            .await
    }

    /// Plan 13A's entry point: [`Auth::sign_in_external`] for an Entra ID identity.
    pub async fn sign_in_entra(
        &self,
        identity: &EntraIdentity,
        handle: Option<&str>,
    ) -> Result<EntraRegistration, AuthError> {
        self.sign_in_external(&identity.principal(Map::new()), handle)
            .await
    }

    /// Plan 13A's entry point: [`Auth::sign_in_external_device`] for an Entra ID identity.
    pub async fn sign_in_entra_device(
        &self,
        identity: &EntraIdentity,
        handle: Option<&str>,
        device_id: Uuid,
    ) -> Result<Tokens, AuthError> {
        self.sign_in_external_device(&identity.principal(Map::new()), handle, device_id)
            .await
    }

    /// The checked principal and its provider's maximum session age in seconds;
    /// `Unauthorized` when the provider is not offered or the principal breaks the rules.
    fn offered(&self, principal: &Principal) -> Result<(Principal, i64), AuthError> {
        let authenticator = self
            .authenticator(&principal.provider)
            .ok_or(AuthError::Unauthorized)?;
        let principal = principal
            .checked(authenticator.provider())
            .ok_or(AuthError::Unauthorized)?;
        Ok((principal, authenticator.max_session().as_secs() as i64))
    }

    /// The account of `principal`, created if it has none. A concurrent first sign-in of
    /// the same identity may win the race once; then its account is the one.
    async fn external_account(
        &self,
        principal: &Principal,
        new_account: NewAccount<'_>,
    ) -> Result<ExternalAccount, AuthError> {
        for _ in 0..2 {
            if let Some(found) = self.find_external(principal).await? {
                return Ok(found);
            }
            if let Some(created) = self.create_external(principal, new_account).await? {
                return Ok(created);
            }
        }
        Err(gave_up(principal, "identity_conflict"))
    }

    /// The identity's account, recording this sign-in and the address the token carried.
    async fn find_external(
        &self,
        principal: &Principal,
    ) -> Result<Option<ExternalAccount>, AuthError> {
        let disabled: Option<bool> = sqlx::query_scalar(
            "SELECT a.disabled_at IS NOT NULL FROM auth.external_identity e \
             JOIN auth.user_account a USING (user_id) WHERE e.provider = $1 AND e.issuer = $2 AND e.subject = $3",
        ).bind(&principal.provider).bind(&principal.issuer).bind(&principal.subject)
            .fetch_optional(&self.pool).await?;
        if disabled == Some(true) {
            return Err(AuthError::SignInNotPermitted);
        }
        let row = sqlx::query(
            "UPDATE auth.external_identity SET last_sign_in_at = now(), email = $4 \
             WHERE provider = $1 AND issuer = $2 AND subject = $3 \
             RETURNING identity_id, user_id",
        )
        .bind(&principal.provider)
        .bind(&principal.issuer)
        .bind(&principal.subject)
        .bind(principal.email.as_deref())
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|row| ExternalAccount {
            identity_id: row.get(0),
            user_id: row.get(1),
        }))
    }

    /// A new account for `principal`; `None` if another sign-in created one meanwhile
    /// (this transaction is then rolled back, the account it made included).
    async fn create_external(
        &self,
        principal: &Principal,
        new_account: NewAccount<'_>,
    ) -> Result<Option<ExternalAccount>, AuthError> {
        // Agent identities must be bound by enrollment, never by a first sign-in. An unknown
        // key is no vouched-for identity at all: an invalid credential.
        if principal.provider == crate::identity::AGENT_KEY_PROVIDER {
            return Err(crate::identity::rejected(
                &principal.provider,
                "unenrolled_key",
            ));
        }
        if crate::identity::AGENT_PROVIDERS.contains(&principal.provider.as_str()) {
            return Err(crate::identity::not_permitted(principal));
        }
        let requested = new_account.handle.map(rules::handle).transpose()?;
        // Before the first write: a refusal for a missing code changes nothing.
        let code = self
            .join_policy()
            .required_code(new_account.invitation_code)?;
        let user_id = Uuid::now_v7();
        crate::agents::expire(&self.pool).await?;
        let mut tx = self.pool.begin().await?;
        insert_account(&mut tx, user_id, principal, requested.as_deref()).await?;
        let identity_id = Uuid::now_v7();
        // No conflict target: `tenant_id` has a unique key too (migration 0005). With only one
        // key named, two sign-ins that start together meet at the other, which is an error.
        let linked = sqlx::query(
            "INSERT INTO auth.external_identity \
             (identity_id, provider, issuer, subject, user_id, email) \
             VALUES ($1, $2, $3, $4, $5, $6) \
             ON CONFLICT DO NOTHING RETURNING 1",
        )
        .bind(identity_id)
        .bind(&principal.provider)
        .bind(&principal.issuer)
        .bind(&principal.subject)
        .bind(user_id)
        .bind(principal.email.as_deref())
        .fetch_optional(&mut *tx)
        .await?;
        if linked.is_none() {
            tx.rollback().await?;
            return Ok(None);
        }
        // An error drops the transaction: the account goes, the code stays waiting.
        let claimed = match code {
            Some(code) => Some(claim_invitation(&mut tx, code, user_id).await?),
            None => None,
        };
        outbox::write(&mut tx, &Event::UserVerified { user_id }).await?;
        tx.commit().await?;
        log_provisioned(principal, user_id);
        if let Some(claimed) = &claimed {
            log_invited(user_id, claimed);
        }
        Ok(Some(ExternalAccount {
            user_id,
            identity_id,
        }))
    }
}

/// Inserts the account row for `principal` in `tx`. A requested handle is tried once
/// (`HandleTaken` if it is taken); a generated one is retried `HANDLE_ATTEMPTS` times
/// (`Unavailable` if all are taken). Active from the start: `email_verified_at` is the
/// first sign-in (spec D5).
async fn insert_account(
    tx: &mut PgConnection,
    user_id: Uuid,
    principal: &Principal,
    requested: Option<&str>,
) -> Result<(), AuthError> {
    for _ in 0..HANDLE_ATTEMPTS {
        let candidate = requested.map_or_else(generated_handle, str::to_owned);
        let display_name = principal
            .name
            .as_deref()
            .and_then(|name| rules::display_name(name).ok())
            .unwrap_or_else(|| candidate.clone());
        let inserted = sqlx::query(
            "INSERT INTO auth.user_account \
             (user_id, email, handle, display_name, password_hash, email_verified_at) \
             VALUES ($1, NULL, $2, $3, NULL, now()) \
             ON CONFLICT (handle) DO NOTHING RETURNING 1",
        )
        .bind(user_id)
        .bind(&candidate)
        .bind(&display_name)
        .fetch_optional(&mut *tx)
        .await?;
        if inserted.is_some() {
            return Ok(());
        }
        if requested.is_some() {
            return Err(AuthError::HandleTaken);
        }
    }
    Err(gave_up(principal, "no_free_handle"))
}

/// The answer to a sign-in that used up its attempts, and the only line that says why. It
/// names the provider and nothing of the person.
fn gave_up(principal: &Principal, reason: &'static str) -> AuthError {
    tracing::warn!(
        target: "security",
        event = "auth.external.gave_up",
        provider = %principal.provider,
        reason,
        "a sign-in used up its attempts to find or create an account"
    );
    AuthError::Unavailable
}

/// The security line for a new account: Entra ID users and other external identities.
fn log_provisioned(principal: &Principal, user_id: Uuid) {
    if principal.provider == ENTRA_PROVIDER {
        tracing::info!(
            target: "security",
            event = "auth.entra.provisioned",
            %user_id,
            tenant = %principal.issuer,
            "an account was created for an Entra ID user"
        );
    } else {
        tracing::info!(
            target: "security",
            event = "auth.external.provisioned",
            %user_id,
            provider = %principal.provider,
            issuer = %principal.issuer,
            "an account was created for an external identity"
        );
    }
}

/// `u` and 10 random lower-case letters and digits: a valid handle nobody chose.
fn generated_handle() -> String {
    const ALPHABET: &[u8; 36] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut bytes = [0u8; 10];
    rand::rng().fill_bytes(&mut bytes);
    let mut handle = String::from("u");
    handle.extend(
        bytes
            .iter()
            .map(|byte| char::from(ALPHABET[usize::from(*byte) % ALPHABET.len()])),
    );
    handle
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn generated_handles_are_valid_and_differ() {
        let (first, second) = (generated_handle(), generated_handle());
        assert_eq!(rules::handle(&first).as_deref(), Ok(first.as_str()));
        assert_eq!(first.len(), 11);
        assert_ne!(first, second);
    }
}
