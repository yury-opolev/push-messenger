//! The computer in the profile of a session agent.

use std::collections::HashMap;

use serde_json::{Value, json};
use uuid::Uuid;

use crate::Auth;
use crate::api::{Api, profile_json};
use crate::devices::Caller;
use crate::error::AuthError;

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
        if let Some((computer, name)) = computers.get(&profile.user_id) {
            shown["computer_id"] = json!(computer);
            shown["computer_name"] = json!(name);
        }
        shown
    });
    Ok(shown.collect())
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
    ) -> Result<HashMap<Uuid, (Uuid, String)>, AuthError> {
        let rows: Vec<(Uuid, Uuid, String)> = sqlx::query_as(
            "SELECT s.user_id, c.computer_id, c.name FROM auth.session_agent s \
             JOIN auth.computer c USING (computer_id) \
             JOIN auth.user_account agent ON agent.user_id = s.user_id \
             JOIN auth.user_account viewer ON viewer.user_id = $1 \
             WHERE s.user_id = ANY($2) AND agent.disabled_at IS NULL \
             AND agent.owner_user_id = coalesce(viewer.owner_user_id, viewer.user_id)",
        )
        .bind(viewer)
        .bind(users)
        .fetch_all(&self.pool)
        .await?;
        let shown = rows.into_iter();
        Ok(shown
            .map(|(agent, computer, name)| (agent, (computer, name)))
            .collect())
    }
}
