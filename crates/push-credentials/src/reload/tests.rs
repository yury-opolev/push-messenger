use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::*;

const PRIMARY: &str = "PUSH_TEST_KEY";
const SECONDARY: &str = "PUSH_TEST_KEY_SECONDARY";

/// A fresh directory under `target/` for one test.
fn directory(test: &str) -> PathBuf {
    let directory =
        PathBuf::from("target").join(format!("credentials-reload-{test}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    directory
}

fn settings(files: &[(&'static str, &Path)]) -> ReloadSettings {
    ReloadSettings {
        interval: Duration::from_millis(20),
        files: files
            .iter()
            .map(|(name, path)| (*name, path.to_path_buf()))
            .collect(),
    }
}

/// Accepts values starting with `ok-`, refuses a secondary equal to the primary.
fn build(primary: &str, secondary: Option<&str>) -> Result<(String, Option<String>), Rejected> {
    if !primary.starts_with("ok-") {
        return Err(Rejected::Primary);
    }
    if let Some(secondary) = secondary {
        if !secondary.starts_with("ok-") || secondary == primary {
            return Err(Rejected::Secondary);
        }
    }
    Ok((primary.to_owned(), secondary.map(str::to_owned)))
}

fn value(secret: &ReloadableSecret<(String, Option<String>)>) -> (String, Option<String>) {
    (*secret.current()).clone()
}

fn metric(reloader: &SecretReloader, name: &str, result: &str) -> u64 {
    let line = format!("push_secret_reload_total{{secret=\"{name}\",result=\"{result}\"}} ");
    reloader
        .render_metrics()
        .lines()
        .find_map(|text| text.strip_prefix(&line).map(str::to_owned))
        .unwrap_or_else(|| panic!("no {line}"))
        .parse()
        .unwrap()
}

fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
    move |name| {
        pairs
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| (*value).to_owned())
    }
}

#[test]
fn reload_settings_default_off_and_require_files() {
    assert_eq!(secret_reload(&env(&[]), &[PRIMARY]), Ok(None));
    assert_eq!(
        secret_reload(&env(&[("PUSH_SECRET_RELOAD", "false")]), &[PRIMARY]),
        Ok(None)
    );
    let on = secret_reload(
        &env(&[
            ("PUSH_SECRET_RELOAD", "true"),
            ("PUSH_TEST_KEY_FILE", "/keys/a"),
        ]),
        &[PRIMARY, SECONDARY],
    )
    .unwrap()
    .unwrap();
    assert_eq!(on.interval, DEFAULT_RELOAD_INTERVAL);
    assert_eq!(on.files.get(PRIMARY), Some(&PathBuf::from("/keys/a")));
    assert_eq!(on.files.get(SECONDARY), None);
    let custom = secret_reload(
        &env(&[
            ("PUSH_SECRET_RELOAD", "true"),
            ("PUSH_SECRET_RELOAD_INTERVAL_SECONDS", "5"),
        ]),
        &[],
    )
    .unwrap()
    .unwrap();
    assert_eq!(custom.interval, Duration::from_secs(5));
    for pairs in [
        &[("PUSH_SECRET_RELOAD", "yes")][..],
        &[("PUSH_SECRET_RELOAD_INTERVAL_SECONDS", "5")],
        &[
            ("PUSH_SECRET_RELOAD", "true"),
            ("PUSH_SECRET_RELOAD_INTERVAL_SECONDS", "0"),
        ],
        &[
            ("PUSH_SECRET_RELOAD", "true"),
            ("PUSH_SECRET_RELOAD_INTERVAL_SECONDS", "3601"),
        ],
        &[
            ("PUSH_SECRET_RELOAD", "true"),
            ("PUSH_SECRET_RELOAD_INTERVAL_SECONDS", "x"),
        ],
    ] {
        assert!(secret_reload(&env(pairs), &[]).is_err(), "{pairs:?}");
    }
    let direct = secret_reload(
        &env(&[
            ("PUSH_SECRET_RELOAD", "true"),
            (PRIMARY, "sensitive-direct-value"),
        ]),
        &[PRIMARY],
    )
    .unwrap_err();
    assert!(matches!(
        direct,
        ConfigProblem::Invalid { name: PRIMARY, .. }
    ));
    assert!(!format!("{direct:?}").contains("sensitive"));
}

#[test]
fn without_reload_the_value_is_fixed_and_checked() {
    let reloader = SecretReloader::new(None);
    let secret = reloader.watch((PRIMARY, "ok-a"), None, build).unwrap();
    assert_eq!(value(&secret), ("ok-a".to_owned(), None));
    assert_eq!(reloader.render_metrics(), "");
    let refused = reloader
        .watch((PRIMARY, "ok-a"), Some((SECONDARY, "ok-a")), build)
        .unwrap_err();
    assert!(matches!(
        refused,
        ConfigProblem::Invalid {
            name: SECONDARY,
            ..
        }
    ));
}

#[tokio::test]
async fn without_reload_nothing_is_spawned() {
    assert!(
        SecretReloader::new(None)
            .spawn(CancellationToken::new())
            .is_none()
    );
}

#[test]
fn a_changed_file_is_swapped_in_and_unchanged_content_is_counted() {
    let directory = directory("change");
    let file = directory.join("key");
    std::fs::write(&file, "ok-a\n").unwrap();
    let reloader = SecretReloader::new(Some(settings(&[(PRIMARY, &file)])));
    let secret = reloader.watch((PRIMARY, "ok-a"), None, build).unwrap();
    reloader.poll();
    assert_eq!(value(&secret).0, "ok-a");
    assert_eq!(metric(&reloader, PRIMARY, "unchanged"), 1);
    std::fs::write(&file, "ok-b\r\n").unwrap();
    reloader.poll();
    assert_eq!(value(&secret).0, "ok-b");
    assert_eq!(metric(&reloader, PRIMARY, "changed"), 1);
    reloader.poll();
    assert_eq!(metric(&reloader, PRIMARY, "unchanged"), 2);
    assert_eq!(metric(&reloader, PRIMARY, "invalid"), 0);
    std::fs::remove_dir_all(&directory).unwrap();
}

#[test]
fn invalid_or_unreadable_files_keep_the_previous_value_until_fixed() {
    let directory = directory("invalid");
    let file = directory.join("key");
    std::fs::write(&file, "ok-a").unwrap();
    let reloader = SecretReloader::new(Some(settings(&[(PRIMARY, &file)])));
    let secret = reloader.watch((PRIMARY, "ok-a"), None, build).unwrap();
    for contents in [b"rejected-by-build".as_slice(), b"", b"\n", &[0xff, 0xfe]] {
        std::fs::write(&file, contents).unwrap();
        reloader.poll();
        assert_eq!(value(&secret).0, "ok-a");
    }
    std::fs::remove_file(&file).unwrap();
    reloader.poll();
    assert_eq!(value(&secret).0, "ok-a");
    assert_eq!(metric(&reloader, PRIMARY, "invalid"), 5);
    std::fs::write(&file, "ok-c").unwrap();
    reloader.poll();
    assert_eq!(value(&secret).0, "ok-c");
    assert_eq!(metric(&reloader, PRIMARY, "changed"), 1);
    std::fs::remove_dir_all(&directory).unwrap();
}

/// Kubernetes writes a new timestamped directory and swaps the `..data` symlink; the
/// key's path is a symlink through `..data`.
#[cfg(unix)]
#[test]
fn an_atomic_data_directory_swap_is_followed() {
    use std::os::unix::fs::symlink;
    let directory = directory("data-swap");
    let first = directory.join("..2026_12_09_01");
    std::fs::create_dir(&first).unwrap();
    std::fs::write(first.join("key"), "ok-a").unwrap();
    symlink("..2026_12_09_01", directory.join("..data")).unwrap();
    symlink("..data/key", directory.join("key")).unwrap();
    let reloader = SecretReloader::new(Some(settings(&[(PRIMARY, &directory.join("key"))])));
    let secret = reloader.watch((PRIMARY, "ok-a"), None, build).unwrap();
    let second = directory.join("..2026_12_09_02");
    std::fs::create_dir(&second).unwrap();
    std::fs::write(second.join("key"), "ok-b").unwrap();
    symlink("..2026_12_09_02", directory.join("..data_tmp")).unwrap();
    std::fs::rename(directory.join("..data_tmp"), directory.join("..data")).unwrap();
    std::fs::remove_dir_all(&first).unwrap();
    reloader.poll();
    assert_eq!(value(&secret).0, "ok-b");
    std::fs::remove_dir_all(&directory).unwrap();
}

/// The portable part of the swap: the file is replaced by a rename, never rewritten.
#[test]
fn an_atomic_file_replacement_is_followed() {
    let directory = directory("rename");
    let file = directory.join("key");
    std::fs::write(&file, "ok-a").unwrap();
    let reloader = SecretReloader::new(Some(settings(&[(PRIMARY, &file)])));
    let secret = reloader.watch((PRIMARY, "ok-a"), None, build).unwrap();
    let staged = directory.join("key.new");
    std::fs::write(&staged, "ok-b").unwrap();
    std::fs::rename(&staged, &file).unwrap();
    reloader.poll();
    assert_eq!(value(&secret).0, "ok-b");
    std::fs::remove_dir_all(&directory).unwrap();
}

#[test]
fn a_pair_reloads_together_and_a_transient_duplicate_is_refused() {
    let directory = directory("pair");
    let (primary, secondary) = (directory.join("primary"), directory.join("secondary"));
    std::fs::write(&primary, "ok-a").unwrap();
    std::fs::write(&secondary, "ok-b").unwrap();
    let reloader = SecretReloader::new(Some(settings(&[
        (PRIMARY, &primary),
        (SECONDARY, &secondary),
    ])));
    let secret = reloader
        .watch((PRIMARY, "ok-a"), Some((SECONDARY, "ok-b")), build)
        .unwrap();
    // A flip whose files land one poll apart: primary first, both now "ok-b".
    std::fs::write(&primary, "ok-b").unwrap();
    reloader.poll();
    assert_eq!(value(&secret), ("ok-a".to_owned(), Some("ok-b".to_owned())));
    assert_eq!(metric(&reloader, SECONDARY, "invalid"), 1);
    assert_eq!(metric(&reloader, PRIMARY, "unchanged"), 1);
    std::fs::write(&secondary, "ok-a").unwrap();
    reloader.poll();
    assert_eq!(value(&secret), ("ok-b".to_owned(), Some("ok-a".to_owned())));
    assert_eq!(metric(&reloader, PRIMARY, "changed"), 1);
    assert_eq!(metric(&reloader, SECONDARY, "changed"), 1);
    // A new secondary alone: the primary is unchanged.
    std::fs::write(&secondary, "ok-c").unwrap();
    reloader.poll();
    assert_eq!(value(&secret), ("ok-b".to_owned(), Some("ok-c".to_owned())));
    assert_eq!(metric(&reloader, PRIMARY, "unchanged"), 2);
    // An unreadable secondary keeps both.
    std::fs::remove_file(&secondary).unwrap();
    std::fs::write(&primary, "ok-d").unwrap();
    reloader.poll();
    assert_eq!(value(&secret), ("ok-b".to_owned(), Some("ok-c".to_owned())));
    std::fs::remove_dir_all(&directory).unwrap();
}

#[test]
fn a_secondary_without_a_file_is_refused_with_reload() {
    let directory = directory("secondary-file");
    let primary = directory.join("primary");
    std::fs::write(&primary, "ok-a").unwrap();
    let reloader = SecretReloader::new(Some(settings(&[(PRIMARY, &primary)])));
    let refused = reloader
        .watch((PRIMARY, "ok-a"), Some((SECONDARY, "ok-b")), build)
        .unwrap_err();
    assert!(matches!(
        refused,
        ConfigProblem::Invalid {
            name: SECONDARY,
            ..
        }
    ));
    std::fs::remove_dir_all(&directory).unwrap();
}

#[test]
fn registration_starts_from_the_files_text_so_the_first_poll_is_unchanged() {
    let directory = directory("seed");
    let file = directory.join("key");
    std::fs::write(&file, "ok-from-file\n").unwrap();
    let reloader = SecretReloader::new(Some(settings(&[(PRIMARY, &file)])));
    let secret = reloader
        .watch((PRIMARY, "ok-re-encoded"), None, build)
        .unwrap();
    assert_eq!(value(&secret).0, "ok-from-file");
    reloader.poll();
    assert_eq!(metric(&reloader, PRIMARY, "unchanged"), 1);
    assert_eq!(metric(&reloader, PRIMARY, "changed"), 0);
    std::fs::remove_dir_all(&directory).unwrap();
}

#[test]
fn a_secondary_refusal_of_a_primary_only_pair_counts_against_the_primary() {
    let directory = directory("primary-only");
    let file = directory.join("key");
    std::fs::write(&file, "ok-a").unwrap();
    let reloader = SecretReloader::new(Some(settings(&[(PRIMARY, &file)])));
    let secret = reloader
        .watch((PRIMARY, "ok-a"), None, |primary, _| {
            if primary == "ok-blamed-on-secondary" {
                Err(Rejected::Secondary)
            } else {
                Ok((primary.to_owned(), None))
            }
        })
        .unwrap();
    std::fs::write(&file, "ok-blamed-on-secondary").unwrap();
    reloader.poll();
    assert_eq!(value(&secret).0, "ok-a");
    assert_eq!(metric(&reloader, PRIMARY, "invalid"), 1);
    std::fs::remove_dir_all(&directory).unwrap();
}

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn no_reload_path_logs_or_exposes_a_value() {
    let directory = directory("redaction");
    let (primary, secondary) = (directory.join("primary"), directory.join("secondary"));
    let values = [
        "ok-sensitive-first",
        "ok-sensitive-second",
        "ok-sensitive-third",
    ];
    std::fs::write(&primary, values[0]).unwrap();
    std::fs::write(&secondary, values[1]).unwrap();
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    let reloader = SecretReloader::new(Some(settings(&[
        (PRIMARY, &primary),
        (SECONDARY, &secondary),
    ])));
    {
        // With a single registered dispatcher, tracing caches a callsite's interest from
        // the default of whichever thread reaches it first: another test's thread, without
        // one, would cache "never". A second dispatcher makes the cache consider both.
        let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
        let _guard = tracing::subscriber::set_default(subscriber);
        tracing::callsite::rebuild_interest_cache();
        let secret = reloader
            .watch((PRIMARY, values[0]), Some((SECONDARY, values[1])), build)
            .unwrap();
        std::fs::write(&secondary, values[2]).unwrap();
        reloader.poll();
        std::fs::write(&primary, "sensitive-rejected").unwrap();
        reloader.poll();
        std::fs::write(&primary, values[0]).unwrap();
        std::fs::remove_file(&secondary).unwrap();
        reloader.poll();
        assert!(!format!("{secret:?} {reloader:?}").contains("sensitive"));
    }
    let logs = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    assert!(logs.contains(PRIMARY) && logs.contains(SECONDARY), "{logs}");
    assert!(logs.contains("secret reloaded"), "{logs}");
    assert!(logs.contains("keeping the previous value"), "{logs}");
    let metrics = reloader.render_metrics();
    for text in [&logs, &metrics] {
        assert!(!text.contains("sensitive"), "{text}");
        assert!(!text.contains("redaction"), "{text}");
    }
    std::fs::remove_dir_all(&directory).unwrap();
}

#[test]
fn metrics_name_each_variable_and_its_last_change() {
    let directory = directory("metrics");
    let file = directory.join("key");
    std::fs::write(&file, "ok-a").unwrap();
    let reloader = SecretReloader::new(Some(settings(&[(PRIMARY, &file)])));
    let _secret = reloader.watch((PRIMARY, "ok-a"), None, build).unwrap();
    let metrics = reloader.render_metrics();
    assert!(metrics.contains("# TYPE push_secret_reload_total counter"));
    assert!(metrics.contains("# TYPE push_secret_last_change_timestamp_seconds gauge"));
    let started: u64 = metrics
        .lines()
        .find_map(|line| {
            line.strip_prefix(
                "push_secret_last_change_timestamp_seconds{secret=\"PUSH_TEST_KEY\"} ",
            )
        })
        .unwrap()
        .parse()
        .unwrap();
    assert!(started > 1_700_000_000);
    std::fs::remove_dir_all(&directory).unwrap();
}

#[tokio::test]
async fn the_spawned_task_polls_until_shutdown() {
    let directory = directory("spawn");
    let file = directory.join("key");
    std::fs::write(&file, "ok-a").unwrap();
    let reloader = SecretReloader::new(Some(settings(&[(PRIMARY, &file)])));
    let secret = reloader.watch((PRIMARY, "ok-a"), None, build).unwrap();
    let shutdown = CancellationToken::new();
    let task = reloader.spawn(shutdown.clone()).unwrap();
    std::fs::write(&file, "ok-b").unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while value(&secret).0 != "ok-b" {
        assert!(tokio::time::Instant::now() < deadline, "never reloaded");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    std::fs::remove_dir_all(&directory).unwrap();
}
