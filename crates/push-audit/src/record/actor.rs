//! Who acted, and who was in a conversation at the time.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// The kind of an account, or the server itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorKind {
    Person,
    Agent,
    /// The server, for records that no account caused, such as a sink outage.
    Service,
    /// An operator who used the admin interface, by Entra object id or by operator token.
    Admin,
}

/// The account that caused a record, with what identifies its device or key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Actor {
    pub id: Uuid,
    pub kind: ActorKind,
    /// The person who owns an agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_key_thumbprint: Option<String>,
    /// The computer that the agent of a session runs on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub computer_id: Option<Uuid>,
    /// Only for admin and security records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_ip: Option<String>,
}

impl Actor {
    /// A person, with no device details yet.
    pub fn person(id: Uuid) -> Actor {
        Actor::new(id, ActorKind::Person)
    }

    /// An agent and the person who owns it.
    pub fn agent(id: Uuid, owner_id: Uuid) -> Actor {
        Actor {
            owner_id: Some(owner_id),
            ..Actor::new(id, ActorKind::Agent)
        }
    }

    /// The server itself, with the nil id.
    pub fn service() -> Actor {
        Actor::new(Uuid::nil(), ActorKind::Service)
    }

    /// An admin. The id is the Entra object id, or the nil id for the operator token. The session
    /// says how the admin signed in, such as `entra:<tenant>` or `operator-token`.
    pub fn admin(id: Uuid, session: &str) -> Actor {
        Actor {
            session_id: Some(session.to_string()),
            ..Actor::new(id, ActorKind::Admin)
        }
    }

    fn new(id: Uuid, kind: ActorKind) -> Actor {
        Actor {
            id,
            kind,
            owner_id: None,
            device_id: None,
            session_id: None,
            agent_key_thumbprint: None,
            computer_id: None,
            client_ip: None,
        }
    }
}

/// A conversation member, as listed on the first record and on membership changes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub id: Uuid,
    pub kind: ActorKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}
