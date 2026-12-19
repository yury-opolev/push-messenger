//! One-time invitations (`auth.invitation`): an admin or the operator makes a code, and a
//! new person claims it at the first sign-in. Only the hash of a code is stored, and it is
//! erased when the code is used or revoked. The state is worked out, never stored.

use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Value, json};
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::error::AuthError;
use crate::rules::{self, Invalid};
use crate::service::Auth;
use crate::tokens::{new_refresh_token, refresh_hash};

/// How long an invitation lasts when the request does not say: 7 days.
pub const DEFAULT_LIFETIME_HOURS: u32 = 168;
/// The longest an invitation may last: 30 days.
pub const MAX_LIFETIME_HOURS: u32 = 720;
/// A longer code is refused without a lookup; a real one has 43 characters.
pub const MAX_CODE_CHARS: usize = 64;
/// Most invitations one list holds.
pub const MAX_LISTED: i64 = 200;

/// Where an invitation stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvitationState {
    Waiting,
    Used,
    Expired,
    Revoked,
}

impl InvitationState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Used => "used",
            Self::Expired => "expired",
            Self::Revoked => "revoked",
        }
    }
}

/// The state at `now`: revoked, then used, then expired, else waiting.
pub fn state_of(
    used_at: Option<DateTime<Utc>>,
    revoked_at: Option<DateTime<Utc>>,
    expires_at: DateTime<Utc>,
    now: DateTime<Utc>,
) -> InvitationState {
    if revoked_at.is_some() {
        InvitationState::Revoked
    } else if used_at.is_some() {
        InvitationState::Used
    } else if expires_at <= now {
        InvitationState::Expired
    } else {
        InvitationState::Waiting
    }
}

/// What the maker of an invitation may choose. [`Auth::create_invitation`] checks it.
#[derive(Debug, Default)]
pub struct InvitationRequest {
    /// A label for the admins; the invited person never sees it.
    pub note: Option<String>,
    pub lifetime_hours: Option<u32>,
}

/// Reads `{note?, lifetime_hours?}`; any other field is refused.
pub fn read_invitation_request(body: &Value) -> Result<InvitationRequest, AuthError> {
    let fields = body
        .as_object()
        .filter(|fields| {
            fields
                .keys()
                .all(|key| matches!(key.as_str(), "note" | "lifetime_hours"))
        })
        .ok_or(Invalid {
            field: "body",
            reason: "expected a JSON object with only note and lifetime_hours",
        })?;
    let note = fields.get("note").map(read_note).transpose()?;
    let lifetime_hours = fields
        .get("lifetime_hours")
        .map(read_lifetime)
        .transpose()?;
    Ok(InvitationRequest {
        note,
        lifetime_hours,
    })
}

fn read_note(value: &Value) -> Result<String, Invalid> {
    value.as_str().map(str::to_owned).ok_or(Invalid {
        field: "note",
        reason: "use a string",
    })
}

fn read_lifetime(value: &Value) -> Result<u32, Invalid> {
    let hours = value.as_u64().and_then(|hours| u32::try_from(hours).ok());
    checked_lifetime(hours.unwrap_or(0))
}

/// `hours` if an invitation may last that long.
fn checked_lifetime(hours: u32) -> Result<u32, Invalid> {
    if (1..=MAX_LIFETIME_HOURS).contains(&hours) {
        Ok(hours)
    } else {
        Err(Invalid {
            field: "lifetime_hours",
            reason: "use a whole number from 1 to 720",
        })
    }
}

// Deliberately no Debug: this is the only copy of the code.
pub struct NewInvitation {
    pub invitation_id: Uuid,
    pub code: String,
    pub expires_at: DateTime<Utc>,
}

impl NewInvitation {
    /// The answer to a new invitation: the one place the code is shown.
    pub fn to_json(&self) -> Value {
        json!({
            "invitation_id": self.invitation_id,
            "code": self.code,
            "expires_at": self.expires_at.to_rfc3339_opts(SecondsFormat::Millis, true),
        })
    }
}

/// A person an invitation names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonRef {
    pub user_id: Uuid,
    pub handle: String,
    pub display_name: String,
}

impl PersonRef {
    fn to_json(&self) -> Value {
        json!({
            "user_id": self.user_id,
            "handle": self.handle,
            "display_name": self.display_name,
        })
    }
}

/// An invitation as admins see it: never the code, which nobody can read again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvitationRecord {
    pub invitation_id: Uuid,
    pub note: Option<String>,
    pub state: InvitationState,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub used_at: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
    /// `None` when the operator made it, or when that account is gone.
    pub created_by: Option<PersonRef>,
    pub used_by: Option<PersonRef>,
}

impl InvitationRecord {
    pub fn to_json(&self) -> Value {
        let time = |at: DateTime<Utc>| at.to_rfc3339_opts(SecondsFormat::Millis, true);
        json!({
            "invitation_id": self.invitation_id,
            "note": self.note,
            "state": self.state.as_str(),
            "created_at": time(self.created_at),
            "expires_at": time(self.expires_at),
            "used_at": self.used_at.map(time),
            "revoked_at": self.revoked_at.map(time),
            "created_by": self.created_by.as_ref().map(PersonRef::to_json),
            "used_by": self.used_by.as_ref().map(PersonRef::to_json),
        })
    }

    /// The record in a row of [`SELECT_RECORDS`].
    fn from_row(row: &PgRow) -> Self {
        let expires_at = row.get("expires_at");
        let used_at = row.get("used_at");
        let revoked_at = row.get("revoked_at");
        Self {
            invitation_id: row.get("invitation_id"),
            note: row.get("note"),
            state: state_of(used_at, revoked_at, expires_at, row.get("now")),
            created_at: row.get("created_at"),
            expires_at,
            used_at,
            revoked_at,
            created_by: person(row, ["creator_id", "creator_handle", "creator_name"]),
            used_by: person(row, ["guest_id", "guest_handle", "guest_name"]),
        }
    }
}

/// The person in the three columns `[id, handle, name]`, if the row names one.
fn person(row: &PgRow, [id, handle, name]: [&str; 3]) -> Option<PersonRef> {
    let user_id: Option<Uuid> = row.get(id);
    user_id.map(|user_id| PersonRef {
        user_id,
        handle: row.get(handle),
        display_name: row.get(name),
    })
}

/// Invitations with the people they name, and the database's clock to work out the state.
const SELECT_RECORDS: &str = "SELECT invitation.invitation_id, invitation.note, \
     invitation.created_at, invitation.expires_at, invitation.used_at, invitation.revoked_at, \
     clock_timestamp() AS now, \
     creator.user_id AS creator_id, creator.handle::text AS creator_handle, \
     creator.display_name AS creator_name, \
     guest.user_id AS guest_id, guest.handle::text AS guest_handle, \
     guest.display_name AS guest_name \
     FROM auth.invitation AS invitation \
     LEFT JOIN auth.user_account AS creator ON creator.user_id = invitation.created_by \
     LEFT JOIN auth.user_account AS guest ON guest.user_id = invitation.used_by";

impl Auth {
    /// A new invitation, made by `created_by` or, when `None`, by the operator. The answer
    /// holds the only copy of the code. `NotFound` unless `created_by` is an enabled admin.
    ///
    /// The statement locks that admin's row before it inserts. So it waits for a disable
    /// that runs at the same time and then checks again, and a disable that comes later
    /// finds the new invitation and revokes it.
    pub async fn create_invitation(
        &self,
        created_by: Option<Uuid>,
        request: InvitationRequest,
    ) -> Result<NewInvitation, AuthError> {
        let note = request
            .note
            .as_deref()
            .map(rules::invitation_note)
            .transpose()?;
        let hours = checked_lifetime(request.lifetime_hours.unwrap_or(DEFAULT_LIFETIME_HOURS))?;
        let invitation_id = Uuid::now_v7();
        let code = new_refresh_token();
        let expires_at = sqlx::query_scalar(
            "WITH creator AS (SELECT user_id FROM auth.user_account \
             WHERE user_id = $4 AND is_admin AND disabled_at IS NULL FOR SHARE) \
             INSERT INTO auth.invitation (invitation_id, code_hash, note, created_by, expires_at) \
             SELECT $1, $2, $3, $4, clock_timestamp() + $5 * interval '1 hour' \
             WHERE $4 IS NULL OR EXISTS (SELECT 1 FROM creator) \
             RETURNING expires_at",
        )
        .bind(invitation_id)
        .bind(refresh_hash(&code).as_slice())
        .bind(note)
        .bind(created_by)
        .bind(f64::from(hours))
        .fetch_optional(&self.pool)
        .await?
        .ok_or(AuthError::NotFound)?;
        Ok(NewInvitation {
            invitation_id,
            code,
            expires_at,
        })
    }

    /// The newest [`MAX_LISTED`] invitations, newest first.
    pub async fn list_invitations(&self) -> Result<Vec<InvitationRecord>, AuthError> {
        let rows = sqlx::query(&format!(
            "{SELECT_RECORDS} \
             ORDER BY invitation.created_at DESC, invitation.invitation_id DESC LIMIT $1"
        ))
        .bind(MAX_LISTED)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.iter().map(InvitationRecord::from_row).collect())
    }

    /// Revokes a waiting invitation and answers it; a used, expired or revoked one is
    /// answered unchanged. `NotFound` for an unknown id.
    pub async fn revoke_invitation(
        &self,
        invitation_id: Uuid,
    ) -> Result<InvitationRecord, AuthError> {
        sqlx::query(
            "UPDATE auth.invitation SET revoked_at = clock_timestamp(), code_hash = NULL \
             WHERE invitation_id = $1 AND used_at IS NULL AND revoked_at IS NULL \
             AND expires_at > clock_timestamp()",
        )
        .bind(invitation_id)
        .execute(&self.pool)
        .await?;
        sqlx::query(&format!(
            "{SELECT_RECORDS} WHERE invitation.invitation_id = $1"
        ))
        .bind(invitation_id)
        .fetch_optional(&self.pool)
        .await?
        .map(|row| InvitationRecord::from_row(&row))
        .ok_or(AuthError::NotFound)
    }
}

/// The invitation a code opened.
#[derive(Debug)]
pub(crate) struct ClaimedInvitation {
    pub invitation_id: Uuid,
    pub created_by: Option<Uuid>,
}

/// Uses up the waiting invitation of `code` for `user_id`, in the caller's transaction: a
/// rollback gives the code back. The row lock orders two claims of one code, so the second
/// finds it used. Every refusal is the same `InvitationInvalid`, whatever the cause.
pub(crate) async fn claim_invitation(
    connection: &mut PgConnection,
    code: &str,
    user_id: Uuid,
) -> Result<ClaimedInvitation, AuthError> {
    if code.chars().count() > MAX_CODE_CHARS {
        return Err(AuthError::InvitationInvalid);
    }
    let claimed: Option<(Uuid, Option<Uuid>)> = sqlx::query_as(
        "UPDATE auth.invitation \
         SET used_at = clock_timestamp(), used_by = $2, code_hash = NULL \
         WHERE code_hash = $1 AND used_at IS NULL AND revoked_at IS NULL \
         AND expires_at > clock_timestamp() \
         RETURNING invitation_id, created_by",
    )
    .bind(refresh_hash(code).as_slice())
    .bind(user_id)
    .fetch_optional(connection)
    .await?;
    let (invitation_id, created_by) = claimed.ok_or(AuthError::InvitationInvalid)?;
    Ok(ClaimedInvitation {
        invitation_id,
        created_by,
    })
}

/// The security line for a new person who joined with an invitation: ids, never the code.
pub(crate) fn log_invited(user_id: Uuid, claimed: &ClaimedInvitation) {
    tracing::info!(
        target: "security",
        event = "auth.join.invited",
        %user_id,
        invitation_id = %claimed.invitation_id,
        created_by = claimed.created_by.map(tracing::field::display),
        "a new person joined with an invitation"
    );
}

/// Revokes every waiting invitation `created_by` made, in the caller's transaction: how
/// many.
pub(crate) async fn revoke_waiting_by(
    connection: &mut PgConnection,
    created_by: Uuid,
) -> Result<u64, AuthError> {
    let revoked = sqlx::query(
        "UPDATE auth.invitation SET revoked_at = clock_timestamp(), code_hash = NULL \
         WHERE created_by = $1 AND used_at IS NULL AND revoked_at IS NULL \
         AND expires_at > clock_timestamp()",
    )
    .bind(created_by)
    .execute(connection)
    .await?;
    Ok(revoked.rows_affected())
}

#[cfg(test)]
mod tests {
    use chrono::{Duration, Utc};
    use serde_json::json;

    use super::{InvitationState, read_invitation_request, state_of};

    #[test]
    fn state_of_follows_revoked_used_expired_waiting() {
        let now = Utc::now();
        let (past, future) = (now - Duration::hours(1), now + Duration::hours(1));
        for (used_at, revoked_at, expires_at, state, name) in [
            (None, None, future, InvitationState::Waiting, "waiting"),
            (None, None, past, InvitationState::Expired, "expired"),
            (None, None, now, InvitationState::Expired, "expired"),
            (Some(past), None, future, InvitationState::Used, "used"),
            (Some(past), None, past, InvitationState::Used, "used"),
            (
                None,
                Some(past),
                future,
                InvitationState::Revoked,
                "revoked",
            ),
            (None, Some(past), past, InvitationState::Revoked, "revoked"),
        ] {
            assert_eq!(state_of(used_at, revoked_at, expires_at, now), state);
            assert_eq!(state.as_str(), name);
        }
    }

    #[test]
    fn read_invitation_request_accepts_absent_fields_as_defaults() {
        let request = read_invitation_request(&json!({})).unwrap();
        assert_eq!((request.note, request.lifetime_hours), (None, None));
        let request =
            read_invitation_request(&json!({"note": "Ana", "lifetime_hours": 720})).unwrap();
        assert_eq!(request.note.as_deref(), Some("Ana"));
        assert_eq!(request.lifetime_hours, Some(720));
    }
}
