//! A migration that waits for a lock holds up every query behind it, so each new auth migration
//! that touches an existing table gives up after five seconds, and runs again.

use std::collections::BTreeSet;

use push_auth_core::MIGRATOR;

/// The last migration that was released without a limit. Installed databases keep its checksum.
const LAST_WITHOUT: i64 = 17;

const LIMIT: &str = "SET LOCAL lock_timeout = '5s'";

/// The words of `sql` without its comments, so line breaks and capitals do not matter.
fn words(sql: &str) -> Vec<String> {
    let lines = sql
        .lines()
        .map(|line| line.split("--").next().unwrap_or(""));
    let code = lines.collect::<Vec<_>>().join(" ").to_lowercase();
    code.replace(['(', ')', ',', ';'], " ")
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}

/// The tables of the `auth` schema that `sql` names and does not create.
fn existing_tables(sql: &str) -> BTreeSet<String> {
    let words = words(sql);
    let mut created = BTreeSet::new();
    for (index, word) in words.iter().enumerate() {
        let before = &words[index.saturating_sub(5)..index];
        let is_new = before.ends_with(&["create".into(), "table".into()])
            || before.ends_with(&["create", "table", "if", "not", "exists"].map(String::from));
        if is_new {
            created.insert(word.clone());
        }
    }
    let named = words.into_iter().filter(|word| word.starts_with("auth."));
    named.filter(|word| !created.contains(word)).collect()
}

/// Whether the first statement of `sql` is the limit.
fn has_limit(sql: &str) -> bool {
    words(sql).join(" ").starts_with(&LIMIT.to_lowercase())
}

fn is_safe(sql: &str) -> bool {
    has_limit(sql) || existing_tables(sql).is_empty()
}

#[test]
fn every_new_migration_that_touches_an_existing_table_limits_its_wait_for_locks() {
    for migration in MIGRATOR.iter().filter(|one| one.version > LAST_WITHOUT) {
        assert!(
            is_safe(&migration.sql),
            "migration {} touches {:?}; start it with {LIMIT};",
            migration.version,
            existing_tables(&migration.sql)
        );
    }
}

#[test]
fn a_change_or_a_reference_without_the_limit_is_found() {
    for sql in [
        "ALTER TABLE auth.outbox ADD COLUMN x int;",
        "CREATE TABLE auth.new (id uuid REFERENCES auth.user_account);",
        "CREATE INDEX i ON auth.device (user_id);",
        "-- SET LOCAL lock_timeout = '5s';\nDROP TABLE\n    auth.device;",
        "ALTER TABLE auth.outbox ADD COLUMN x int; SET LOCAL lock_timeout = '5s';",
        "SET LOCAL lock_timeout = '50s'; ALTER TABLE auth.outbox ADD COLUMN x int;",
    ] {
        assert!(!is_safe(sql), "{sql}");
    }
}

#[test]
fn a_limit_first_or_only_new_tables_is_fine() {
    for sql in [
        "-- Why.\nSET LOCAL lock_timeout = '5s';\nALTER TABLE auth.outbox ADD COLUMN x int;",
        "CREATE TABLE auth.new (id uuid PRIMARY KEY); CREATE INDEX i ON auth.new (id);",
        "CREATE TABLE IF NOT EXISTS auth.new (id uuid PRIMARY KEY);",
    ] {
        assert!(is_safe(sql), "{sql}");
    }
}
