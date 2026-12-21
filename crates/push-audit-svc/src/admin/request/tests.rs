use serde_json::json;

use super::*;

fn day(text: &str) -> Day {
    text.parse().unwrap()
}

fn body(value: serde_json::Value) -> ExportBody {
    serde_json::from_value(value).unwrap()
}

fn valid() -> serde_json::Value {
    json!({ "from": "2026-12-01", "to": "2026-12-19", "target": "/var/push-audit-exports/c" })
}

fn check(value: serde_json::Value) -> Result<ExportInput, Invalid> {
    validate(body(value), day("2026-12-20"))
}

#[test]
fn a_valid_request_keeps_its_days_and_target() {
    let input = check(valid()).unwrap();

    assert_eq!(input.range.from, day("2026-12-01"));
    assert_eq!(input.range.to, day("2026-12-19"));
    assert_eq!(input.target, "/var/push-audit-exports/c");
    assert!(input.conversation.is_none() && input.actor.is_none());
}

#[test]
fn the_conversation_and_the_actor_with_its_mode_are_kept() {
    let id = Uuid::from_u128(2);
    let mut value = valid();
    value["conversation"] = json!(Uuid::from_u128(1));
    for (mode, role) in [
        (Some("author"), ActorRole::Author),
        (Some("member"), ActorRole::Member),
        (Some("both"), ActorRole::Both),
        (None, ActorRole::Both),
    ] {
        value["actor"] = match mode {
            Some(mode) => json!({ "id": id, "mode": mode }),
            None => json!({ "id": id }),
        };

        let input = check(value.clone()).unwrap();

        assert_eq!(input.actor, Some((id, role)));
        assert_eq!(input.conversation, Some(Uuid::from_u128(1)));
    }
}

#[test]
fn a_bad_day_a_reversed_range_a_long_range_and_a_future_day_are_refused() {
    let with = |from: &str, to: &str| {
        let mut value = valid();
        value["from"] = json!(from);
        value["to"] = json!(to);
        check(value).unwrap_err().0
    };

    assert!(with("2026-13-01", "2026-12-19").contains("from"));
    assert!(with("2026-12-01", "yesterday").contains("to"));
    assert!(with("2026-12-19", "2026-12-01").contains("after"));
    assert!(with("2025-01-01", "2026-12-19").contains("400"));
    assert!(with("2026-12-01", "2026-12-21").contains("begun"));
}

#[test]
fn the_longest_range_and_today_are_accepted() {
    let mut value = valid();
    value["from"] = json!("2025-11-16");
    value["to"] = json!("2026-12-20");

    assert!(check(value).is_ok());
}

#[test]
fn an_unknown_mode_is_refused() {
    let mut value = valid();
    value["actor"] = json!({ "id": Uuid::from_u128(2), "mode": "owner" });

    assert!(check(value).unwrap_err().0.contains("mode"));
}

#[test]
fn unknown_fields_and_missing_ones_do_not_parse() {
    let mut extra = valid();
    extra["sink"] = json!("elsewhere");

    assert!(serde_json::from_value::<ExportBody>(extra).is_err());
    assert!(serde_json::from_value::<ExportBody>(json!({ "from": "2026-12-01" })).is_err());
}

#[test]
fn a_load_request_is_checked_like_an_export_but_has_no_target() {
    let id = Uuid::from_u128(2);
    let body = |value| serde_json::from_value::<LoadBody>(value).unwrap();
    let load = |value| validate_load(body(value), day("2026-12-20"));

    let input = load(json!({ "from": "2026-12-01", "to": "2026-12-02", "actor": { "id": id } }));

    let input = input.unwrap();
    assert_eq!(input.range.days().count(), 2);
    assert_eq!(input.actor, Some((id, ActorRole::Both)));
    assert!(
        load(json!({ "from": "2026-12-03", "to": "2026-12-02" }))
            .unwrap_err()
            .0
            .contains("after")
    );
    assert!(
        serde_json::from_value::<LoadBody>(
            json!({ "from": "2026-12-01", "to": "2026-12-02", "target": "/x" })
        )
        .is_err()
    );
}
