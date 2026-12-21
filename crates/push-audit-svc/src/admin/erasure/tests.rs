use serde_json::json;

use super::*;

fn day() -> Day {
    "2026-12-21".parse().unwrap()
}

fn body(value: serde_json::Value) -> ErasureBody {
    serde_json::from_value(value).unwrap()
}

#[test]
fn a_request_keeps_its_subject_reason_and_month() {
    let subject = Uuid::from_u128(1);

    let input = validate_erasure(
        body(
            json!({ "subject": subject, "reason": "erasure_request", "through_month": "2026-06" }),
        ),
        day(),
    )
    .unwrap();
    let open_ended = validate_erasure(
        body(json!({ "subject": subject, "reason": "erasure_request" })),
        day(),
    )
    .unwrap();

    assert_eq!(input.subject, subject);
    assert_eq!(input.reason.as_str(), "erasure_request");
    assert_eq!(input.through.unwrap().to_string(), "2026-06");
    assert_eq!(open_ended.through, None);
}

#[test]
fn a_reason_that_is_not_a_label_and_a_bad_month_are_refused() {
    let subject = Uuid::from_u128(1);

    let reason = validate_erasure(
        body(json!({ "subject": subject, "reason": "the user asked nicely" })),
        day(),
    );
    let month = validate_erasure(
        body(json!({ "subject": subject, "reason": "erasure_request", "through_month": "June" })),
        day(),
    );

    assert!(reason.unwrap_err().0.contains("reason"));
    assert!(month.unwrap_err().0.contains("through_month"));
}
