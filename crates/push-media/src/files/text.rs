//! Text detection: UTF-8 or UTF-16 without control characters, then the markup and JSON it may be.

const HTML_STARTS: &[&str] = &[
    "<!--",
    "<!doctype",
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
const SNIFF_CHARS: usize = 1024;

/// The type of text bytes, or `None` when they are not text.
pub(super) fn sniff(head: &[u8]) -> Option<&'static str> {
    let text = decode(head)?;
    if text.chars().any(is_forbidden_control) {
        return None;
    }
    let lead: String = text
        .trim_start()
        .chars()
        .take(SNIFF_CHARS)
        .collect::<String>()
        .to_ascii_lowercase();
    Some(
        markup(&lead)
            .or_else(|| json(&lead))
            .unwrap_or("text/plain"),
    )
}

/// Tab, newline, form feed, carriage return and escape are the control characters of text.
fn is_forbidden_control(c: char) -> bool {
    c.is_control() && !matches!(c, '\t' | '\n' | '\x0c' | '\r' | '\x1b')
}

/// The characters of UTF-8, or of UTF-16 with a byte order mark. A character cut by the end
/// of the head does not count as invalid; anything else malformed gives `None`.
fn decode(head: &[u8]) -> Option<String> {
    match head {
        [0xFF, 0xFE, rest @ ..] => decode_utf16(rest, u16::from_le_bytes),
        [0xFE, 0xFF, rest @ ..] => decode_utf16(rest, u16::from_be_bytes),
        _ => decode_utf8(head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head)),
    }
}

fn decode_utf8(bytes: &[u8]) -> Option<String> {
    match std::str::from_utf8(bytes) {
        Ok(text) => Some(text.to_owned()),
        Err(error) if error.error_len().is_none() => {
            Some(String::from_utf8_lossy(&bytes[..error.valid_up_to()]).into_owned())
        }
        Err(_) => None,
    }
}

fn decode_utf16(bytes: &[u8], unit: fn([u8; 2]) -> u16) -> Option<String> {
    let units = bytes.as_chunks::<2>().0.iter().map(|pair| unit(*pair));
    let mut decoded: Vec<Option<char>> = char::decode_utf16(units)
        .map(|result| result.ok())
        .collect();
    if decoded.last() == Some(&None) {
        decoded.pop();
    }
    decoded.into_iter().collect()
}

fn markup(lower: &str) -> Option<&'static str> {
    if lower.starts_with("<!doctype svg") || lower.starts_with("<svg") {
        Some("image/svg+xml")
    } else if lower.starts_with("<?xml") {
        Some(xml_type(lower))
    } else if HTML_STARTS.iter().any(|tag| lower.starts_with(tag)) {
        Some("text/html")
    } else {
        None
    }
}

/// XML holding an SVG root is an image format; XHTML is HTML.
fn xml_type(lower: &str) -> &'static str {
    if lower.contains("<html") {
        "text/html"
    } else if lower.contains("<svg") {
        "image/svg+xml"
    } else {
        "application/xml"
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
