//! The checks that refuse an audit configuration before anything is recorded.
//!
//! The chart refuses the same configurations with the same words (`templates/_audit.tpl`).

use crate::choices::{ArchiveFormat, AttachmentMode, Content, Erasure, HotBackend, SinkFailure};
use crate::config::{AuditConfig, ConfigError, ExportSink, PrimarySink};

impl AuditConfig {
    /// Checks the settings. Returns the warnings, or every problem at once.
    pub fn validate(&self) -> Result<Vec<String>, ConfigError> {
        let mut problems = Vec::new();
        check_requirements(self, &mut problems);
        check_whole_numbers(self, &mut problems);
        check_combinations(self, &mut problems);
        check_erasure(self, &mut problems);
        check_hot_rows(self, &mut problems);
        check_sinks(self, &mut problems);
        check_stores(self, &mut problems);
        if problems.is_empty() {
            Ok(warnings(self))
        } else {
            Err(ConfigError::Invalid(problems))
        }
    }
}

fn check_requirements(config: &AuditConfig, problems: &mut Vec<String>) {
    if config.enabled && config.sink.primary.is_none() {
        problems.push("audit.enabled requires audit.sink.primary".to_string());
    }
    // A primary sink left in place after audit is turned off keeps its retention.
    if config.enabled || config.sink.primary.is_some() {
        let retention = &config.retention;
        require(retention.days.is_some(), "audit.retention.days", problems);
        require(
            retention.deleted_account_days.is_some(),
            "audit.retention.deletedAccountDays",
            problems,
        );
    }
    if config.enabled && config.include.is_empty() {
        problems.push("audit.include must name at least one event family".to_string());
    }
}

/// The largest day count or size in gigabytes. The chart holds numbers as floats, so every
/// bound stays far below 2^53, where floats stop counting whole numbers exactly.
pub const MAX_DAYS_OR_GB: i64 = 1_000_000;
/// The largest outbox bound in records.
pub const MAX_RECORDS: i64 = 1_000_000_000;

fn check_whole_numbers(config: &AuditConfig, problems: &mut Vec<String>) {
    let (retention, hot, tiering) = (&config.retention, &config.hot, &config.tiering);
    let numbers = [
        ("audit.retention.days", retention.days),
        (
            "audit.retention.deletedAccountDays",
            retention.deleted_account_days,
        ),
        ("audit.hot.days", Some(hot.days)),
        ("audit.hot.maxGb", hot.max_gb),
        ("audit.hot.rehydrateMaxGb", Some(hot.rehydrate_max_gb)),
        ("audit.hot.rehydrateTtlDays", Some(hot.rehydrate_ttl_days)),
        ("audit.quota.maxGb", Some(config.quota.max_gb)),
        ("audit.tiering.coolAfterDays", tiering.cool_after_days),
        ("audit.tiering.coldAfterDays", tiering.cold_after_days),
        ("audit.tiering.archiveAfterDays", tiering.archive_after_days),
        ("audit.exports.expiryDays", Some(config.exports.expiry_days)),
    ];
    for (path, value) in numbers {
        check_bounded(path, value, MAX_DAYS_OR_GB, problems);
    }
    let records = Some(config.buffer.max_records);
    check_bounded("audit.buffer.maxRecords", records, MAX_RECORDS, problems);
}

fn check_bounded(path: &str, value: Option<i64>, max: i64, problems: &mut Vec<String>) {
    if value.is_some_and(|value| !(1..=max).contains(&value)) {
        problems.push(format!(
            "{path} must be a positive whole number up to {max}"
        ));
    }
}

fn check_combinations(config: &AuditConfig, problems: &mut Vec<String>) {
    if config.content == Content::Metadata && config.attachments == AttachmentMode::Bytes {
        problems.push(
            "audit.content metadata cannot keep attachment bytes; set audit.attachments to hash or metadata"
                .to_string(),
        );
    }
    if config
        .retention
        .days
        .is_some_and(|days| config.hot.days > days)
    {
        problems.push("audit.hot.days must not exceed audit.retention.days".to_string());
    }
    let tiering = &config.tiering;
    let ages: Vec<i64> = [
        tiering.cool_after_days,
        tiering.cold_after_days,
        tiering.archive_after_days,
    ]
    .into_iter()
    .flatten()
    .collect();
    if ages.windows(2).any(|pair| pair[0] >= pair[1]) {
        problems.push(
            "audit.tiering ages must increase: coolAfterDays, coldAfterDays, then archiveAfterDays"
                .to_string(),
        );
    }
}

fn check_erasure(config: &AuditConfig, problems: &mut Vec<String>) {
    if config.erasure == Erasure::CryptoShred && config.hot.backend != HotBackend::Postgres {
        problems.push(
            "audit.erasure cryptoShred requires audit.hot.backend postgres, which keeps the data keys"
                .to_string(),
        );
    }
}

/// Without crypto-shredding the hot rows of a deleted account are deleted, and that day no
/// longer verifies from the hot store. So the hot window must end before the retention does.
fn check_hot_rows(config: &AuditConfig, problems: &mut Vec<String>) {
    let hot_on = config.hot.backend != HotBackend::None;
    let shorter = config
        .retention
        .deleted_account_days
        .is_some_and(|days| config.hot.days > days);
    if hot_on && shorter && config.erasure == Erasure::None {
        problems.push(
            "audit.hot.days must not exceed audit.retention.deletedAccountDays unless audit.erasure is cryptoShred"
                .to_string(),
        );
    }
}

fn check_sinks(config: &AuditConfig, problems: &mut Vec<String>) {
    match &config.sink.primary {
        Some(primary) => check_primary(primary, problems),
        None if config.on_sink_failure == SinkFailure::FailClosed => {
            problems.push("audit.onSinkFailure failClosed requires audit.sink.primary".to_string())
        }
        None => {}
    }
    if config.sink.format == ArchiveFormat::Parquet {
        problems.push("audit.sink.format parquet is not supported yet; use jsonl".to_string());
    }
    for export in &config.sink.export {
        check_export(export, problems);
    }
}

fn check_primary(primary: &PrimarySink, problems: &mut Vec<String>) {
    require(
        primary.provider.is_some(),
        "audit.sink.primary.provider",
        problems,
    );
    require(
        is_set(primary.container.as_deref()),
        "audit.sink.primary.container",
        problems,
    );
    require(
        is_set(primary.key_ref.as_deref()),
        "audit.sink.primary.keyRef",
        problems,
    );
}

fn check_export(export: &ExportSink, problems: &mut Vec<String>) {
    match export.endpoint.as_deref() {
        Some(endpoint) if !endpoint.is_empty() => {
            if carries_secrets(endpoint) {
                problems.push(
                    "audit.sink.export.endpoint must not carry a query string, fragment or credentials"
                        .to_string(),
                );
            }
        }
        _ => require(false, "audit.sink.export.endpoint", problems),
    }
}

fn check_stores(config: &AuditConfig, problems: &mut Vec<String>) {
    if let Some(host) = config.hot.postgres.host.as_deref()
        && !is_host_and_port(host)
    {
        problems
            .push("audit.hot.postgres.host must be a host name with an optional port".to_string());
    }
    if config.hot.backend == HotBackend::Tables && !is_set(config.hot.tables.account.as_deref()) {
        problems.push(
            "audit.hot.tables.account is required when audit.hot.backend is tables".to_string(),
        );
    }
    let targets = &config.exports.allowed_targets;
    if targets.iter().any(String::is_empty) {
        problems.push("audit.exports.allowedTargets must contain nonempty targets".to_string());
    }
    if targets
        .iter()
        .any(|target| is_url(target) && carries_url_secrets(target))
    {
        problems.push(
            "audit.exports.allowedTargets must not carry a query string, fragment or credentials"
                .to_string(),
        );
    }
}

fn warnings(config: &AuditConfig) -> Vec<String> {
    let retention = &config.retention;
    let differs = matches!(
        (retention.days, retention.deleted_account_days),
        (Some(days), Some(deleted)) if days != deleted
    );
    if differs && config.erasure == Erasure::None {
        return vec![
            "audit.retention.deletedAccountDays differs from audit.retention.days while audit.erasure is none. \
             The storage lock keeps every record for the longer period. The shorter one applies only to \
             exports and the hot store."
                .to_string(),
        ];
    }
    Vec::new()
}

fn require(present: bool, path: &str, problems: &mut Vec<String>) {
    if !present {
        problems.push(format!("{path} is required"));
    }
}

fn is_set(value: Option<&str>) -> bool {
    value.is_some_and(|value| !value.is_empty())
}

/// Whether an endpoint has a query string, a fragment or a user name and password before its host.
pub(crate) fn carries_secrets(endpoint: &str) -> bool {
    endpoint.contains(['?', '#']) || authority(endpoint).contains('@')
}

pub(crate) fn is_url(target: &str) -> bool {
    target.contains("://")
}

/// Whether a URL has a query string, a fragment or a user name and password before its host.
fn carries_url_secrets(url: &str) -> bool {
    url.contains(['?', '#']) || authority(url).contains('@')
}

/// The part after the scheme, up to the first slash, query or fragment.
pub(crate) fn authority(endpoint: &str) -> &str {
    let rest = endpoint
        .split_once("://")
        .map_or(endpoint, |(_, rest)| rest);
    rest.split(['/', '?', '#']).next().unwrap_or_default()
}

/// A DNS name, IPv4 address or bracketed IPv6 address, with an optional numeric port.
pub(crate) fn is_host_and_port(text: &str) -> bool {
    let (host, port) = match text.strip_prefix('[') {
        Some(rest) => match rest.split_once(']') {
            Some((address, port)) if is_ipv6(address) => ("ipv6", port),
            _ => return false,
        },
        None => text.split_at(text.find(':').unwrap_or(text.len())),
    };
    let port_ok = port.is_empty()
        || port
            .strip_prefix(':')
            .is_some_and(|digits| !digits.is_empty() && digits.chars().all(|d| d.is_ascii_digit()));
    port_ok && is_name(host)
}

fn is_ipv6(address: &str) -> bool {
    !address.is_empty()
        && address
            .chars()
            .all(|c| c.is_ascii_hexdigit() || ":.".contains(c))
}

fn is_name(host: &str) -> bool {
    !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-.".contains(c))
}
