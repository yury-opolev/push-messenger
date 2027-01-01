//! The computer in the profile of a session agent.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

use super::ComputerSettings;
use super::life::STATE;
use crate::Auth;
use crate::api::{Api, profile_json};
use crate::devices::Caller;
use crate::error::AuthError;
use crate::profiles::PublicProfile;

/// The computer of a session agent as the owner and the owner's agents see it.
struct ShownComputer {
    id: Uuid,
    name: String,
    /// Since when it is connected without a break; `None` while it is not.
    connected_since: Option<DateTime<Utc>>,
}

/// The profiles of `users` as `viewer` sees them. That of a session agent names its computer
/// when the viewer is its owner or another agent of the owner; for everybody else it has no such
/// fields. The caller has checked that `viewer` may see these users at all.
pub(crate) async fn shown_profiles(
    auth: &Auth,
    viewer: Uuid,
    users: &[Uuid],
) -> Result<Vec<Value>, AuthError> {
    let profiles = auth.profiles(users).await?;
    let computers = auth.computers_shown_to(viewer, users).await?;
    let shown = profiles.iter().map(|profile| {
        let mut shown = profile_json(profile);
        if let Some(computer) = computers.get(&profile.user_id) {
            let since = computer.connected_since.map(|since| since.to_rfc3339());
            shown["computer_id"] = json!(computer.id);
            shown["computer_name"] = json!(computer.name);
            shown["computer_connected"] = json!(computer.connected_since.is_some());
            shown["computer_connected_since"] = json!(since);
        }
        shown
    });
    Ok(shown.collect())
}

/// The profile with `handle` for `viewer`. A session exists only for its owner and the owner's
/// agents: everybody else gets the answer for an unknown handle, as when they ask for contact.
pub(crate) async fn found_profile(
    auth: &Auth,
    viewer: Uuid,
    handle: &str,
) -> Result<PublicProfile, AuthError> {
    let profile = auth.lookup(handle).await?;
    let is_hidden: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM auth.session_agent s JOIN auth.user_account agent \
         USING (user_id) WHERE s.user_id = $2 AND agent.owner_user_id IS DISTINCT FROM \
         (SELECT coalesce(owner_user_id, user_id) FROM auth.user_account WHERE user_id = $1))",
    )
    .bind(viewer)
    .bind(profile.user_id)
    .fetch_one(&auth.pool)
    .await?;
    if is_hidden {
        return Err(AuthError::UserNotFound);
    }
    Ok(profile)
}

/// The agents of a person, after a look for archived sessions that got a message.
pub(crate) async fn shown_agents(api: &Api, owner: Caller) -> Result<(Vec<Value>, u32), AuthError> {
    let directory = api.directory.as_ref();
    api.auth.wake_sessions(directory, owner.user_id).await;
    api.auth.owned_agents(owner).await
}

impl Auth {
    /// The computers of the session agents among `users` that belong to the same person as
    /// `viewer`, or to `viewer`.
    async fn computers_shown_to(
        &self,
        viewer: Uuid,
        users: &[Uuid],
    ) -> Result<HashMap<Uuid, ShownComputer>, AuthError> {
        // Without computers on this server no session is let in, so none is connected.
        let settings = self.computers.as_ref();
        let (unused_days, owner_days) = settings.map_or((0, 0), ComputerSettings::days);
        let rows = sqlx::query(&format!(
            "SELECT s.user_id, c.computer_id, c.name, CASE WHEN $5 AND a.disabled_at IS NULL \
             AND {STATE} = 'connected' THEN c.connected_since END \
             FROM auth.session_agent s \
             JOIN auth.computer c USING (computer_id) \
             JOIN auth.user_account a ON a.user_id = c.owner_user_id \
             JOIN auth.user_account agent ON agent.user_id = s.user_id \
             JOIN auth.user_account viewer ON viewer.user_id = $3 \
             WHERE s.user_id = ANY($4) AND agent.disabled_at IS NULL \
             AND agent.owner_user_id = coalesce(viewer.owner_user_id, viewer.user_id)"
        ))
        .bind(unused_days)
        .bind(owner_days)
        .bind(viewer)
        .bind(users)
        .bind(settings.is_some())
        .fetch_all(&self.pool)
        .await?;
        let shown = rows.iter().map(|row| {
            let computer = ShownComputer {
                id: row.get(1),
                name: row.get(2),
                connected_since: row.get(3),
            };
            (row.get(0), computer)
        });
        Ok(shown.collect())
    }
}
