//! The agents of a computer's sessions: each session reference is one agent of the computer's
//! owner. Its identity is the computer and a hash of the reference.

use std::collections::BTreeSet;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Utc};
use rand::RngCore;
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use uuid::Uuid;

use super::ComputerSettings;
use super::life::{ComputerState, KeyedComputer, lock_owner, sign_out_sessions, tell_owner};
use crate::Auth;
use crate::agent_key::computer::Purpose;
use crate::devices::revoke_devices;
use crate::error::AuthError;
use crate::links::{LinkClaims, Purpose as LinkPurpose};
use crate::outbox::{self, Event};
use crate::rules;
use crate::service::{REGISTRATION_TOKEN_SECONDS, RegistrationToken, unix_now};
use crate::signed_out::last_sign_out;
use crate::tokens::ACCESS_TOKEN_TTL;

/// The provider of a session agent's identity. No sign-in has it: the id is a reserved one.
pub(crate) const SESSION_PROVIDER: &str = "session";

/// How much later than the end of its access token a device may renew.
const RENEWAL_MARGIN: Duration = Duration::from_secs(5 * 60);

/// Attempts at a free handle.
const HANDLE_ATTEMPTS: usize = 5;

/// The agent of a session, and the token that registers its device. No Debug: it holds the
/// token.
pub(crate) struct SessionAgent {
    pub user_id: Uuid,
    pub registration: RegistrationToken,
    pub created: bool,
}

/// An agent that a session has already.
#[derive(sqlx::FromRow)]
struct Found {
    user_id: Uuid,
    identity_id: Uuid,
    is_archived: bool,
}

impl Auth {
    /// The agent of the session that `token` names, made on the first call. It is safe to call
    /// again: the owner's lock puts calls for one session in a row.
    pub(crate) async fn open_session(
        &self,
        token: &str,
        display_name: &str,
    ) -> Result<SessionAgent, AuthError> {
        let name = rules::display_name(display_name)?;
        let settings = self.computer_settings()?;
        let is_session = |purpose: &Purpose| matches!(purpose, Purpose::Session(_));
        let assertion = self.use_assertion_for(token, is_session).await?;
        let Purpose::Session(reference) = &assertion.purpose else {
            return Err(AuthError::TokenInvalid);
        };
        let subject = URL_SAFE_NO_PAD.encode(Sha256::digest(reference.as_bytes()));
        let mut tx = self.pool.begin().await?;
        let computer = self
            .lock_usable_computer(&mut tx, &assertion.thumbprint)
            .await?;
        let found = find_session(&mut tx, computer.computer_id, &subject).await?;
        if found.as_ref().is_none_or(|found| found.is_archived) {
            check_room(&mut tx, computer.owner, settings.open_sessions).await?;
        }
        let (user_id, identity_id) = match &found {
            Some(found) => (found.user_id, found.identity_id),
            None => {
                check_pace(&mut tx, computer.owner, settings.new_sessions_per_hour).await?;
                create_session(&mut tx, &computer, (&subject, &name)).await?
            }
        };
        record_use(&mut tx, computer.computer_id, user_id).await?;
        bring_back(&mut tx, user_id).await?;
        if found.is_none() {
            tell_owner(&mut tx, computer.owner).await?;
        }
        let signed_out_at = last_sign_out(&mut tx, user_id).await?;
        tx.commit().await?;
        let created = found.is_none();
        if created {
            log_created(user_id, &computer);
        }
        let registration =
            self.session_registration(settings, (user_id, identity_id), signed_out_at);
        Ok(SessionAgent {
            user_id,
            registration,
            created,
        })
    }

    fn session_registration(
        &self,
        settings: &ComputerSettings,
        (user_id, identity_id): (Uuid, Uuid),
        signed_out_at: i64,
    ) -> RegistrationToken {
        let now = unix_now();
        let token = self.link_signer().sign(&LinkClaims {
            sub: user_id,
            purpose: LinkPurpose::Register,
            exp: now + REGISTRATION_TOKEN_SECONDS,
            email: None,
            pw: None,
            xid: Some(identity_id),
            sx: Some(now + settings.max_session.as_secs() as i64),
            so: Some(signed_out_at),
        });
        RegistrationToken {
            token,
            expires_in_s: REGISTRATION_TOKEN_SECONDS,
        }
    }

    /// Locks the owner of the computer with this key. Refuses an owner who may not sign in, and a
    /// computer that is over.
    async fn lock_usable_computer(
        &self,
        connection: &mut PgConnection,
        key: &str,
    ) -> Result<KeyedComputer, AuthError> {
        let owner = self.computer_with_key(connection, key).await?.owner;
        let may_sign_in: bool = sqlx::query_scalar(
            "SELECT disabled_at IS NULL AND ($2 OR password_hash IS NULL) \
             FROM auth.user_account WHERE user_id = $1 FOR UPDATE",
        )
        .bind(owner)
        .bind(self.password_enabled())
        .fetch_one(&mut *connection)
        .await?;
        if !may_sign_in {
            return Err(AuthError::SignInNotPermitted);
        }
        // Read again under the lock: the computer may have ended, or changed hands, meanwhile.
        let computer = self.computer_with_key(connection, key).await?;
        if computer.owner != owner {
            return Err(AuthError::ComputerDisconnected);
        }
        check_usable(computer.state)?;
        Ok(computer)
    }

    /// Why this account may not go on: it is a session agent whose computer is over. None for
    /// every other account. The caller has locked the account.
    pub(crate) async fn session_refusal(
        &self,
        connection: &mut PgConnection,
        account: Uuid,
    ) -> Result<Option<AuthError>, AuthError> {
        let is_session: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM auth.session_agent WHERE user_id = $1)",
        )
        .bind(account)
        .fetch_one(&mut *connection)
        .await?;
        if !is_session {
            return Ok(None);
        }
        let state = match self.computer_settings() {
            Ok(settings) => {
                let is_password_on = self.password_enabled();
                settings
                    .state_of_session(connection, account, is_password_on)
                    .await?
            }
            Err(_) => None,
        };
        Ok(match state {
            Some(state) => check_usable(state).err(),
            None => Some(AuthError::SignInNotPermitted),
        })
    }

    /// Archives the session agents that were offline too long, and returns how many. A device
    /// renews its token while it is connected, so the last renewal says when it was here.
    pub(crate) async fn archive_idle_sessions(&self) -> Result<u64, AuthError> {
        let days = self.computer_settings()?.archive_days;
        let mut tx = self.pool.begin().await?;
        let archived: Vec<(Uuid, Uuid, DateTime<Utc>)> = sqlx::query_as(
            "UPDATE auth.session_agent s SET archived_at = clock_timestamp() FROM auth.user_account a \
             WHERE a.user_id = s.user_id AND s.archived_at IS NULL \
             AND greatest(s.created_at, s.woken_at, (SELECT max(d.last_seen_at) FROM auth.device d \
             WHERE d.user_id = s.user_id)) <= now() - make_interval(days => $1) \
             RETURNING s.user_id, a.owner_user_id, s.archived_at",
        )
        .bind(i32::from(days))
        .fetch_all(&mut *tx)
        .await?;
        let mut owners = BTreeSet::new();
        for (user_id, owner_user_id, archived_at) in &archived {
            let event = Event::SessionArchived {
                user_id: *user_id,
                owner_user_id: *owner_user_id,
                archived: true,
                changed_at: *archived_at,
            };
            outbox::write(&mut tx, &event).await?;
            owners.insert(*owner_user_id);
        }
        for owner in owners {
            tell_owner(&mut tx, owner).await?;
        }
        tx.commit().await?;
        Ok(archived.len() as u64)
    }

    /// Signs out the sessions of owners who stayed away too long, and returns on how many
    /// computers. The refresh of each session finds that too; this one closes the connections
    /// of those that do not ask.
    pub(crate) async fn sign_out_stale_sessions(&self) -> Result<u64, AuthError> {
        let settings = self.computer_settings()?;
        let stale = settings.computers_without_owner(&self.pool).await?;
        let mut signed_out = 0;
        for (computer, owner) in &stale {
            let mut tx = self.pool.begin().await?;
            lock_owner(&mut tx, *owner).await?;
            // The owner may have signed in meanwhile.
            if settings.is_owner_away(&mut tx, *owner).await? {
                sign_out_sessions(&mut tx, &[*computer]).await?;
                signed_out += 1;
            }
            tx.commit().await?;
        }
        Ok(signed_out)
    }
}

fn check_usable(state: ComputerState) -> Result<(), AuthError> {
    match state {
        ComputerState::Connected => Ok(()),
        ComputerState::OwnerSignInNeeded => Err(AuthError::OwnerSignInNeeded),
        ComputerState::Expired => Err(AuthError::ComputerExpired),
        ComputerState::Disconnected => Err(AuthError::ComputerDisconnected),
        ComputerState::ApprovalNeeded => Err(AuthError::ApprovalNeeded),
    }
}

async fn find_session(
    connection: &mut PgConnection,
    computer: Uuid,
    subject: &str,
) -> Result<Option<Found>, AuthError> {
    Ok(sqlx::query_as(
        "SELECT i.user_id, i.identity_id, s.archived_at IS NOT NULL AS is_archived \
         FROM auth.external_identity i JOIN auth.session_agent s USING (user_id) \
         WHERE i.provider = $1 AND i.issuer = $2 AND i.subject = $3",
    )
    .bind(SESSION_PROVIDER)
    .bind(computer.to_string())
    .bind(subject)
    .fetch_optional(connection)
    .await?)
}

/// Refuses one more open session when the owner has the most allowed. The owner is locked.
async fn check_room(
    connection: &mut PgConnection,
    owner: Uuid,
    limit: u16,
) -> Result<(), AuthError> {
    let open: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM auth.session_agent s JOIN auth.user_account a USING (user_id) \
         WHERE a.owner_user_id = $1 AND a.disabled_at IS NULL AND s.archived_at IS NULL",
    )
    .bind(owner)
    .fetch_one(connection)
    .await?;
    if open >= i64::from(limit) {
        return Err(AuthError::SessionLimit);
    }
    Ok(())
}

/// Refuses one more new session in this hour. Deleted ones count, or deleting would get round
/// it.
async fn check_pace(
    connection: &mut PgConnection,
    owner: Uuid,
    limit: u16,
) -> Result<(), AuthError> {
    let new: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM auth.session_agent s JOIN auth.user_account a USING (user_id) \
         WHERE a.owner_user_id = $1 AND s.created_at > now() - interval '1 hour'",
    )
    .bind(owner)
    .fetch_one(connection)
    .await?;
    if new >= i64::from(limit) {
        return Err(AuthError::SessionLimit);
    }
    Ok(())
}

/// Makes the agent and returns its account and its identity.
async fn create_session(
    connection: &mut PgConnection,
    computer: &KeyedComputer,
    (subject, name): (&str, &str),
) -> Result<(Uuid, Uuid), AuthError> {
    let user_id = insert_agent(&mut *connection, computer.owner, name).await?;
    let identity_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO auth.external_identity (identity_id, provider, issuer, subject, user_id) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(identity_id)
    .bind(SESSION_PROVIDER)
    .bind(computer.computer_id.to_string())
    .bind(subject)
    .bind(user_id)
    .execute(&mut *connection)
    .await?;
    sqlx::query("INSERT INTO auth.session_agent (user_id, computer_id) VALUES ($1, $2)")
        .bind(user_id)
        .bind(computer.computer_id)
        .execute(&mut *connection)
        .await?;
    let event = Event::SessionAgentEnrolled {
        user_id,
        owner_user_id: computer.owner,
        computer_id: computer.computer_id,
    };
    outbox::write(connection, &event).await?;
    Ok((user_id, identity_id))
}

/// Tells the owner's devices that this agent changed, if it is one of a session.
pub(crate) async fn tell_of_session(
    connection: &mut PgConnection,
    (agent, owner): (Uuid, Uuid),
) -> Result<(), AuthError> {
    let is_session: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM auth.session_agent WHERE user_id = $1)")
            .bind(agent)
            .fetch_one(&mut *connection)
            .await?;
    if is_session {
        tell_owner(connection, owner).await?;
    }
    Ok(())
}

/// Revokes the devices of a session agent that are gone: a program that crashed left its own
/// behind, and they would fill up the account. A connected device renews within the life of an
/// access token. The caller has locked the account, and other accounts are left alone.
pub(crate) async fn revoke_gone_devices(
    connection: &mut PgConnection,
    account: Uuid,
) -> Result<(), AuthError> {
    let gone: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT d.user_id, d.device_id FROM auth.device d JOIN auth.session_agent s \
         USING (user_id) WHERE d.user_id = $1 AND d.revoked_at IS NULL \
         AND d.last_seen_at < now() - make_interval(secs => $2) \
         ORDER BY d.device_id FOR UPDATE OF d",
    )
    .bind(account)
    .bind((ACCESS_TOKEN_TTL + RENEWAL_MARGIN).as_secs_f64())
    .fetch_all(&mut *connection)
    .await?;
    revoke_devices(connection, &gone).await
}

/// The event of a new device. That of a session agent names its owner and its computer too.
pub(crate) async fn device_registered(
    connection: &mut PgConnection,
    (user_id, device_id): (Uuid, Uuid),
) -> Result<Event, AuthError> {
    let session: Option<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT a.owner_user_id, s.computer_id FROM auth.session_agent s \
         JOIN auth.user_account a USING (user_id) WHERE s.user_id = $1",
    )
    .bind(user_id)
    .fetch_optional(connection)
    .await?;
    Ok(match session {
        Some((owner_user_id, computer_id)) => Event::SessionDeviceRegistered {
            user_id,
            device_id,
            owner_user_id,
            computer_id,
        },
        None => Event::DeviceRegistered { user_id, device_id },
    })
}

async fn insert_agent(
    connection: &mut PgConnection,
    owner: Uuid,
    name: &str,
) -> Result<Uuid, AuthError> {
    let user_id = Uuid::now_v7();
    for _ in 0..HANDLE_ATTEMPTS {
        let inserted = sqlx::query(
            "INSERT INTO auth.user_account \
             (user_id, handle, display_name, kind, owner_user_id, email_verified_at) \
             VALUES ($1, $2, $3, 'agent', $4, now()) ON CONFLICT (handle) DO NOTHING RETURNING 1",
        )
        .bind(user_id)
        .bind(session_handle())
        .bind(name)
        .bind(owner)
        .fetch_optional(&mut *connection)
        .await?;
        if inserted.is_some() {
            return Ok(user_id);
        }
    }
    Err(AuthError::Unavailable)
}

/// `s-` and 8 random letters and digits, without those that look alike.
fn session_handle() -> String {
    const ALPHABET: &[u8; 32] = b"abcdefghijkmnpqrstuvwxyz23456789";
    let mut bytes = [0u8; 8];
    rand::rng().fill_bytes(&mut bytes);
    let letters = bytes
        .iter()
        .map(|byte| char::from(ALPHABET[usize::from(*byte) % ALPHABET.len()]));
    "s-".chars().chain(letters).collect()
}

/// Takes a session agent out of the archive, because its program is here, and puts its chat
/// back into the owner's list. Nothing happens for one that is not archived, or for any other
/// account. The caller has locked the account or its owner.
pub(crate) async fn bring_back(
    connection: &mut PgConnection,
    account: Uuid,
) -> Result<(), AuthError> {
    let back: Option<(Uuid, DateTime<Utc>)> = sqlx::query_as(
        "UPDATE auth.session_agent s SET archived_at = NULL, woken_at = clock_timestamp() \
         FROM auth.user_account a WHERE a.user_id = s.user_id AND s.user_id = $1 \
         AND s.archived_at IS NOT NULL RETURNING a.owner_user_id, s.woken_at",
    )
    .bind(account)
    .fetch_optional(&mut *connection)
    .await?;
    let Some((owner_user_id, changed_at)) = back else {
        return Ok(());
    };
    let event = Event::SessionArchived {
        user_id: account,
        owner_user_id,
        archived: false,
        changed_at,
    };
    outbox::write(&mut *connection, &event).await?;
    tell_owner(connection, owner_user_id).await
}

/// The computer and the session are in use now. The days offline of the session start again, so
/// a sweep before its device registers does not archive it.
async fn record_use(
    connection: &mut PgConnection,
    computer: Uuid,
    agent: Uuid,
) -> Result<(), AuthError> {
    sqlx::query("UPDATE auth.computer SET last_used_at = now() WHERE computer_id = $1")
        .bind(computer)
        .execute(&mut *connection)
        .await?;
    sqlx::query("UPDATE auth.session_agent SET woken_at = now() WHERE user_id = $1")
        .bind(agent)
        .execute(connection)
        .await?;
    Ok(())
}

fn log_created(agent: Uuid, computer: &KeyedComputer) {
    tracing::info!(
        target: "security", event = "auth.session_agent.created", user_id = %agent,
        computer_id = %computer.computer_id, owner_user_id = %computer.owner,
        "an agent for a session was created"
    );
}
