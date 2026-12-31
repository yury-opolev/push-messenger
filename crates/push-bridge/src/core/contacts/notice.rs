//! What a contact reads about the owner, who can see the chat.

/// The notice every contact sees once per session and in `/help`, when the owner's name
/// is not known (spec 2026-11-06 agent connections §7).
pub const NOTICE: &str = "Chats with this agent are visible to its owner.";

/// "Chats with <agent> are visible to its owner, <owner> (@<handle>)."
pub fn notice(agent: Option<&str>, owner: Option<(String, String)>) -> String {
    match (agent, owner) {
        (Some(agent), Some((owner, handle))) => {
            format!("Chats with {agent} are visible to its owner, {owner} (@{handle}).")
        }
        (None, Some((owner, handle))) => {
            format!("Chats with this agent are visible to its owner, {owner} (@{handle}).")
        }
        (Some(agent), None) => format!("Chats with {agent} are visible to its owner."),
        (None, None) => NOTICE.to_owned(),
    }
}
