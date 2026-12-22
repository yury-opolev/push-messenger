//! Text detection: UTF-8 without control characters, then the markup and JSON it may be.

const HTML_STARTS: &[&str] = &[
    "<!doctype html",
    "<html",
    "<head",
    "<body",
    "<script",
    "<iframe",
    "<style",
    "<title",
    "<div",
    "<table",
    "<h1",
    "<p>",
    "<p ",
    "<a ",
    "<b>",
    "<br",
    "<img",
    "<link",
    "<meta",
    "<font",
];
const SNIFF_BYTES: usize = 1024;

/// The type of text bytes, or `None` when they are not text.
pub(super) fn sniff(head: &[u8]) -> Option<&'static str> {
    let body = head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head);
    if !is_text(body) {
        return None;
    }
    let start = body
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(body.len());
    let lead = &body[start..body.len().min(start + SNIFF_BYTES)];
    let lower = String::from_utf8_lossy(lead).to_ascii_lowercase();
    Some(
        markup(&lower)
            .or_else(|| json(&lower))
            .unwrap_or("text/plain"),
    )
}

/// UTF-8 whose only control characters are tab, newline, form feed, carriage return and
/// escape. A multi-byte character cut by the end of the head does not count as invalid.
fn is_text(bytes: &[u8]) -> bool {
    let valid = match std::str::from_utf8(bytes) {
        Ok(_) => true,
        Err(error) => error.error_len().is_none(),
    };
    valid
        && !bytes
            .iter()
            .any(|&byte| (byte < 0x20 && !b"\t\n\x0c\r\x1b".contains(&byte)) || byte == 0x7F)
}

fn markup(lower: &str) -> Option<&'static str> {
    if lower.starts_with("<?xml") {
        Some(if lower.contains("<svg") {
            "image/svg+xml"
        } else {
            "application/xml"
        })
    } else if lower.starts_with("<svg") {
        Some("image/svg+xml")
    } else if HTML_STARTS.iter().any(|tag| lower.starts_with(tag)) {
        Some("text/html")
    } else {
        None
    }
}

/// JSON starts with an object or an array whose first token is JSON, not prose like `[INFO]`.
fn json(lower: &str) -> Option<&'static str> {
    let mut chars = lower.chars();
    let opener = chars.next()?;
    let next = chars.find(|c| !c.is_whitespace())?;
    let plausible = match opener {
        '{' => matches!(next, '"' | '}'),
        '[' => matches!(next, '"' | '{' | '[' | ']'),
        _ => false,
    };
    plausible.then_some("application/json")
}
