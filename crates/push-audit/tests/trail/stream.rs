//! Verifying a day object by object finds what verifying it whole finds.

use push_audit::{
    ArchiveDay, ChainCheck, DayCheck, Hash, ManifestObject, Problem, Verification, verify_day,
};

use crate::chain::{archive, object, segment};

/// Checks `day` with [`DayCheck`], feeding its objects in their order.
fn streamed(genesis: Hash, day: &ArchiveDay) -> Verification {
    let mut check = DayCheck::new(genesis, day.manifest.clone());
    for object in &day.objects {
        check.object(object);
    }
    check.finish()
}

#[test]
fn an_untouched_day_verifies_as_it_does_whole() {
    let day = archive("2026-12-20", Hash::ZERO, 8);

    let mut check = DayCheck::new(Hash::ZERO, day.manifest.clone());
    assert_eq!(check.next_name(), Some("part-0"));
    check.object(&day.objects[0]);
    assert_eq!(check.next_name(), Some("part-1"));
    check.object(&day.objects[1]);
    assert_eq!(check.next_name(), None);

    let verification = check.finish();
    assert_eq!(verification, verify_day(Hash::ZERO, &day));
    assert!(verification.problems.is_empty());
}

#[test]
fn a_changed_missing_or_unlisted_object_and_a_wrong_link_are_found() {
    let day = archive("2026-12-20", Hash::ZERO, 8);
    let mut changed = day.clone();
    changed.objects[1].text.push_str(&day.objects[1].text);
    let mut missing = day.clone();
    missing.objects.pop();
    let mut unlisted = day.clone();
    unlisted.objects.insert(0, object("extra", &[]));

    let found = |day: &ArchiveDay, genesis: Hash| streamed(genesis, day).problems;

    assert!(
        found(&changed, Hash::ZERO).contains(&Problem::ObjectChanged {
            name: "part-1".into()
        })
    );
    assert!(
        found(&missing, Hash::ZERO).contains(&Problem::ObjectMissing {
            name: "part-1".into()
        })
    );
    assert!(
        found(&unlisted, Hash::ZERO).contains(&Problem::ObjectUnlisted {
            name: "extra".into()
        })
    );
    let other = Hash::of(&[b"another day"]);
    assert!(matches!(
        found(&day, other).first(),
        Some(Problem::ManifestLink { .. })
    ));
}

#[test]
fn an_object_listed_twice_or_one_past_the_list_is_found() {
    let mut day = archive("2026-12-20", Hash::ZERO, 8);
    let first = day.manifest.objects[0].clone();
    day.manifest.objects.push(first);
    day.objects.push(day.objects[0].clone());
    let mut past = archive("2026-12-20", Hash::ZERO, 8);
    past.objects.push(object("late", &[]));

    assert!(
        streamed(Hash::ZERO, &day)
            .problems
            .contains(&Problem::DuplicateListed {
                name: "part-0".into()
            })
    );
    assert!(
        streamed(Hash::ZERO, &past)
            .problems
            .contains(&Problem::ObjectUnlisted {
                name: "late".into()
            })
    );
}

#[test]
fn a_chain_check_walks_objects_as_they_are_built() {
    let day = archive("2026-12-20", Hash::ZERO, 8);
    let mut chain = ChainCheck::new(segment("2026-12-20"), Hash::ZERO);
    assert_eq!((chain.first_hash(), chain.last_hash()), (None, None));

    for object in &day.objects {
        chain.object(object);
    }

    assert!(chain.problems().is_empty());
    assert_eq!(chain.records(), day.manifest.records);
    assert_eq!(chain.first_hash(), day.manifest.first_hash);
    assert_eq!(chain.last_hash(), day.manifest.last_hash);
    let mut broken = ChainCheck::new(segment("2026-12-20"), Hash::of(&[b"elsewhere"]));
    broken.object(&day.objects[0]);
    assert_eq!(broken.problems(), [Problem::BrokenLink { seq: 1 }]);
    let described = ManifestObject::describe("part-0", &day.objects[0].text);
    assert_eq!(described, day.manifest.objects[0]);
}
