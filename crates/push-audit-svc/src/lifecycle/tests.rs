use chrono::TimeDelta;
use push_audit::CONFIG_FILE_VARIABLE;

use super::*;

const TIERED: &str = r#"{"enabled": true, "retention": {"days": 730, "deletedAccountDays": 365},
    "tiering": {"coolAfterDays": 30, "coldAfterDays": 90, "archiveAfterDays": 365},
    "sink": {"primary": {"type": "immutableBlob", "provider": "azure", "container": "trail",
    "keyRef": "trail-key"}}}"#;

const UNTIERED: &str = r#"{"enabled": true, "retention": {"days": 365, "deletedAccountDays": 365},
    "tiering": {"coolAfterDays": null, "coldAfterDays": null},
    "sink": {"primary": {"type": "immutableBlob", "provider": "azure", "container": "trail",
    "keyRef": "trail-key"}}}"#;

fn policy_of(settings: &str, url: &str) -> anyhow::Result<String> {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), settings).unwrap();
    let path = file.path().to_str().unwrap().to_string();
    command(&|name| match name {
        CONFIG_FILE_VARIABLE => Some(path.clone()),
        ARCHIVE_URL => Some(url.to_string()),
        _ => None,
    })
}

fn parsed(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

#[test]
fn the_policy_of_tiered_settings_matches_its_golden_file() {
    let url = "https://account.blob.core.windows.net/audit-trail/push";

    let printed = policy_of(TIERED, url).unwrap();

    let golden = include_str!("../../tests/fixtures/lifecycle-tiered.json");
    assert_eq!(parsed(&printed), parsed(golden));
}

#[test]
fn settings_without_tiers_only_delete_a_week_after_the_lock() {
    let url = "https://account.blob.core.windows.net/trail";

    let printed = policy_of(UNTIERED, url).unwrap();

    let golden = include_str!("../../tests/fixtures/lifecycle-untiered.json");
    assert_eq!(parsed(&printed), parsed(golden));
}

#[test]
fn an_archive_that_is_not_azure_or_has_no_container_gets_no_policy() {
    for url in [
        "s3://bucket/trail",
        "file:///var/trail",
        "https://account.blob.core.windows.net/",
    ] {
        let refused = policy_of(UNTIERED, url).unwrap_err().to_string();
        assert!(
            refused.contains("Azure") || refused.contains("container"),
            "{url}: {refused}"
        );
    }
    let missing = command(&|_| None).unwrap_err();
    assert!(!missing.to_string().is_empty());
}

fn old(version: &str, days: i64, tier: Tier) -> ObjectVersion {
    let now: DateTime<Utc> = "2026-12-21T12:00:00Z".parse().unwrap();
    ObjectVersion {
        name: version.into(),
        version: version.into(),
        delete_marker: false,
        written: Some(now - TimeDelta::days(days)),
        tier: Some(tier),
        size: None,
    }
}

fn rules() -> Rules {
    Rules {
        cool_after_days: Some(30),
        cold_after_days: Some(90),
        archive_after_days: Some(365),
        delete_after_days: 737,
        legal_hold: false,
    }
}

fn lag(versions: &[ObjectVersion]) -> Lag {
    let now = "2026-12-21T12:00:00Z".parse().unwrap();
    rules().lag(versions, now)
}

#[test]
fn objects_in_the_tier_of_their_age_are_not_late() {
    let versions = [
        old("a", 5, Tier::Hot),
        old("b", 40, Tier::Cool),
        old("c", 100, Tier::Cold),
        old("d", 400, Tier::Archive),
        old("e", 400, Tier::Rehydrating),
        old("f", 400, Tier::Cold),
        old("g", 32, Tier::Hot),
    ];

    assert_eq!(lag(&versions), Lag::default());
}

#[test]
fn an_object_in_a_warmer_tier_than_its_age_says_is_a_tiering_lag() {
    for late in [
        old("a", 60, Tier::Hot),
        old("b", 120, Tier::Cool),
        old("c", 500, Tier::Hot),
    ] {
        assert_eq!(
            lag(&[late]),
            Lag {
                tiering: true,
                expiry: false
            }
        );
    }
}

#[test]
fn an_object_that_outlived_its_deletion_is_an_expiry_lag() {
    let survivors = [old("a", 741, Tier::Archive)];
    let on_time = [old("a", 738, Tier::Archive)];

    assert!(lag(&survivors).expiry);
    assert!(!lag(&on_time).expiry);
    let unknown = ObjectVersion {
        tier: None,
        ..old("a", 900, Tier::Hot)
    };
    assert_eq!(lag(&[unknown]), Lag::default());
}

#[test]
fn a_legal_hold_explains_an_object_that_outlives_its_deletion() {
    let held = Rules {
        legal_hold: true,
        ..rules()
    };
    let now = "2026-12-21T12:00:00Z".parse().unwrap();

    let lag = held.lag(&[old("a", 900, Tier::Archive)], now);

    assert_eq!(lag, Lag::default());
}

#[test]
fn without_tier_ages_nothing_is_a_tiering_lag() {
    let rules = Rules {
        delete_after_days: 372,
        ..Rules::default()
    };
    let now = "2026-12-21T12:00:00Z".parse().unwrap();

    let lag = rules.lag(&[old("a", 300, Tier::Hot)], now);

    assert_eq!(lag, Lag::default());
}
