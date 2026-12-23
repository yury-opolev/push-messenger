//! The mode `bypassPermissions`: when it is the default, and what the owner's own agents may
//! do meanwhile. They may write to the backend when the owner chose that on the agent's
//! computer, and only while no outsider's text may be in the session: an outsider could
//! else use tools that nobody is asked about.

use push_sdk::UserId;
use tokio::time::Instant;

use super::Approvals;
use crate::backend::{BackendCommand, PermissionMode};
use crate::core::Core;
use crate::core::contacts::ContactChat;
use crate::core::conversation::STRANGER_QUIET;
use crate::messenger::Messenger;

/// What an own agent hears when its text was held back.
pub(in crate::core) const NOT_DELIVERED: &str = "Not delivered: this agent works without its \
    owner's approval now and takes no messages from other agents meanwhile. Do not send it \
    again. Tell your owner.";

impl Approvals {
    /// Approvals are off by the mode alone: no goal is set and no change is under way.
    fn is_plain_bypass(&self) -> bool {
        self.mode == PermissionMode::BypassPermissions
            && self.switching == 0
            && !self.is_unsure
            && !self.may_have_goal()
    }
}

impl<M: Messenger> Core<M> {
    pub(super) fn is_bypass_default(&self) -> bool {
        self.options.default_mode == PermissionMode::BypassPermissions
    }

    /// `/mode bypass`. A card asks first, unless each new session is in this mode anyway.
    pub(in crate::core) async fn bypass_asked(&mut self) {
        if self.approvals.mode == PermissionMode::BypassPermissions {
            self.reply("Approvals are already off.");
        } else if self.is_bypass_default() {
            self.turn_approvals_off();
        } else {
            self.post_card(self.bypass_card(), None).await;
        }
    }

    /// Approvals were off before an upgrade: they are confirmed again, unless that is the
    /// default. Then the mode is set again, because the backend does not restore it.
    pub(in crate::core) async fn bypass_after_upgrade(&mut self) {
        if self.is_bypass_default() {
            let bypass = PermissionMode::BypassPermissions;
            return self.command_in_background(BackendCommand::SetPermissionMode(bypass));
        }
        self.reply("Approvals were off before the upgrade; confirm to turn them off again.");
        self.post_card(self.bypass_card(), None).await;
    }

    pub(in crate::core) fn bypass_is_on(&self) {
        self.reply(if self.is_bypass_default() {
            "Approvals are off."
        } else {
            "Approvals are off until /new."
        });
    }

    /// Whether a text of `user` goes to the backend although nobody is asked about tools.
    pub(super) fn is_let_in_without_approvals(&self, user: UserId) -> bool {
        self.lets_own_agents_in() && self.is_known_own_agent(user)
    }

    fn lets_own_agents_in(&self) -> bool {
        self.options.own_agents_in_bypass
            && self.approvals.is_plain_bypass()
            && !self.may_hear_outsiders()
    }

    fn is_known_own_agent(&self, user: UserId) -> bool {
        self.known_peer(user)
            .is_some_and(|peer| self.is_own_agent(peer))
    }

    /// For `/status`.
    pub(super) fn exception_for_own_agents(&self) -> &'static str {
        if self.lets_own_agents_in() {
            ", except your own agents"
        } else {
            ""
        }
    }

    /// An own agent hears that its text was held back, once in a while. Nobody else does:
    /// that approvals are off is not for them. It goes as plain text, so the other agent's
    /// backend reads it. Two agents that both hold texts back stop after one note each.
    pub(super) fn tell_held_back(&mut self, user: UserId, chat: &ContactChat) {
        let Some(conversation) = chat.direct() else {
            return;
        };
        let told = self.approvals.told_held_back.get(&user);
        let is_quiet = told.is_some_and(|at| at.elapsed() < STRANGER_QUIET);
        if is_quiet || !self.is_known_own_agent(user) {
            return;
        }
        self.approvals.told_held_back.insert(user, Instant::now());
        if let Err(error) = self.messenger.send_text(conversation, NOT_DELIVERED) {
            tracing::warn!(event = "send_failed", code = error.code());
        }
    }
}
