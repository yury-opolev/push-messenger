//! Audit disclosure for the agent (docs/audit-trail.md): while a conversation is recorded
//! for the audit trail, what the backend gets from it carries one line that says so. It
//! says nothing more, so no member's opt-out shows. With audit off, nothing changes.

/// The line the backend gets with a text from a recorded conversation.
pub const RECORDED_LINE: &str =
    "[recorded: true — this conversation is recorded for audit, and every member is told]";

/// The owner's `text` with [`RECORDED_LINE`] before it when `recorded`; else `text` as it
/// is.
pub fn with_header(text: &str, recorded: bool) -> String {
    if recorded {
        format!("{RECORDED_LINE}\n{text}")
    } else {
        text.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_recorded_text_gets_the_line() {
        assert_eq!(with_header("hi\nthere", false), "hi\nthere");
        assert_eq!(with_header("hi", true), format!("{RECORDED_LINE}\nhi"));
    }
}
