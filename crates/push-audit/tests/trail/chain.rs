//! The hash chain and manifests: every kind of tampering is found.

use push_audit::{
    ArchiveDay, ArchiveObject, ChainWriter, Hash, Manifest, ManifestObject, Problem, Segment,
    decode_line, verify_day,
};

use crate::samples::{at, samples};

pub fn segment(day: &str) -> Segment {
    Segment {
        day: day.parse().unwrap(),
        shard: 0,
    }
}

pub fn object(name: &str, lines: &[String]) -> ArchiveObject {
    ArchiveObject {
        name: name.to_string(),
        text: lines.iter().map(|line| format!("{line}\n")).collect(),
    }
}

/// A finalized day: the sample records in two objects, and its manifest.
pub fn archive(day: &str, genesis: Hash, count: usize) -> ArchiveDay {
    let mut writer = ChainWriter::new(segment(day), genesis);
    let lines: Vec<String> = samples()
        .into_iter()
        .take(count)
        .map(|sample| {
            writer
                .append(sample, at("2026-12-20T09:30:01.000000Z"))
                .unwrap()
                .text
        })
        .collect();
    let half = lines.len() / 2;
    let objects = vec![
        object("part-0", &lines[..half]),
        object("part-1", &lines[half..]),
    ];
    let described = objects
        .iter()
        .map(|object| ManifestObject::describe(&object.name, &object.text))
        .collect();
    ArchiveDay {
        manifest: writer.manifest(described),
        objects,
    }
}

/// The lines of all objects, in order.
pub fn lines(day: &ArchiveDay) -> Vec<String> {
    day.objects
        .iter()
        .flat_map(|object| object.text.lines().map(str::to_string))
        .collect()
}

/// The day with its lines replaced, in one object, and a manifest that lists that object
/// truthfully. Only the chain itself can then reveal the change.
fn rewritten(day: &ArchiveDay, lines: &[String]) -> ArchiveDay {
    let object = object("part-0", lines);
    let manifest = Manifest {
        objects: vec![ManifestObject::describe(&object.name, &object.text)],
        ..day.manifest.clone()
    };
    ArchiveDay {
        manifest,
        objects: vec![object],
    }
}

fn problems(day: &ArchiveDay) -> Vec<Problem> {
    verify_day(Hash::ZERO, day).problems
}

#[test]
fn an_untouched_day_verifies() {
    let day = archive("2026-12-20", Hash::ZERO, 8);

    let verification = verify_day(Hash::ZERO, &day);

    assert_eq!(verification.problems, Vec::new());
    assert_eq!(verification.records, 8);
    assert_eq!(verification.next_genesis, day.manifest.hash());
}

#[test]
fn an_edited_record_is_found() {
    let day = archive("2026-12-20", Hash::ZERO, 8);
    let mut changed = lines(&day);
    changed[2] = changed[2].replace("hello again", "goodbye");

    assert_eq!(
        problems(&rewritten(&day, &changed)),
        vec![Problem::Modified { seq: 3 }]
    );
}

#[test]
fn a_deleted_record_is_found() {
    let day = archive("2026-12-20", Hash::ZERO, 8);
    let mut changed = lines(&day);
    changed.remove(3);

    let found = problems(&rewritten(&day, &changed));

    assert!(
        found.contains(&Problem::Gap {
            expected: 4,
            found: 5
        }),
        "{found:?}"
    );
    assert!(found.contains(&Problem::BrokenLink { seq: 5 }), "{found:?}");
    assert!(
        found.contains(&Problem::RecordCount {
            listed: 8,
            found: 7
        }),
        "{found:?}"
    );
}

#[test]
fn an_inserted_record_is_found_even_with_a_valid_hash() {
    let day = archive("2026-12-20", Hash::ZERO, 8);
    let mut changed = lines(&day);
    let mut forger = ChainWriter::new(segment("2026-12-20"), Hash::ZERO);
    for sample in samples().into_iter().take(2) {
        forger
            .append(sample, at("2026-12-20T09:30:01.000000Z"))
            .unwrap();
    }
    let forged = forger
        .append(samples().remove(0), at("2026-12-20T09:31:00.000000Z"))
        .unwrap();
    assert_eq!(
        decode_line(&forged.text).unwrap().prev_hash,
        decode_line(&changed[1]).unwrap().hash
    );
    changed.insert(2, forged.text);

    let found = problems(&rewritten(&day, &changed));

    assert!(
        found.contains(&Problem::OutOfOrder {
            expected: 4,
            found: 3
        }),
        "{found:?}"
    );
    assert!(found.contains(&Problem::BrokenLink { seq: 3 }), "{found:?}");
}

#[test]
fn reordered_records_are_found() {
    let day = archive("2026-12-20", Hash::ZERO, 8);
    let mut changed = lines(&day);
    changed.swap(4, 5);

    let found = problems(&rewritten(&day, &changed));

    assert!(
        found.contains(&Problem::Gap {
            expected: 5,
            found: 6
        }),
        "{found:?}"
    );
    assert!(
        found.contains(&Problem::OutOfOrder {
            expected: 7,
            found: 5
        }),
        "{found:?}"
    );
    assert!(found.contains(&Problem::BrokenLink { seq: 6 }), "{found:?}");
}

#[test]
fn a_removed_last_record_is_found_by_the_manifest() {
    let day = archive("2026-12-20", Hash::ZERO, 8);
    let mut changed = lines(&day);
    changed.pop();

    let found = problems(&rewritten(&day, &changed));

    assert_eq!(
        found,
        vec![
            Problem::RecordCount {
                listed: 8,
                found: 7
            },
            Problem::LastHash
        ]
    );
}

#[test]
fn a_rebuilt_chain_is_found_by_the_manifest() {
    let day = archive("2026-12-20", Hash::ZERO, 8);
    let mut forger = ChainWriter::new(segment("2026-12-20"), Hash::ZERO);
    let mut forged = samples();
    forged.truncate(8);
    forged[0].config_version = "forged".to_string();
    let changed: Vec<String> = forged
        .into_iter()
        .map(|sample| {
            forger
                .append(sample, at("2026-12-20T09:30:01.000000Z"))
                .unwrap()
                .text
        })
        .collect();

    let found = problems(&rewritten(&day, &changed));

    assert_eq!(found, vec![Problem::FirstHash, Problem::LastHash]);
}

#[test]
fn a_changed_missing_or_unlisted_object_is_found() {
    let mut day = archive("2026-12-20", Hash::ZERO, 8);
    day.objects[1].text.push('\n');
    let extra = ArchiveObject {
        name: "part-9".to_string(),
        text: String::new(),
    };
    day.objects.push(extra);
    let found = problems(&day);
    assert!(
        found.contains(&Problem::ObjectChanged {
            name: "part-1".to_string()
        }),
        "{found:?}"
    );
    assert!(
        found.contains(&Problem::ObjectUnlisted {
            name: "part-9".to_string()
        }),
        "{found:?}"
    );

    day.objects.remove(0);
    let found = problems(&day);
    assert!(
        found.contains(&Problem::ObjectMissing {
            name: "part-0".to_string()
        }),
        "{found:?}"
    );
}

#[test]
fn an_unreadable_line_is_found() {
    let day = archive("2026-12-20", Hash::ZERO, 4);
    let mut changed = lines(&day);
    changed[1] = "{\"v\":1".to_string();

    let found = problems(&rewritten(&day, &changed));

    assert!(
        found.iter().any(|problem| matches!(
            problem,
            Problem::Unreadable { object, line: 2, .. } if object == "part-0"
        )),
        "{found:?}"
    );
}

#[test]
fn a_sequence_number_at_its_limit_is_found() {
    let day = archive("2026-12-20", Hash::ZERO, 2);
    let mut changed = lines(&day);
    changed[1] = changed[1].replace("\"seq\":2", &format!("\"seq\":{}", u64::MAX));

    let found = problems(&rewritten(&day, &changed));

    assert!(
        found.contains(&Problem::SequenceOverflow { seq: u64::MAX }),
        "{found:?}"
    );
}

#[test]
fn a_line_with_a_repeated_key_is_unreadable() {
    let day = archive("2026-12-20", Hash::ZERO, 2);
    let mut changed = lines(&day);
    changed[0] = changed[0].replacen('{', "{\"seq\":1,", 1);

    let found = problems(&rewritten(&day, &changed));

    assert!(
        found.iter().any(|problem| matches!(
            problem,
            Problem::Unreadable { line: 1, reason, .. } if reason.contains("duplicate")
        )),
        "{found:?}"
    );
}

#[test]
fn a_record_of_another_day_is_found() {
    let day = archive("2026-12-20", Hash::ZERO, 4);
    let other = archive("2026-12-21", Hash::ZERO, 4);
    let mut changed = lines(&day);
    changed[0] = lines(&other)[0].clone();

    let found = problems(&rewritten(&day, &changed));

    assert!(
        found.contains(&Problem::WrongSegment { seq: 1 }),
        "{found:?}"
    );
}

#[test]
fn an_altered_manifest_cannot_pass_as_the_anchored_one() {
    let day = archive("2026-12-20", Hash::ZERO, 4);
    let text = day.manifest.encode();
    let altered = [
        text.replacen('{', "{\"note\":\"x\",", 1),
        text.replacen("{\"name\":", "{\"extra\":1,\"name\":", 1),
    ];

    for text in altered {
        assert!(Manifest::decode(&text).is_err(), "{text}");
    }
    assert_eq!(Manifest::decode(&text).unwrap().hash(), day.manifest.hash());
}

#[test]
fn a_manifest_reads_back_as_itself() {
    let day = archive("2026-12-20", Hash::ZERO, 4);

    let text = day.manifest.encode();

    assert_eq!(Manifest::decode(&text).unwrap(), day.manifest);
    assert!(
        text.starts_with(r#"{"day":"2026-12-20","first_hash":""#),
        "{text}"
    );
    assert!(Manifest::decode("{}").is_err());
    let repeated = text.replacen('{', "{\"records\":0,", 1);
    assert!(Manifest::decode(&repeated).is_err());
}

#[test]
fn a_resumed_writer_continues_the_chain_it_left() {
    let whole = archive("2026-12-20", Hash::ZERO, 6);
    let written = lines(&whole);
    let first = decode_line(&written[0]).unwrap();
    let last = decode_line(&written[2]).unwrap();

    let mut resumed = ChainWriter::resume(segment("2026-12-20"), Hash::ZERO, &first, &last);
    let rest: Vec<String> = samples()
        .into_iter()
        .skip(3)
        .take(3)
        .map(|sample| {
            let at = at("2026-12-20T09:30:01.000000Z");
            resumed.append(sample, at).unwrap().text
        })
        .collect();

    assert_eq!(resumed.segment(), segment("2026-12-20"));
    assert_eq!(rest, written[3..].to_vec());
    let objects = whole.manifest.objects.clone();
    assert_eq!(resumed.manifest(objects), whole.manifest);
}
