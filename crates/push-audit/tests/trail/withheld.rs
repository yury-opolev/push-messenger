//! A withheld line replaces an expired record and keeps the chain verifiable.

use push_audit::{
    ArchiveDay, Hash, Manifest, ManifestObject, Problem, verify_day, verify_export_day,
    verify_export_lines, verify_lines, withhold,
};

use crate::chain::{archive, lines, object};

/// The day with line `index` (zero-based) withheld, in one object listed truthfully.
fn withheld(day: &ArchiveDay, index: usize) -> ArchiveDay {
    let mut all = lines(day);
    all[index] = withhold(&all[index], "retention_expired").unwrap();
    let object = object("part-0", &all);
    let manifest = Manifest {
        objects: vec![ManifestObject::describe(&object.name, &object.text)],
        ..day.manifest.clone()
    };
    ArchiveDay {
        manifest,
        objects: vec![object],
    }
}

#[test]
fn a_withheld_line_keeps_the_day_verifiable_and_hides_the_record() {
    let day = archive("2026-12-20", Hash::ZERO, 8);

    let stubbed = withheld(&day, 2);

    let verification = verify_export_day(Hash::ZERO, &stubbed);
    assert_eq!(verification.problems, Vec::new());
    assert_eq!(verification.records, 8);
    let stub = stubbed.objects[0].text.lines().nth(2).unwrap();
    assert!(
        stub.contains("\"withheld\":\"retention_expired\""),
        "{stub}"
    );
    assert!(!stub.contains("hello"), "{stub}");
}

#[test]
fn the_last_line_can_be_withheld() {
    let day = archive("2026-12-20", Hash::ZERO, 8);

    assert_eq!(
        verify_export_day(Hash::ZERO, &withheld(&day, 7)).problems,
        Vec::new()
    );
}

#[test]
fn a_stub_with_a_wrong_link_or_position_is_found() {
    let day = archive("2026-12-20", Hash::ZERO, 8);
    let mut stubbed = withheld(&day, 2);
    let text = stubbed.objects[0].text.clone();
    let stub = text.lines().nth(2).unwrap();
    let relinked = stub.replace("\"seq\":3", "\"seq\":4");
    stubbed.objects[0].text = text.replace(stub, &relinked);
    stubbed.manifest.objects = vec![ManifestObject::describe("part-0", &stubbed.objects[0].text)];

    let problems = verify_export_day(Hash::ZERO, &stubbed).problems;

    assert!(
        problems.contains(&Problem::Gap {
            expected: 3,
            found: 4
        }),
        "{problems:?}"
    );
}

#[test]
fn a_stub_that_does_not_link_to_the_line_before_it_is_found() {
    let day = archive("2026-12-20", Hash::ZERO, 8);
    let mut stubbed = withheld(&day, 2);
    let text = stubbed.objects[0].text.clone();
    let stub = text.lines().nth(2).unwrap();
    let wrong = Hash::of(&[b"elsewhere"]).to_string();
    let previous = text.lines().nth(1).unwrap();
    let before = previous.split("\"hash\":\"").nth(1).unwrap()[..64].to_string();
    stubbed.objects[0].text = text.replace(stub, &stub.replace(&before, &wrong));
    stubbed.manifest.objects = vec![ManifestObject::describe("part-0", &stubbed.objects[0].text)];

    let problems = verify_export_day(Hash::ZERO, &stubbed).problems;

    assert!(
        problems.contains(&Problem::BrokenLink { seq: 3 }),
        "{problems:?}"
    );
}

#[test]
fn only_a_chained_line_can_be_withheld() {
    assert!(withhold("{\"not\":\"a record\"}", "retention_expired").is_err());
    assert!(withhold("not json", "retention_expired").is_err());
    let day = archive("2026-12-20", Hash::ZERO, 2);
    assert!(withhold(&lines(&day)[0], "not a label").is_err());
}

#[test]
fn an_export_lists_its_stubs_and_an_archive_or_the_hot_store_refuses_them() {
    let day = archive("2026-12-20", Hash::ZERO, 8);
    let stubbed = withheld(&day, 2);
    let lines: Vec<String> = stubbed.objects[0]
        .text
        .lines()
        .map(str::to_string)
        .collect();

    let export = verify_export_day(Hash::ZERO, &stubbed);
    let by_lines = verify_export_lines(&stubbed.manifest, &lines);
    let archive_day = verify_day(Hash::ZERO, &stubbed);
    let hot = verify_lines(&stubbed.manifest, &lines);

    assert_eq!(export.withheld.len(), 1);
    assert_eq!(export.withheld[0].seq, 3);
    assert_eq!(export.withheld[0].reason, "retention_expired");
    assert_eq!(by_lines.withheld, export.withheld);
    let mut check = push_audit::DayCheck::new(Hash::ZERO, stubbed.manifest.clone());
    check.object(&stubbed.objects[0]);
    let streamed = check.finish();
    for refused in [archive_day, hot, streamed] {
        assert!(
            refused
                .problems
                .contains(&Problem::WithheldNotAllowed { seq: 3 }),
            "{:?}",
            refused.problems
        );
        assert!(refused.withheld.is_empty());
    }
}
