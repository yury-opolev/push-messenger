use push_audit::Hash;
use push_audit::record::Day;

use super::*;
use crate::archive::ledger::{ChainStart, FinalizedDay};

fn args(line: &str) -> Vec<String> {
    line.split_whitespace().map(str::to_string).collect()
}

fn added(day: &str) -> FinalizedDay {
    FinalizedDay {
        shard: 0,
        day: day.parse().unwrap(),
        manifest: Hash([1; 32]),
        generation: 1,
        parts: Vec::new(),
    }
}

#[test]
fn a_rebuild_is_a_dry_run_unless_apply_is_given() {
    assert_eq!(parse(&args("rebuild")), Ok(Mode::DryRun));
    assert_eq!(parse(&args("rebuild --apply")), Ok(Mode::Apply));
    assert!(parse(&args("rebuild --force")).is_err());
    assert!(parse(&args("repair")).is_err());
    assert!(parse(&[]).is_err());
}

#[test]
fn a_manifest_name_gives_its_generation() {
    assert_eq!(
        generation_of("manifests/0/2026-12-01/00000000000000000007.json"),
        Some(7)
    );
    assert_eq!(generation_of("manifests/0/2026-12-01/seven.json"), None);
    assert_eq!(generation_of("manifests/0/2026-12-01/7.txt"), None);
}

#[test]
fn the_report_says_what_was_or_would_be_added() {
    let day: Day = "2026-12-01".parse().unwrap();
    let plan = Plan {
        start: Some(ChainStart {
            shard: 0,
            day,
            genesis: Hash([9; 32]),
        }),
        days: vec![added("2026-12-01"), added("2026-12-02")],
    };

    let dry = Report {
        plan: plan.clone(),
        applied: false,
        outbox_rows: 3,
    }
    .render();
    let done = Report {
        plan,
        applied: true,
        outbox_rows: 0,
    }
    .render();
    let nothing = Report {
        plan: Plan {
            start: None,
            days: Vec::new(),
        },
        applied: false,
        outbox_rows: 0,
    }
    .render();

    assert!(dry.contains("Would add 2 finalized days, 2026-12-01 to 2026-12-02"));
    assert!(dry.contains("Chain start: 2026-12-01") && dry.contains("--apply"));
    assert!(done.contains("Added 2 finalized days") && !done.contains("dry run"));
    assert!(nothing.contains("Nothing to do"));
    assert!(dry.contains("Would delete 3 outbox rows"));
}
