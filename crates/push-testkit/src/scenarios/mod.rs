//! The scenarios, one module per area, and their case lists.

use crate::{Backend, Case};

mod agent_chat_limit;
mod agent_files;
mod agents;
mod attachment_files;
mod attachments;
mod audit;
pub(crate) mod audit_agent_chain;
mod audit_allowed;
mod audit_automatic;
mod audit_changes;
mod audit_computers;
mod audit_disclosure;
mod audit_identity;
mod audit_membership;
mod audit_run;
mod audit_system;
mod contact_refusals;
mod contacts;
mod delete;
mod devices;
mod direct;
mod edit;
mod group_receipts;
mod group_settings;
mod groups;
mod hiding;
mod history;
mod invites;
mod left_titles;
mod listings;
mod membership;
mod outgoing;
mod owner_blocks;
mod owner_view;
mod reactions;
mod read_state;
mod receipts;
mod rich;
mod send;
mod session_agents;
mod stops;
mod stored_messages;
mod sync;
mod templates;
mod unseen_reactions;
mod visibility;

pub(crate) fn cases<B: Backend>() -> Vec<Case<B>> {
    let modules: Vec<(&str, Vec<Case<B>>)> = vec![
        ("agent_chat_limit", agent_chat_limit::cases()),
        ("agent_files", agent_files::cases()),
        ("agents", agents::cases()),
        ("attachment_files", attachment_files::cases()),
        ("attachments", attachments::cases()),
        ("audit", audit::cases()),
        ("audit_agent_chain", audit_agent_chain::cases()),
        ("audit_allowed", audit_allowed::cases()),
        ("audit_automatic", audit_automatic::cases()),
        ("audit_changes", audit_changes::cases()),
        ("audit_disclosure", audit_disclosure::cases()),
        ("audit_computers", audit_computers::cases()),
        ("audit_identity", audit_identity::cases()),
        ("audit_membership", audit_membership::cases()),
        ("audit_run", audit_run::cases()),
        ("audit_system", audit_system::cases()),
        ("contacts", contacts::cases()),
        ("contact_refusals", contact_refusals::cases()),
        ("delete", delete::cases()),
        ("devices", devices::cases()),
        ("direct", direct::cases()),
        ("edit", edit::cases()),
        ("group_receipts", group_receipts::cases()),
        ("group_settings", group_settings::cases()),
        ("groups", groups::cases()),
        ("hiding", hiding::cases()),
        ("history", history::cases()),
        ("invites", invites::cases()),
        ("left_titles", left_titles::cases()),
        ("listings", listings::cases()),
        ("membership", membership::cases()),
        ("outgoing", outgoing::cases()),
        ("owner_blocks", owner_blocks::cases()),
        ("owner_view", owner_view::cases()),
        ("reactions", reactions::cases()),
        ("read_state", read_state::cases()),
        ("receipts", receipts::cases()),
        ("rich", rich::cases()),
        ("send", send::cases()),
        ("session_agents", session_agents::cases()),
        ("stops", stops::cases()),
        ("stored_messages", stored_messages::cases()),
        ("sync", sync::cases()),
        ("templates", templates::cases()),
        ("unseen_reactions", unseen_reactions::cases()),
        ("visibility", visibility::cases()),
    ];
    modules
        .into_iter()
        .flat_map(|(module, cases)| cases.into_iter().map(move |case| case.within(module)))
        .collect()
}
