//! The routes of a person for their agents, `/v1/agents/{agent_id}/...`, and for their
//! computers ([`crate::computers`]): one table, so a new route
//! is one more line here and a handler in [`crate::owners`] or [`crate::stops`].

use axum::Router;
use axum::routing::{delete, get, post, put};

use crate::api::Api;
use crate::computers::computer_routes;
use crate::{owner_inbound, owners, stops};

/// Every `/v1/agents/{agent_id}/...` route of an agent's owner, and the routes of computers.
pub(crate) fn owner_routes(api: &Api) -> Router<Api> {
    computer_routes(api)
        .route(
            "/v1/agents/{agent_id}/policy",
            get(owners::get_policy).put(owners::put_policy),
        )
        .route("/v1/agents/{agent_id}/requests", get(owners::list_requests))
        .route(
            "/v1/agents/{agent_id}/requests/{user_id}/approve",
            post(owners::approve),
        )
        .route(
            "/v1/agents/{agent_id}/requests/{user_id}/decline",
            post(owners::decline),
        )
        .route(
            "/v1/agents/{agent_id}/requests/{user_id}/block",
            post(owners::block),
        )
        .route("/v1/agents/{agent_id}/contacts", get(owners::list_contacts))
        .route(
            "/v1/agents/{agent_id}/conversations",
            get(owners::conversations),
        )
        .route(
            "/v1/agents/{agent_id}/conversations/{conversation_id}/messages",
            get(owners::messages),
        )
        .route("/v1/agents/{agent_id}/calls", get(owners::calls))
        .route(
            "/v1/agents/{agent_id}/conversations/{conversation_id}/messages/{message_id}/attachments/{attachment_id}/link",
            get(owners::attachment_link),
        )
        .route(
            "/v1/agents/{agent_id}/contacts/{user_id}",
            delete(owners::remove_contact),
        )
        .route("/v1/agents/{agent_id}/stops", get(stops::list_stops))
        .route(
            "/v1/agents/{agent_id}/stops/{user_id}",
            put(stops::stop_peer).delete(stops::allow_peer),
        )
        .route(
            "/v1/agents/{agent_id}/outgoing-policy",
            get(owners::get_outgoing_policy).put(owners::put_outgoing_policy),
        )
        .merge(owner_inbound::routes())
        .route("/v1/agents/{agent_id}/outgoing", get(owners::list_outgoing))
        .route(
            "/v1/agents/{agent_id}/outgoing/{action_id}/approve",
            post(owners::approve_outgoing),
        )
        .route(
            "/v1/agents/{agent_id}/outgoing/{action_id}/decline",
            post(owners::decline_outgoing),
        )
}
