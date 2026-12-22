use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};

use super::*;

#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<(String, String)>>>);

/// A server that answers every call with `status` and `body`, and notes the bearer and body.
async fn serve(status: u16, body: Value) -> (String, Seen) {
    let seen = Seen::default();
    let answer = move |State(seen): State<Seen>, headers: HeaderMap, request: Bytes| {
        let body = body.clone();
        async move {
            let bearer = headers
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                .unwrap_or("")
                .to_string();
            let sent = String::from_utf8_lossy(&request).to_string();
            seen.0.lock().unwrap().push((bearer, sent));
            (StatusCode::from_u16(status).unwrap(), axum::Json(body))
        }
    };
    let app = Router::new()
        .route("/v1/audit/status", get(answer.clone()))
        .route("/v1/audit/exports", post(answer.clone()))
        .route("/v1/audit/loads", post(answer.clone()))
        .route("/v1/audit/erasures", post(answer))
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, seen)
}

struct Run {
    code: u8,
    out: String,
    err: String,
}

async fn run_with(line: &str, environment: &[(&str, &str)]) -> Run {
    let args: Vec<String> = line.split_whitespace().map(str::to_string).collect();
    let values: BTreeMap<String, String> = environment
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(&args, &|name| values.get(name).cloned(), &mut out, &mut err).await;
    Run {
        code,
        out: String::from_utf8(out).unwrap(),
        err: String::from_utf8(err).unwrap(),
    }
}

fn status_body() -> Value {
    json!({
        "config_version": "c0ffee",
        "archive": { "bytes": 0, "quota_bytes": 1u64 << 30, "used_percent": 0.0 },
        "hot": { "enabled": false },
        "sink": { "healthy": true, "outbox_depth": 0 },
        "immutability": { "state": "verified", "backend": "azure" },
        "bridges": { "tracked": false }
    })
}

fn export_body(complete: bool) -> Value {
    json!({
        "export_id": "id-1",
        "target": "/var/push-audit-exports/c1",
        "package": { "records": 2, "label": "Confidential", "expires_at": "2027-01-20" },
        "report": { "complete": complete, "days": [] }
    })
}

const EXPORT: &str =
    "audit export --from 2026-12-01 --to 2026-12-02 --out /var/push-audit-exports/c1";

#[tokio::test]
async fn the_status_is_printed_for_a_person_or_as_json_and_the_bearer_is_sent() {
    let (url, seen) = serve(200, status_body()).await;
    let environment = [
        ("PUSH_ADMIN_URL", url.as_str()),
        ("PUSH_ADMIN_TOKEN", "operator-secret"),
    ];

    let plain = run_with("audit status", &environment).await;
    let json = run_with("audit status --json", &environment).await;

    assert_eq!(plain.code, DONE);
    assert!(plain.out.contains("Audit trail, settings c0ffee"));
    assert_eq!(json.code, DONE);
    assert_eq!(
        serde_json::from_str::<Value>(&json.out).unwrap(),
        status_body()
    );
    let calls = seen.0.lock().unwrap();
    assert!(
        calls
            .iter()
            .all(|(bearer, _)| bearer == "Bearer operator-secret")
    );
    assert!(!plain.out.contains("operator-secret") && !plain.err.contains("operator-secret"));
}

#[tokio::test]
async fn an_export_sends_its_filters_and_a_complete_one_ends_with_0() {
    let (url, seen) = serve(200, export_body(true)).await;
    let environment = [("PUSH_ADMIN_URL", url.as_str()), ("PUSH_ADMIN_TOKEN", "t")];
    let user = "00000000-0000-0000-0000-000000000002";

    let done = run_with(&format!("{EXPORT} --user {user} --as member"), &environment).await;

    assert_eq!(done.code, DONE);
    assert!(
        done.out
            .contains("Export id-1 written to /var/push-audit-exports/c1/id-1/")
    );
    let calls = seen.0.lock().unwrap();
    let sent: Value = serde_json::from_str(&calls[0].1).unwrap();
    assert_eq!(sent["from"], "2026-12-01");
    assert_eq!(sent["target"], "/var/push-audit-exports/c1");
    assert_eq!(sent["actor"], json!({ "id": user, "mode": "member" }));
    assert!(sent.get("conversation").is_none());
}

#[tokio::test]
async fn an_export_with_gaps_ends_with_4_in_both_forms() {
    let (url, _) = serve(200, export_body(false)).await;
    let environment = [("PUSH_ADMIN_URL", url.as_str()), ("PUSH_ADMIN_TOKEN", "t")];

    let plain = run_with(EXPORT, &environment).await;
    let json = run_with(&format!("{EXPORT} --json"), &environment).await;

    assert_eq!(plain.code, GAPS);
    assert!(plain.out.contains("INCOMPLETE"));
    assert_eq!(json.code, GAPS);
}

#[tokio::test]
async fn a_server_that_refuses_ends_with_3_and_says_why_on_stderr() {
    for (status, code) in [
        (401, "unauthorized"),
        (403, "forbidden"),
        (400, "target_not_allowed"),
    ] {
        let (url, _) = serve(status, json!({ "error": code, "message": "no" })).await;
        let environment = [("PUSH_ADMIN_URL", url.as_str()), ("PUSH_ADMIN_TOKEN", "t")];

        let refused = run_with(EXPORT, &environment).await;

        assert_eq!(refused.code, REFUSED, "{status}");
        assert!(refused.err.contains(code), "{}", refused.err);
        assert!(refused.out.is_empty());
    }
}

#[tokio::test]
async fn a_server_that_fails_or_is_down_ends_with_1() {
    let (url, _) = serve(503, json!({ "error": "unavailable", "message": "later" })).await;

    let failed = run_with(
        "audit status",
        &[("PUSH_ADMIN_URL", &url), ("PUSH_ADMIN_TOKEN", "t")],
    )
    .await;
    let down = run_with(
        "audit status",
        &[
            ("PUSH_ADMIN_URL", "http://127.0.0.1:1"),
            ("PUSH_ADMIN_TOKEN", "t"),
        ],
    )
    .await;

    assert_eq!((failed.code, down.code), (FAILED, FAILED));
    assert!(down.err.contains("cannot be reached"));
}

#[tokio::test]
async fn a_missing_server_or_credential_and_both_credentials_end_with_2() {
    let no_server = run_with("audit status", &[("PUSH_ADMIN_TOKEN", "t")]).await;
    let no_token = run_with("audit status", &[("PUSH_ADMIN_URL", "http://127.0.0.1:1")]).await;
    let both = run_with(
        "audit status",
        &[
            ("PUSH_ADMIN_URL", "http://127.0.0.1:1"),
            ("PUSH_ADMIN_TOKEN", "a"),
            ("PUSH_ADMIN_ENTRA_TOKEN", "b"),
        ],
    )
    .await;
    let flag_and_variable = run_with(
        "audit status --server http://127.0.0.1:1",
        &[
            ("PUSH_ADMIN_TOKEN", "a"),
            ("PUSH_ADMIN_TOKEN_FILE", "/none"),
        ],
    )
    .await;

    assert_eq!(no_server.code, USAGE_ERROR);
    assert!(no_server.err.contains("--server"));
    assert_eq!(no_token.code, USAGE_ERROR);
    assert!(no_token.err.contains("az account get-access-token"));
    assert_eq!(both.code, USAGE_ERROR);
    assert_eq!(flag_and_variable.code, USAGE_ERROR);
}

#[tokio::test]
async fn an_entra_token_and_a_token_file_are_used_as_the_bearer() {
    let (url, seen) = serve(200, status_body()).await;
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), "from-a-file\n").unwrap();

    let entra = run_with(
        "audit status",
        &[
            ("PUSH_ADMIN_URL", &url),
            ("PUSH_ADMIN_ENTRA_TOKEN", "entra-jwt"),
        ],
    )
    .await;
    let filed = run_with(
        "audit status",
        &[
            ("PUSH_ADMIN_URL", &url),
            ("PUSH_ADMIN_TOKEN_FILE", file.path().to_str().unwrap()),
        ],
    )
    .await;

    assert_eq!((entra.code, filed.code), (DONE, DONE));
    let bearers: Vec<String> = seen
        .0
        .lock()
        .unwrap()
        .iter()
        .map(|(bearer, _)| bearer.clone())
        .collect();
    assert_eq!(bearers, ["Bearer entra-jwt", "Bearer from-a-file"]);
}

#[tokio::test]
async fn help_prints_the_usage_and_a_bad_command_ends_with_2() {
    let help = run_with("--help", &[]).await;
    let bad = run_with("audit export --from 2026-12-01", &[]).await;

    assert_eq!(help.code, DONE);
    assert!(help.out.contains("push-admin audit export"));
    assert_eq!(bad.code, USAGE_ERROR);
    assert!(bad.err.contains("--to is required"));
}

#[tokio::test]
async fn a_load_sends_its_days_and_ends_with_4_when_a_day_could_not_be_loaded() {
    let whole = json!({ "loaded": [{ "day": "2026-12-01", "records": 1 }], "skipped": [],
                        "busy": [], "expires_at": "2027-01-04T00:00:00Z" });
    let partial = json!({ "loaded": [], "skipped": [{ "day": "2026-12-01", "reason": "not_finalized" }],
                          "busy": [], "expires_at": "2027-01-04T00:00:00Z" });
    let line = "audit load --from 2026-12-01 --to 2026-12-01";
    let mut codes = Vec::new();
    for answer in [whole, partial] {
        let (url, seen) = serve(200, answer).await;
        let environment = [("PUSH_ADMIN_URL", url.as_str()), ("PUSH_ADMIN_TOKEN", "t")];

        let done = run_with(line, &environment).await;

        codes.push(done.code);
        let sent: Value = serde_json::from_str(&seen.0.lock().unwrap()[0].1).unwrap();
        assert_eq!(sent, json!({ "from": "2026-12-01", "to": "2026-12-01" }));
    }

    assert_eq!(codes, [DONE, GAPS]);
}

#[tokio::test]
async fn an_erase_sends_the_subject_and_prints_the_months_and_a_refusal_ends_with_3() {
    let subject = "00000000-0000-0000-0000-000000000007";
    let (url, seen) = serve(
        200,
        json!({ "subject": subject, "months": ["2026-11", "2026-12"] }),
    )
    .await;
    let environment = [("PUSH_ADMIN_URL", url.as_str()), ("PUSH_ADMIN_TOKEN", "t")];
    let line =
        format!("audit erase --subject {subject} --reason erasure_request --through 2026-12");

    let done = run_with(&line, &environment).await;

    assert_eq!(done.code, DONE);
    assert!(
        done.out.contains("Destroyed the data keys of"),
        "{}",
        done.out
    );
    assert!(done.out.contains("2026-11, 2026-12"));
    let sent: Value = serde_json::from_str(&seen.0.lock().unwrap()[0].1).unwrap();
    assert_eq!(sent["through_month"], "2026-12");
    assert_eq!(sent["reason"], "erasure_request");
    let (url, _) = serve(
        409,
        json!({ "error": "legal_hold", "message": "a legal hold is on" }),
    )
    .await;
    let held = run_with(
        &line,
        &[("PUSH_ADMIN_URL", url.as_str()), ("PUSH_ADMIN_TOKEN", "t")],
    )
    .await;
    assert_eq!(held.code, REFUSED);
    assert!(held.err.contains("legal_hold"), "{}", held.err);
}
