//! What the backend and the people read about files: the lines a prompt carries, the
//! notes for the files that were not taken, and the owner's plain-word refusals.

use super::receive::{Received, Refused, Saved};

/// `512 bytes`, `2.4 KB`, `13.0 MB` or `1.2 GB` (powers of 1000).
pub fn size_text(bytes: u64) -> String {
    const UNITS: [(&str, u64); 3] = [("GB", 1_000_000_000), ("MB", 1_000_000), ("KB", 1_000)];
    for (unit, size) in UNITS {
        if bytes >= size {
            return format!("{}.{} {unit}", bytes / size, bytes % size * 10 / size);
        }
    }
    format!("{bytes} bytes")
}

/// `[file from owner: report.pdf → C:\work\.push-inbox\2026-12-22\report.pdf, 2.4 MB]`.
pub fn line(from: &str, saved: &Saved) -> String {
    format!(
        "[file from {from}: {} → {}, {}]",
        saved.name,
        saved.path.display(),
        size_text(saved.size)
    )
}

/// `text`, then each of `lines` on its own line; just the lines when `text` is blank.
pub fn with_lines(text: &str, lines: &[String]) -> String {
    let mut all = Vec::with_capacity(lines.len() + 1);
    if !text.trim().is_empty() {
        all.push(text.to_owned());
    }
    all.extend(lines.iter().cloned());
    all.join("\n")
}

/// `[file] caption` or `[n files] caption`: a message's files in the peek.
pub fn peek_text(count: usize, caption: &str) -> String {
    let label = match count {
        1 => "[file]".to_owned(),
        count => format!("[{count} files]"),
    };
    if caption.trim().is_empty() {
        label
    } else {
        format!("{label} {caption}")
    }
}

/// What a contact is told when their files are not taken.
pub const NOT_FROM_CONTACTS: &str = "This agent takes files from its owner only.";

/// The owner's note for a file the server refused (`code`: the server's), in plain words.
pub fn not_sent(code: &str) -> String {
    let why = match code {
        "type_not_allowed" => "its type is not allowed",
        "quota_exceeded" => "the storage quota is used up",
        "blocked_content" => "the server's scan blocked it",
        "file_too_large" | "payload_too_large" => "it is too large",
        code => code,
    };
    format!("A file the agent sent was refused by the server: {why}.")
}

/// The note for `count` files that were not taken, in place of their lines.
pub fn not_taken(count: usize) -> String {
    let what = match count {
        1 => "1 file".to_owned(),
        count => format!("{count} files"),
    };
    format!("({what} not received: this agent takes files from its owner only)")
}

/// What the backend reads for a message's files from `from`: `caption`, a line for each
/// file saved and, for the owner, one for each file not received. For anyone else nothing
/// (blank) when there is neither a caption nor a saved file.
pub fn prompt(from: &str, caption: &str, received: &Received) -> String {
    let mut lines: Vec<String> = received
        .saved
        .iter()
        .map(|saved| line(from, saved))
        .collect();
    for (name, why) in &received.refused {
        lines.push(format!(
            "[file from {from}: {name} not received ({})]",
            why.code()
        ));
    }
    if from != "owner" && received.saved.is_empty() && caption.trim().is_empty() {
        return String::new();
    }
    with_lines(caption, &lines)
}

/// What the sender is told of each file that was not saved.
pub fn told(received: &Received, inbox_bytes: u64) -> Vec<String> {
    let say = |(name, why): &(String, Refused)| refusal(name, *why, inbox_bytes);
    received.refused.iter().map(say).collect()
}

/// What the sender is told of a file that was not saved, in plain words.
pub fn refusal(name: &str, why: Refused, inbox_bytes: u64) -> String {
    match why {
        Refused::Quarantined => {
            format!("{name} was blocked by the server's scan, so it was not downloaded.")
        }
        Refused::StillScanning => {
            format!("{name} is still being scanned, so it was not downloaded. Send it again later.")
        }
        Refused::NoRoom => format!(
            "{name} is too large for the inbox, which holds up to {}.",
            size_text(inbox_bytes)
        ),
        Refused::Tampered => {
            format!("{name} was refused: its bytes did not match its checksum. Send it again.")
        }
        Refused::Inbox => format!("{name} could not be saved: the inbox is not usable."),
        Refused::Failed => format!("{name} could not be downloaded."),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn sizes_read_in_powers_of_a_thousand() {
        assert_eq!(size_text(0), "0 bytes");
        assert_eq!(size_text(999), "999 bytes");
        assert_eq!(size_text(2_400_000), "2.4 MB");
        assert_eq!(size_text(1_000), "1.0 KB");
        assert_eq!(size_text(250_000_000), "250.0 MB");
        assert_eq!(size_text(1_050_000_000), "1.0 GB");
    }

    #[test]
    fn a_line_names_the_sender_the_file_and_where_it_is() {
        let saved = Saved {
            name: "report.pdf".into(),
            path: PathBuf::from("in/2026-12-22/report.pdf"),
            size: 2_400_000,
        };
        let line = line("owner", &saved);
        assert!(
            line.starts_with("[file from owner: report.pdf → "),
            "{line}"
        );
        assert!(line.ends_with("report.pdf, 2.4 MB]"), "{line}");
        assert_eq!(
            with_lines("see", std::slice::from_ref(&line)),
            format!("see\n{line}")
        );
        assert_eq!(with_lines("  ", std::slice::from_ref(&line)), line);
    }

    #[test]
    fn the_peek_and_the_notes_count_the_files() {
        assert_eq!(peek_text(1, ""), "[file]");
        assert_eq!(peek_text(3, "logs"), "[3 files] logs");
        assert!(not_taken(1).starts_with("(1 file not received"));
        assert!(not_taken(2).starts_with("(2 files not received"));
    }

    #[test]
    fn every_refusal_says_why_in_plain_words() {
        for why in [
            Refused::Quarantined,
            Refused::StillScanning,
            Refused::NoRoom,
            Refused::Tampered,
            Refused::Inbox,
            Refused::Failed,
        ] {
            let text = refusal("a.zip", why, 5_000_000);
            assert!(text.starts_with("a.zip "), "{text}");
        }
        assert!(refusal("a.zip", Refused::NoRoom, 5_000_000).contains("5.0 MB"));
    }
}
