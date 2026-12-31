//! auth-svc's `computer.changed` events, for message-svc's audit trail and the owner's devices.

use push_proto::id_bytes;
use push_proto::internal::v1::ComputerChange;
use push_proto::internal::v1::computer_change::Step;
use push_proto::v1::ComputerConnectedBy;
use serde_json::Value;
use uuid::Uuid;

/// The kind of these events.
pub(crate) const KIND: &str = "computer.changed";

/// The change in the event `id`, or why its payload does not fit.
pub(crate) fn change(id: Uuid, payload: &Value) -> Result<ComputerChange, String> {
    let invalid = |name: &str| format!("{KIND}: the payload has no valid {name}");
    let text = |name: &str| payload[name].as_str().ok_or_else(|| invalid(name));
    let uuid = |name: &str| {
        let parsed = text(name)?.parse::<Uuid>();
        parsed.map(id_bytes).map_err(|_| invalid(name))
    };
    let step = match (text("change")?, payload["ended_by"].as_str()) {
        ("connected", None) => Step::Connected,
        ("renamed", None) => Step::Renamed,
        ("ended", Some("owner")) => Step::EndedByOwner,
        ("ended", Some("computer")) => Step::EndedByComputer,
        ("ended", Some("time")) => Step::EndedByTime,
        ("ended", Some("operator")) => Step::EndedByOperator,
        _ => return Err(invalid("change")),
    };
    let connected_by = match (step, payload["connected_by"].as_str()) {
        (Step::Connected, Some("browser")) => ComputerConnectedBy::Browser,
        (Step::Connected, Some("code")) => ComputerConnectedBy::Code,
        (Step::Connected, _) => return Err(invalid("connected_by")),
        _ => ComputerConnectedBy::Unspecified,
    };
    let changed_at = payload["changed_at"].as_i64();
    Ok(ComputerChange {
        event_id: id_bytes(id),
        owner_user_id: uuid("user_id")?,
        computer_id: uuid("computer_id")?,
        step: step.into(),
        key_thumbprint: text("key_thumbprint")?.to_owned(),
        name: text("name")?.to_owned(),
        connected_by: connected_by.into(),
        is_new: payload["is_new"].as_bool().unwrap_or(false),
        changed_at: changed_at.ok_or_else(|| invalid("changed_at"))?,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn payload() -> Value {
        json!({"user_id": Uuid::from_u128(1), "computer_id": Uuid::from_u128(2),
            "key_thumbprint": "key", "name": "Desk", "change": "connected",
            "connected_by": "code", "is_new": true, "changed_at": 5})
    }

    #[test]
    fn a_connected_computer_is_read_with_its_way() {
        let read = change(Uuid::from_u128(9), &payload()).unwrap();
        assert_eq!(read.event_id, id_bytes(Uuid::from_u128(9)));
        assert_eq!(read.step(), Step::Connected);
        assert_eq!(read.connected_by(), ComputerConnectedBy::Code);
        assert!(read.is_new);
        assert_eq!((read.name.as_str(), read.changed_at), ("Desk", 5));
    }

    #[test]
    fn a_computer_that_ended_is_read_with_who_ended_it() {
        for (by, step) in [
            ("owner", Step::EndedByOwner),
            ("computer", Step::EndedByComputer),
            ("time", Step::EndedByTime),
            ("operator", Step::EndedByOperator),
        ] {
            let mut ended = payload();
            ended["change"] = json!("ended");
            ended["ended_by"] = json!(by);
            assert_eq!(change(Uuid::nil(), &ended).unwrap().step(), step);
        }
    }

    #[test]
    fn a_payload_that_does_not_fit_is_refused_and_not_repeated_in_the_reason() {
        for (field, value) in [
            ("user_id", json!("nobody")),
            ("computer_id", Value::Null),
            ("key_thumbprint", Value::Null),
            ("name", json!(7)),
            ("change", json!("sold")),
            ("change", json!("ended")),
            ("ended_by", json!("owner")),
            ("connected_by", json!("magic")),
            ("changed_at", json!("now")),
        ] {
            let mut bad = payload();
            bad[field] = value;
            let reason = change(Uuid::nil(), &bad).unwrap_err();
            assert!(reason.starts_with(KIND), "{reason}");
            assert!(!reason.contains("Desk"), "{reason}");
        }
    }
}
