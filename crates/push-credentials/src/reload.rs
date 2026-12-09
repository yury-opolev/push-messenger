//! Opt-in runtime reload of application secrets from their `_FILE`s
//! (`PUSH_SECRET_RELOAD=true`): a rotation then only changes the files, nothing restarts.
//!
//! A [`SecretReloader`] polls every registered pair (a primary and, with overlap, its
//! secondary) every `PUSH_SECRET_RELOAD_INTERVAL_SECONDS`. Polling follows Kubernetes'
//! atomic `..data` symlink swap of a mounted Secret, which watching the file path does not.
//! A pair is reloaded together when either file changes, validated by the same `build`
//! the service uses at start-up, and swapped in only when valid: an unreadable or invalid
//! file keeps the previous value and is retried on the next poll. Nothing logs or exposes
//! a value or a hash of one: logs and metrics name the variables only.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio_util::sync::CancellationToken;

use crate::ConfigProblem;
use crate::application::read_secret_file;

/// `PUSH_SECRET_RELOAD_INTERVAL_SECONDS` when unset.
pub const DEFAULT_RELOAD_INTERVAL: Duration = Duration::from_secs(30);
const RELOAD: &str = "PUSH_SECRET_RELOAD";
const INTERVAL: &str = "PUSH_SECRET_RELOAD_INTERVAL_SECONDS";

/// Opt-in secret reload settings, read with the rest of a service's configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReloadSettings {
    /// How often the files are read.
    pub interval: Duration,
    /// The configured `NAME_FILE` paths of the reloadable secrets, by `NAME`.
    pub files: BTreeMap<&'static str, PathBuf>,
}

/// Reads `PUSH_SECRET_RELOAD` and `PUSH_SECRET_RELOAD_INTERVAL_SECONDS`; `None` when reload
/// is off (unset or `false`). With reload on, each of `names` that is configured must come
/// from `NAME_FILE`: a direct value could never change, so it is refused. The interval is
/// 1 to 3600 seconds and refused without reload.
pub fn secret_reload(
    lookup: &dyn Fn(&str) -> Option<String>,
    names: &[&'static str],
) -> Result<Option<ReloadSettings>, ConfigProblem> {
    let enabled = match lookup(RELOAD).as_deref() {
        None | Some("false") => false,
        Some("true") => true,
        Some(_) => {
            return Err(ConfigProblem::Invalid {
                name: RELOAD,
                reason: "must be true or false".to_owned(),
            });
        }
    };
    let interval = lookup(INTERVAL);
    if !enabled {
        if interval.is_some() {
            return Err(ConfigProblem::Invalid {
                name: INTERVAL,
                reason: "requires PUSH_SECRET_RELOAD=true".to_owned(),
            });
        }
        return Ok(None);
    }
    let interval = match interval {
        None => DEFAULT_RELOAD_INTERVAL,
        Some(value) => match value.parse::<u64>() {
            Ok(seconds @ 1..=3600) => Duration::from_secs(seconds),
            _ => {
                return Err(ConfigProblem::Invalid {
                    name: INTERVAL,
                    reason: "must be a whole number of seconds from 1 to 3600".to_owned(),
                });
            }
        },
    };
    let mut files = BTreeMap::new();
    for &name in names {
        if lookup(name).is_some() {
            return Err(ConfigProblem::Invalid {
                name,
                reason: "PUSH_SECRET_RELOAD=true requires the _FILE alternative".to_owned(),
            });
        }
        if let Some(path) = lookup(&format!("{name}_FILE")).filter(|path| !path.is_empty()) {
            files.insert(name, PathBuf::from(path));
        }
    }
    Ok(Some(ReloadSettings { interval, files }))
}

/// Which value of a pair `build` refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejected {
    Primary,
    Secondary,
}

/// The current value built from a secret pair: a cheap handle, cloned into every user.
/// Readers see either the previous or the new value, never a mix.
pub struct ReloadableSecret<T> {
    current: Arc<RwLock<Arc<T>>>,
}

impl<T> Clone for ReloadableSecret<T> {
    fn clone(&self) -> Self {
        Self {
            current: Arc::clone(&self.current),
        }
    }
}

impl<T> std::fmt::Debug for ReloadableSecret<T> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ReloadableSecret(<redacted>)")
    }
}

impl<T> ReloadableSecret<T> {
    /// A value that never changes.
    pub fn fixed(value: T) -> Self {
        Self {
            current: Arc::new(RwLock::new(Arc::new(value))),
        }
    }

    /// The value now.
    pub fn current(&self) -> Arc<T> {
        Arc::clone(
            &self
                .current
                .read()
                .unwrap_or_else(|poison| poison.into_inner()),
        )
    }

    fn replace(&self, value: T) {
        *self
            .current
            .write()
            .unwrap_or_else(|poison| poison.into_inner()) = Arc::new(value);
    }
}

/// Reloads a service's secret pairs. Cheap to clone; one per process.
#[derive(Clone, Default)]
pub struct SecretReloader {
    inner: Arc<Inner>,
}

#[derive(Default)]
struct Inner {
    settings: Option<ReloadSettings>,
    watched: Mutex<Vec<Box<dyn Watched>>>,
}

impl std::fmt::Debug for SecretReloader {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SecretReloader")
            .field("interval", &self.interval())
            .finish_non_exhaustive()
    }
}

trait Watched: Send + Sync {
    fn poll(&self);
    fn stats(&self) -> Vec<(&'static str, &VariableStats)>;
}

/// The variable's counters and when its value last changed.
#[derive(Default)]
struct VariableStats {
    changed: AtomicU64,
    unchanged: AtomicU64,
    invalid: AtomicU64,
    last_change: AtomicU64,
}

fn now_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// The build function of a pair: the raw primary and secondary to the service's value.
type Build<T> = dyn Fn(&str, Option<&str>) -> Result<T, Rejected> + Send + Sync;

struct Variable {
    name: &'static str,
    path: PathBuf,
    stats: VariableStats,
}

struct Pair<T> {
    primary: Variable,
    secondary: Option<Variable>,
    /// The raw text the current value was built from.
    raw: Mutex<(String, Option<String>)>,
    target: ReloadableSecret<T>,
    build: Box<Build<T>>,
}

impl<T: Send + Sync + 'static> Watched for Pair<T> {
    fn poll(&self) {
        let primary = read_secret_file(&self.primary.path);
        let secondary = self
            .secondary
            .as_ref()
            .map(|variable| read_secret_file(&variable.path));
        let mut raw = self.raw.lock().unwrap_or_else(|poison| poison.into_inner());
        let primary_bad = primary.is_err();
        let secondary_bad = matches!(secondary, Some(Err(_)));
        if primary_bad || secondary_bad {
            self.refuse(primary_bad, secondary_bad);
            return;
        }
        let primary = primary.unwrap_or_default();
        let secondary = secondary.and_then(Result::ok);
        let primary_changed = primary != raw.0;
        let secondary_changed = secondary != raw.1;
        if !primary_changed && !secondary_changed {
            count(&self.primary.stats.unchanged);
            if let Some(variable) = &self.secondary {
                count(&variable.stats.unchanged);
            }
            return;
        }
        match (self.build)(&primary, secondary.as_deref()) {
            Err(Rejected::Primary) => self.refuse(true, false),
            // A primary-only pair has no secondary to blame.
            Err(Rejected::Secondary) if self.secondary.is_none() => self.refuse(true, false),
            Err(Rejected::Secondary) => self.refuse(false, true),
            Ok(value) => {
                self.target.replace(value);
                *raw = (primary, secondary);
                let now = now_seconds();
                for (variable, changed) in [
                    (Some(&self.primary), primary_changed),
                    (self.secondary.as_ref(), secondary_changed),
                ] {
                    let Some(variable) = variable else { continue };
                    if changed {
                        count(&variable.stats.changed);
                        variable.stats.last_change.store(now, Ordering::Relaxed);
                        tracing::info!(secret = variable.name, "secret reloaded from its file");
                    } else {
                        count(&variable.stats.unchanged);
                    }
                }
            }
        }
    }

    fn stats(&self) -> Vec<(&'static str, &VariableStats)> {
        let mut stats = vec![(self.primary.name, &self.primary.stats)];
        if let Some(variable) = &self.secondary {
            stats.push((variable.name, &variable.stats));
        }
        stats
    }
}

impl<T> Pair<T> {
    /// Keeps the previous value: `invalid` for the refused variables, `unchanged` otherwise.
    fn refuse(&self, primary: bool, secondary: bool) {
        for (variable, bad) in [
            (Some(&self.primary), primary),
            (self.secondary.as_ref(), secondary),
        ] {
            let Some(variable) = variable else { continue };
            if bad {
                count(&variable.stats.invalid);
                tracing::warn!(
                    secret = variable.name,
                    "the secret file is unreadable or not valid: keeping the previous value"
                );
            } else {
                count(&variable.stats.unchanged);
            }
        }
    }
}

fn count(counter: &AtomicU64) {
    counter.fetch_add(1, Ordering::Relaxed);
}

impl SecretReloader {
    /// A reloader for `settings` (`None`: reload is off and every value is fixed).
    pub fn new(settings: Option<ReloadSettings>) -> Self {
        Self {
            inner: Arc::new(Inner {
                settings,
                watched: Mutex::default(),
            }),
        }
    }

    /// The poll interval, when reload is on.
    pub fn interval(&self) -> Option<Duration> {
        self.inner
            .settings
            .as_ref()
            .map(|settings| settings.interval)
    }

    /// Whether reload is on.
    pub fn enabled(&self) -> bool {
        self.inner.settings.is_some()
    }

    /// The value `build` makes of the pair `primary` (with the start-up value) and
    /// `secondary`, reloaded from their files when reload is on and `primary` has a file;
    /// fixed otherwise. `build` must apply the start-up rules, including that a secondary
    /// differs from its primary, and say which value it refuses.
    pub fn watch<T: Send + Sync + 'static>(
        &self,
        primary: (&'static str, &str),
        secondary: Option<(&'static str, &str)>,
        build: impl Fn(&str, Option<&str>) -> Result<T, Rejected> + Send + Sync + 'static,
    ) -> Result<ReloadableSecret<T>, ConfigProblem> {
        let value = build(primary.1, secondary.map(|(_, value)| value)).map_err(|rejected| {
            ConfigProblem::Invalid {
                name: match (rejected, secondary) {
                    (Rejected::Secondary, Some((name, _))) => name,
                    _ => primary.0,
                },
                reason: "is not valid".to_owned(),
            }
        })?;
        let target = ReloadableSecret::fixed(value);
        let Some(settings) = &self.inner.settings else {
            return Ok(target);
        };
        let Some(primary_path) = settings.files.get(primary.0) else {
            return Ok(target);
        };
        let file = |name: &'static str| {
            settings
                .files
                .get(name)
                .cloned()
                .ok_or(ConfigProblem::Invalid {
                    name,
                    reason: "PUSH_SECRET_RELOAD=true requires the _FILE alternative".to_owned(),
                })
        };
        let now = now_seconds();
        let variable = |name: &'static str, path: PathBuf| {
            let stats = VariableStats::default();
            stats.last_change.store(now, Ordering::Relaxed);
            Variable { name, path, stats }
        };
        let secondary_variable = match secondary {
            Some((name, _)) => Some(variable(name, file(name)?)),
            None => None,
        };
        // The files' own text, when it still builds, so a start-up value written differently
        // (a re-encoded key, say) never counts as a change on the first poll.
        let mut raw = (
            primary.1.to_owned(),
            secondary.map(|(_, value)| value.to_owned()),
        );
        let files_text =
            read_secret_file(primary_path)
                .ok()
                .and_then(|text| match &secondary_variable {
                    Some(variable) => read_secret_file(&variable.path)
                        .ok()
                        .map(|second| (text, Some(second))),
                    None => Some((text, None)),
                });
        if let Some((text, second)) = files_text {
            if let Ok(value) = build(&text, second.as_deref()) {
                target.replace(value);
                raw = (text, second);
            }
        }
        let pair = Pair {
            primary: variable(primary.0, primary_path.clone()),
            secondary: secondary_variable,
            raw: Mutex::new(raw),
            target: target.clone(),
            build: Box::new(build),
        };
        self.inner
            .watched
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .push(Box::new(pair));
        Ok(target)
    }

    /// One pass over every registered pair.
    pub fn poll(&self) {
        let watched = self
            .inner
            .watched
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        for pair in watched.iter() {
            pair.poll();
        }
    }

    /// Polls every interval until `shutdown`; `None` when reload is off.
    pub fn spawn(&self, shutdown: CancellationToken) -> Option<tokio::task::JoinHandle<()>> {
        let interval = self.interval()?;
        let reloader = self.clone();
        Some(tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ticker.tick().await;
            loop {
                tokio::select! {
                    () = shutdown.cancelled() => break,
                    _ = ticker.tick() => {
                        let reloader = reloader.clone();
                        let _ = tokio::task::spawn_blocking(move || reloader.poll()).await;
                    }
                }
            }
        }))
    }

    /// `push_secret_reload_total` and `push_secret_last_change_timestamp_seconds` in the
    /// Prometheus text format; empty when nothing is reloaded.
    pub fn render_metrics(&self) -> String {
        let watched = self
            .inner
            .watched
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if watched.is_empty() {
            return String::new();
        }
        let mut out = String::new();
        let _ = writeln!(
            out,
            "# HELP push_secret_reload_total Secret file reloads by result (the secret is the \
             variable name).\n# TYPE push_secret_reload_total counter"
        );
        for pair in watched.iter() {
            for (name, stats) in pair.stats() {
                for (result, counter) in [
                    ("changed", &stats.changed),
                    ("unchanged", &stats.unchanged),
                    ("invalid", &stats.invalid),
                ] {
                    let _ = writeln!(
                        out,
                        "push_secret_reload_total{{secret=\"{name}\",result=\"{result}\"}} {}",
                        counter.load(Ordering::Relaxed)
                    );
                }
            }
        }
        let _ = writeln!(
            out,
            "# HELP push_secret_last_change_timestamp_seconds When the secret last changed (its \
             start-up load until the first reload), in seconds since the Unix epoch.\n\
             # TYPE push_secret_last_change_timestamp_seconds gauge"
        );
        for pair in watched.iter() {
            for (name, stats) in pair.stats() {
                let _ = writeln!(
                    out,
                    "push_secret_last_change_timestamp_seconds{{secret=\"{name}\"}} {}",
                    stats.last_change.load(Ordering::Relaxed)
                );
            }
        }
        out
    }
}

#[cfg(test)]
mod tests;
