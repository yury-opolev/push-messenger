use super::*;

#[test]
fn provider_retains_only_typed_fields_and_canonical_descriptions() {
    let input = serde_json::json!({
        "error": "invalid_request",
        "error_codes": [90009, "TOKEN_SECRET", 4294967296_u64],
        "error_description": "refresh_token=TOKEN_SECRET tenant=TENANT_SECRET",
        "trace_id": "5de8e04c-23be-49c9-a17a-2421e8ea74f7",
        "correlation_id": "REQUEST_SECRET",
        "error_uri": "https://example.test/URI_SECRET",
        "code": "CODE_SECRET",
        "state": "STATE_SECRET"
    });
    let detail = Details::provider(&input, 400);
    assert_eq!(detail.http_status, Some(400));
    assert_eq!(detail.oauth_code, Some(90009));
    assert_eq!(detail.error_codes, vec![90009]);
    assert_eq!(detail.description, Description::for_code(90009));
    assert!(detail.trace_id.is_some() && detail.request_id.is_none());
    assert_eq!(detail.oauth_error, Some(OAuthError::InvalidRequest));
    let output = serde_json::to_string(&detail).unwrap();
    assert!(!output.contains("SECRET") && !output.contains("https:"));
}

#[test]
fn hostile_or_unknown_details_are_rejected_not_copied() {
    for text in [
        r#"{"error_description":"TOKEN_SECRET"}"#,
        r#"{"http_status":999}"#,
        r#"{"trace_id":"TRACE_SECRET"}"#,
        r#"{"oauth_error":"TOKEN_SECRET"}"#,
    ] {
        let valid = serde_json::from_str::<Details>(text).is_ok_and(|detail| detail.valid());
        assert!(!valid);
    }
    let detail = Details::provider(
        &serde_json::json!({"error": "ERROR_SECRET", "error_codes": [123456]}),
        700,
    );
    assert!(detail.description.is_none() && detail.oauth_error.is_none());
    assert!(detail.http_status.is_none());
}

#[test]
fn storage_error_keeps_only_safe_kind_and_os_number() {
    let details = Details::storage("OS secure store write failed (Win32 error 8)");
    assert_eq!(details.os_error, Some(8));
    assert_eq!(details.error, Some(ErrorKind::SecureStoreWrite));
    assert!(!serde_json::to_string(&details).unwrap().contains("SECRET"));
    let unknown = Details::storage("TOKEN_SECRET (Win32 error 8)");
    assert!(unknown.os_error.is_none());
    assert!(!serde_json::to_string(&unknown).unwrap().contains("SECRET"));
}

#[test]
fn response_keeps_status_and_uuid_headers_but_not_body_or_arbitrary_headers() {
    let response = reqwest::Response::from(
        axum::http::Response::builder()
            .status(401)
            .header("request-id", "5de8e04c-23be-49c9-a17a-2421e8ea74f7")
            .header("x-ms-correlation-request-id", "TRACE_SECRET")
            .header("authorization", "Bearer TOKEN_SECRET")
            .body(reqwest::Body::from("TOKEN_SECRET"))
            .unwrap(),
    );
    let details = Details::http(&response);
    assert_eq!(details.http_status, Some(401));
    assert!(details.request_id.is_some() && details.trace_id.is_none());
    assert!(!serde_json::to_string(&details).unwrap().contains("SECRET"));
}

#[test]
fn provider_error_codes_are_bounded_and_uuid_values_are_canonicalized() {
    let details = Details::provider(
        &serde_json::json!({
            "error_codes": (0..20).collect::<Vec<u32>>(),
            "trace_id": "{5DE8E04C-23BE-49C9-A17A-2421E8EA74F7}",
            "correlation_id": "5de8e04c23be49c9a17a2421e8ea74f7"
        }),
        400,
    );
    assert_eq!(details.error_codes.len(), 8);
    assert!(details.trace_id.is_some() && details.correlation_id.is_some());
    assert!(details.request_id.is_none());
    assert!(details.valid());
}

#[test]
fn provider_ids_are_independent_and_never_substituted_for_each_other() {
    let input = serde_json::json!({
        "trace_id": "5de8e04c-23be-49c9-a17a-2421e8ea74f7",
        "request_id": "a6a06d91-8a97-4b44-8f04-29539bdfd64c",
        "correlation_id": "5f3465ab-bd71-4997-af9a-12c38d850ee5"
    });
    let details = Details::provider(&input, 400);
    let serialized = serde_json::to_value(&details).unwrap();
    for name in ["trace_id", "request_id", "correlation_id"] {
        assert_eq!(serialized[name], input[name]);
    }
    let only_correlation = Details::provider(
        &serde_json::json!({"correlation_id": input["correlation_id"]}),
        400,
    );
    assert!(only_correlation.correlation_id.is_some());
    assert!(only_correlation.request_id.is_none() && only_correlation.trace_id.is_none());
}

#[test]
fn record_validation_rejects_fields_irrelevant_to_its_stage() {
    use crate::runtime::diagnostics::{Attempt, Outcome, Record, Stage, connection_hash};
    let fields = [
        (Stage::KeyWrite, serde_json::json!({"http_status": 400})),
        (Stage::FileWrite, serde_json::json!({"timed_out": false})),
        (Stage::Refresh, serde_json::json!({"os_error": 8})),
        (
            Stage::Discovery,
            serde_json::json!({"callback_outcome": "accepted"}),
        ),
        (Stage::Callback, serde_json::json!({"http_status": 400})),
        (Stage::Callback, serde_json::json!({"os_error": 8})),
        (
            Stage::AuthorizeOpened,
            serde_json::json!({"oauth_code": 90009}),
        ),
        (
            Stage::AdapterConnect,
            serde_json::json!({"request_id": "5de8e04c-23be-49c9-a17a-2421e8ea74f7"}),
        ),
    ];
    for (stage, field) in fields {
        let record = Record {
            timestamp: 100,
            identity: Attempt {
                connection: connection_hash("one"),
                epoch: 1,
                attempt: uuid::Uuid::new_v4(),
            },
            stage,
            outcome: Outcome::Failed,
            detail: serde_json::from_value(field).unwrap(),
        };
        assert!(!record.valid(), "{stage:?}");
    }
}

#[test]
fn each_stage_group_accepts_its_complete_allowed_field_set() {
    use crate::runtime::diagnostics::Stage;
    let network = Details {
        http_status: Some(400),
        oauth_code: Some(90009),
        oauth_error: Some(OAuthError::InvalidRequest),
        error_codes: vec![90009],
        trace_id: Some(uuid::Uuid::new_v4()),
        request_id: Some(uuid::Uuid::new_v4()),
        correlation_id: Some(uuid::Uuid::new_v4()),
        elapsed_ms: Some(5),
        timed_out: Some(false),
        error: Some(ErrorKind::Http),
        rejected_field: Some(RejectedField::Resource),
        description: Description::for_code(90009),
        ..Details::default()
    };
    for stage in [
        Stage::Discovery,
        Stage::TokenExchange,
        Stage::IdVerify,
        Stage::Refresh,
        Stage::UpstreamRequest,
    ] {
        assert!(network.valid_for(stage), "{stage:?}");
    }
    let callback = Details {
        http_status: None,
        callback_outcome: Some(crate::CallbackOutcome::ProviderError),
        ..network
    };
    assert!(callback.valid_for(Stage::Callback));
    let limited = Details {
        os_error: Some(8),
        elapsed_ms: Some(5),
        timed_out: Some(false),
        rejected_field: Some(RejectedField::Redirect),
        error: Some(ErrorKind::Transport),
        ..Details::default()
    };
    assert!(limited.valid_for(Stage::AuthorizeOpened) && limited.valid_for(Stage::AdapterConnect));
    let storage = Details {
        timed_out: None,
        ..limited
    };
    for stage in [
        Stage::KeyWrite,
        Stage::FileWrite,
        Stage::Retire,
        Stage::Cleanup,
        Stage::IndexRead,
        Stage::RecordRead,
        Stage::Decrypt,
        Stage::BindingCheck,
        Stage::ReSave,
    ] {
        assert!(storage.valid_for(stage), "{stage:?}");
    }
}

#[test]
fn response_headers_keep_trace_request_and_correlation_ids_independent() {
    let response = reqwest::Response::from(
        axum::http::Response::builder()
            .status(401)
            .header("request-id", "a6a06d91-8a97-4b44-8f04-29539bdfd64c")
            .header("trace-id", "5de8e04c-23be-49c9-a17a-2421e8ea74f7")
            .header(
                "x-ms-correlation-request-id",
                "5f3465ab-bd71-4997-af9a-12c38d850ee5",
            )
            .body(reqwest::Body::from("TOKEN_SECRET"))
            .unwrap(),
    );
    let value = serde_json::to_value(Details::http(&response)).unwrap();
    assert_eq!(value["request_id"], "a6a06d91-8a97-4b44-8f04-29539bdfd64c");
    assert_eq!(value["trace_id"], "5de8e04c-23be-49c9-a17a-2421e8ea74f7");
    assert_eq!(
        value["correlation_id"],
        "5f3465ab-bd71-4997-af9a-12c38d850ee5"
    );
}

#[test]
fn invalid_target_maps_to_a_safe_oauth_value_without_provider_text() {
    let details = Details::provider(
        &serde_json::json!({
            "error": "invalid_target",
            "error_description": "TOKEN_SECRET RESOURCE_SECRET"
        }),
        400,
    );
    let serialized = serde_json::to_value(&details).unwrap();
    assert_eq!(serialized["oauth_error"], "invalid_target");
    assert!(details.valid_for(crate::runtime::diagnostics::Stage::TokenExchange));
    assert!(!serialized.to_string().contains("SECRET"));
}

#[test]
fn leading_aadsts_code_without_array_is_numeric_and_uses_only_canonical_description() {
    let mut details = Details::provider(
        &serde_json::json!({
            "error": "invalid_target",
            "error_description": "AADSTS90009: TOKEN_SECRET"
        }),
        400,
    );
    details.http_status = None;
    assert_eq!(details.oauth_error, Some(OAuthError::InvalidTarget));
    assert_eq!(details.oauth_code, Some(90009));
    assert_eq!(details.description, Description::for_code(90009));
    assert!(details.error_codes.is_empty());
    assert!(details.valid_for(crate::runtime::diagnostics::Stage::Callback));
    assert!(!serde_json::to_string(&details).unwrap().contains("SECRET"));
}

#[test]
fn provider_code_array_has_precedence_over_aadsts_description_prefix() {
    let details = Details::provider(
        &serde_json::json!({
            "error_codes": [7000218],
            "error_description": "AADSTS90009: TOKEN_SECRET"
        }),
        400,
    );
    assert_eq!(details.oauth_code, Some(7000218));
    assert_eq!(details.error_codes, vec![7000218]);
    assert_eq!(details.description, Description::for_code(7000218));
    let empty = Details::provider(
        &serde_json::json!({
            "error_codes": [],
            "error_description": "AADSTS90009: TOKEN_SECRET"
        }),
        400,
    );
    assert!(empty.oauth_code.is_none() && empty.description.is_none());
}

#[test]
fn aadsts_description_prefix_rejects_malformed_and_unbounded_numbers() {
    for prefix in [
        "AADSTS:",
        "AADSTS-8:",
        "AADSTS+8:",
        "AADSTS 8:",
        "AADSTS4294967296:",
        "AADSTS90009X:",
        "AADSTS90009",
        "TOKEN_SECRET AADSTS90009:",
    ] {
        let details = Details::provider(&serde_json::json!({"error_description": prefix}), 400);
        assert!(
            details.oauth_code.is_none() && details.description.is_none(),
            "{prefix}"
        );
    }
    let unknown = Details::provider(
        &serde_json::json!({
            "error_description": "AADSTS4294967295: TOKEN_SECRET"
        }),
        400,
    );
    assert_eq!(unknown.oauth_code, Some(u32::MAX));
    assert!(unknown.description.is_none());
    assert!(!serde_json::to_string(&unknown).unwrap().contains("SECRET"));
}
