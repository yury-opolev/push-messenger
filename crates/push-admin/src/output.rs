//! What the commands print, as text for a person.

use serde_json::Value;

/// Whether an export gave everything that was asked for.
pub fn is_complete(export: &Value) -> bool {
    export["report"]["complete"].as_bool().unwrap_or(false)
}

/// A size in bytes as a person reads it.
pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut size = bytes as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{size:.1} {}", UNITS[unit])
    }
}

fn text<'value>(value: &'value Value, path: &[&str]) -> &'value str {
    let found = path.iter().fold(value, |current, key| &current[*key]);
    found.as_str().unwrap_or("")
}

fn number(value: &Value, path: &[&str]) -> u64 {
    let found = path.iter().fold(value, |current, key| &current[*key]);
    found.as_u64().unwrap_or(0)
}

/// What an erasure destroyed, as one line.
pub fn render_erase(erased: &Value) -> String {
    let months: Vec<&str> = erased["months"]
        .as_array()
        .map(|months| months.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let subject = text(erased, &["subject"]);
    if months.is_empty() {
        return format!("No data keys of {subject} were left to destroy.\n");
    }
    format!(
        "Destroyed the data keys of {subject} for {}.\n",
        months.join(", ")
    )
}

/// The status as a few lines.
pub fn render_status(status: &Value) -> String {
    let archive = &status["archive"];
    let days = match (
        text(archive, &["oldest_day"]),
        text(archive, &["newest_day"]),
    ) {
        ("", _) | (_, "") => "no days yet".to_string(),
        (oldest, newest) => format!("days {oldest} to {newest}"),
    };
    let lines = [
        format!(
            "Audit trail, settings {}",
            text(status, &["config_version"])
        ),
        format!(
            "Archive:      {} of {} ({}%), {days}",
            human_bytes(number(archive, &["bytes"])),
            human_bytes(number(archive, &["quota_bytes"])),
            archive["used_percent"].as_f64().unwrap_or(0.0),
        ),
        format!("Hot store:    {}", hot(&status["hot"])),
        format!("Sink:         {}", sink(&status["sink"])),
        format!("Immutability: {}", immutability(&status["immutability"])),
        format!(
            "Bridges:      {}",
            if status["bridges"]["tracked"].as_bool().unwrap_or(false) {
                "tracked"
            } else {
                "not tracked"
            }
        ),
    ];
    lines.join("\n") + "\n"
}

fn hot(hot: &Value) -> String {
    if !hot["enabled"].as_bool().unwrap_or(false) {
        return "off".to_string();
    }
    let behind = number(hot, &["days_behind"]);
    let state = if behind == 0 {
        "up to date".to_string()
    } else {
        format!("{behind} finalized days not loaded")
    };
    format!(
        "on, {} days, {}, {state}",
        number(hot, &["days"]),
        human_bytes(number(hot, &["bytes"]))
    )
}

fn sink(sink: &Value) -> String {
    let waiting = number(sink, &["outbox_depth"]);
    if sink["healthy"].as_bool().unwrap_or(false) {
        return format!("healthy, {waiting} records waiting");
    }
    let outage = match text(sink, &["outage_since"]) {
        "" => String::new(),
        since => format!(", outage since {since}"),
    };
    format!("NOT healthy{outage}, {waiting} records waiting")
}

fn immutability(immutability: &Value) -> String {
    let backend = text(immutability, &["backend"]);
    match text(immutability, &["state"]) {
        "verified" => format!(
            "verified ({backend}) at {}",
            text(immutability, &["verified_at"])
        ),
        _ => format!("UNVERIFIED ({backend}): nothing proves that the archive refuses changes"),
    }
}

/// An export as a few lines, with the days that gave less than they should.
pub fn render_export(export: &Value) -> String {
    let package = &export["package"];
    let mut lines = vec![
        format!(
            "Export {} written to {}/{}/",
            text(export, &["export_id"]),
            text(export, &["target"]),
            text(export, &["export_id"])
        ),
        format!(
            "Records: {}. Label: {}. Expires: {}.",
            number(package, &["records"]),
            text(package, &["label"]),
            text(package, &["expires_at"])
        ),
    ];
    let days = export["report"]["days"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let findings: Vec<String> = days.iter().filter_map(finding).collect();
    if is_complete(export) && findings.is_empty() {
        lines.push("Complete: every day was read and verified.".to_string());
    } else if is_complete(export) {
        lines.push("Complete. Notes:".to_string());
    } else {
        lines.push("INCOMPLETE: some days could not be read in full.".to_string());
    }
    lines.extend(findings);
    lines.join("\n") + "\n"
}

/// Whether a load brought back every day that was asked for: a day that is loaded already
/// counts, a day that is not finalized or that another loader holds does not.
pub fn is_fully_loaded(load: &Value) -> bool {
    let busy = load["busy"].as_array().is_some_and(|busy| !busy.is_empty());
    let missing = load["skipped"].as_array().is_some_and(|skipped| {
        skipped
            .iter()
            .any(|day| text(day, &["reason"]) == "not_finalized")
    });
    !busy && !missing
}

/// A load as a few lines: what came back, until when, and the days left as they are.
pub fn render_load(load: &Value) -> String {
    let loaded = load["loaded"].as_array().cloned().unwrap_or_default();
    let records: u64 = loaded.iter().map(|day| number(day, &["records"])).sum();
    let mut lines = vec![format!(
        "Loaded {} days ({records} records) until {}.",
        loaded.len(),
        text(load, &["expires_at"])
    )];
    for day in load["skipped"].as_array().into_iter().flatten() {
        let reason = text(day, &["reason"]).replace('_', " ");
        lines.push(format!("  {}: {reason}", text(day, &["day"])));
    }
    for day in load["extended"].as_array().into_iter().flatten() {
        lines.push(format!(
            "  {}: loan kept until {}",
            text(day, &["day"]),
            text(day, &["expires_at"])
        ));
    }
    for day in load["busy"].as_array().into_iter().flatten() {
        lines.push(format!(
            "  {}: another loader holds it; ask again",
            day.as_str().unwrap_or("")
        ));
    }
    lines.join("\n") + "\n"
}

/// A line about a day that is a gap, still open, or has a note. `None` for a plain day.
fn finding(day: &Value) -> Option<String> {
    let date = text(day, &["day"]);
    let notes: Vec<&str> = day["notes"]
        .as_array()
        .map(|notes| notes.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let what = match text(day, &["source"]) {
        "gap" => format!("gap, {}", text(day, &["gap"]).replace('_', " ")),
        "open" => "the day is still open: its records are partial".to_string(),
        _ if notes.is_empty() => return None,
        _ => "read, with notes".to_string(),
    };
    let problems = match text(day, &["problems"]) {
        "" => String::new(),
        problems => format!(" ({problems})"),
    };
    let notes = if notes.is_empty() {
        String::new()
    } else {
        format!(" [{}]", notes.join(", "))
    };
    Some(format!("  {date}: {what}{problems}{notes}"))
}

#[cfg(test)]
mod tests;
