use serde_json::json;

use super::*;

fn status() -> Value {
    json!({
        "config_version": "c0ffee",
        "archive": { "bytes": 3 * 1024 * 1024, "quota_bytes": 500u64 << 30, "used_percent": 0.0,
                     "oldest_day": "2026-12-01", "newest_day": "2026-12-20" },
        "hot": { "enabled": true, "days": 3, "bytes": 2048, "days_behind": 1, "hot_behind": true },
        "sink": { "healthy": true, "outbox_depth": 4 },
        "immutability": { "state": "verified", "backend": "azure", "verified_at": "2026-12-21T09:00:00.000000Z" },
        "bridges": { "tracked": false }
    })
}

fn export(complete: bool, days: Value) -> Value {
    json!({
        "export_id": "id-1",
        "target": "/var/push-audit-exports/c1",
        "package": { "records": 7, "label": "Confidential", "expires_at": "2027-01-20T00:00:00.000000Z" },
        "report": { "complete": complete, "days": days }
    })
}

#[test]
fn sizes_are_shown_as_a_person_reads_them() {
    assert_eq!(human_bytes(0), "0 B");
    assert_eq!(human_bytes(1023), "1023 B");
    assert_eq!(human_bytes(1536), "1.5 KiB");
    assert_eq!(human_bytes(500 << 30), "500.0 GiB");
    assert!(human_bytes(u64::MAX).ends_with("TiB"));
}

#[test]
fn the_status_names_the_archive_the_hot_store_the_sink_and_the_lock() {
    let shown = render_status(&status());

    assert!(shown.contains("settings c0ffee"));
    assert!(shown.contains("3.0 MiB of 500.0 GiB"));
    assert!(shown.contains("days 2026-12-01 to 2026-12-20"));
    assert!(shown.contains("on, 3 days, 2.0 KiB, 1 finalized days not loaded"));
    assert!(shown.contains("healthy, 4 records waiting"));
    assert!(shown.contains("verified (azure) at 2026-12-21"));
    assert!(shown.contains("not tracked"));
}

#[test]
fn a_sick_trail_is_shown_as_sick() {
    let mut sick = status();
    sick["sink"] =
        json!({ "healthy": false, "outbox_depth": 9, "outage_since": "2026-12-21T08:00:00Z" });
    sick["immutability"] = json!({ "state": "unverified", "backend": "file" });
    sick["hot"] = json!({ "enabled": false });
    sick["archive"] = json!({ "bytes": 0, "quota_bytes": 1, "used_percent": 0.0 });

    let shown = render_status(&sick);

    assert!(shown.contains("NOT healthy, outage since 2026-12-21T08:00:00Z, 9 records waiting"));
    assert!(shown.contains("UNVERIFIED (file)"));
    assert!(shown.contains("Hot store:    off"));
    assert!(shown.contains("no days yet"));
}

#[test]
fn a_complete_export_says_so() {
    let done = export(
        true,
        json!([{ "day": "2026-12-19", "source": "hot", "records": 7 }]),
    );

    let shown = render_export(&done);

    assert!(shown.contains("Export id-1 written to /var/push-audit-exports/c1/id-1/"));
    assert!(shown.contains("Records: 7. Label: Confidential. Expires: 2027-01-20"));
    assert!(shown.contains("Complete: every day was read and verified."));
    assert!(is_complete(&done));
}

#[test]
fn an_incomplete_export_names_its_gaps_open_days_and_notes() {
    let days = json!([
        { "day": "2026-12-18", "source": "gap", "gap": "not_finalized" },
        { "day": "2026-12-19", "source": "gap", "gap": "unverified", "problems": "object is missing" },
        { "day": "2026-12-20", "source": "archive", "notes": ["hot_failed_verification"] },
        { "day": "2026-12-21", "source": "open" },
        { "day": "2026-12-22", "source": "hot" }
    ]);
    let partial = export(false, days);

    let shown = render_export(&partial);

    assert!(shown.contains("INCOMPLETE"));
    assert!(shown.contains("2026-12-18: gap, not finalized"));
    assert!(shown.contains("2026-12-19: gap, unverified (object is missing)"));
    assert!(shown.contains("2026-12-20: read, with notes [hot_failed_verification]"));
    assert!(shown.contains("2026-12-21: the day is still open"));
    assert!(!shown.contains("2026-12-22"));
    assert!(!is_complete(&partial));
}

#[test]
fn a_complete_export_with_notes_lists_them() {
    let done = export(
        true,
        json!([{ "day": "2026-12-19", "source": "archive", "notes": ["hot_mismatch"] }]),
    );

    let shown = render_export(&done);

    assert!(shown.contains("Complete. Notes:"));
    assert!(shown.contains("[hot_mismatch]"));
}

fn load(loaded: Value, skipped: Value, busy: Value) -> Value {
    json!({ "loaded": loaded, "skipped": skipped, "busy": busy, "expires_at": "2027-01-04T00:00:00.000000Z" })
}

#[test]
fn a_load_says_what_came_back_and_until_when() {
    let done = load(
        json!([{ "day": "2026-12-01", "records": 4 }, { "day": "2026-12-02", "records": 3 }]),
        json!([{ "day": "2026-12-03", "reason": "already_loaded" }]),
        json!([]),
    );

    let text = render_load(&done);

    assert!(
        text.contains("Loaded 2 days (7 records) until 2027-01-04"),
        "{text}"
    );
    assert!(text.contains("2026-12-03: already loaded"), "{text}");
    assert!(is_fully_loaded(&done));
}

#[test]
fn a_day_that_is_not_finalized_or_busy_means_the_load_is_not_whole() {
    let not_finalized = load(
        json!([]),
        json!([{ "day": "2026-12-03", "reason": "not_finalized" }]),
        json!([]),
    );
    let busy = load(json!([]), json!([]), json!(["2026-12-04"]));

    assert!(!is_fully_loaded(&not_finalized));
    assert!(render_load(&not_finalized).contains("2026-12-03: not finalized"));
    assert!(!is_fully_loaded(&busy));
    assert!(render_load(&busy).contains("2026-12-04: another loader holds it"));
}

#[test]
fn a_loan_that_was_held_already_is_shown_with_the_end_that_counts() {
    let mut done = load(json!([]), json!([]), json!([]));
    done["extended"] =
        json!([{ "day": "2026-12-05", "expires_at": "2027-02-01T00:00:00.000000Z" }]);

    let text = render_load(&done);

    assert!(
        text.contains("2026-12-05: loan kept until 2027-02-01"),
        "{text}"
    );
}
