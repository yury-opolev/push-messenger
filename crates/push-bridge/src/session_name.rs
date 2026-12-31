//! The name of a session, as the server takes it and as a person reads it in one line.

/// The longest display name the server takes.
const NAME_CHARS: usize = 64;

/// `name` on one line, at most 64 characters, without the characters that nobody sees.
pub fn session_name(name: &str) -> String {
    let is_seen = |char: &char| char.is_whitespace() || !(char.is_control() || turns_text(*char));
    let seen: String = name.chars().filter(is_seen).collect();
    let line = seen.split_whitespace().collect::<Vec<_>>().join(" ");
    let short: String = line.chars().take(NAME_CHARS).collect();
    short.trim_end().to_owned()
}

/// A character that changes the direction of the text around it: with it, a name can look like
/// another one.
fn turns_text(char: char) -> bool {
    matches!(char, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_one_line_without_hidden_characters() {
        for (given, shown) in [
            ("  Fix \t the\n cart ", "Fix the cart"),
            ("a\u{7}b\u{1b}[31m", "ab[31m"),
            ("\u{202e}evil\u{2066}x\u{200f}\u{61c}", "evilx"),
            ("\u{202e} \u{1}\n", ""),
            ("", ""),
            ("caf\u{e9} \u{1f6d2}", "caf\u{e9} \u{1f6d2}"),
        ] {
            assert_eq!(session_name(given), shown, "{given:?}");
        }
        let long = format!("{} end", "x".repeat(63));
        assert_eq!(session_name(&long), "x".repeat(63));
        assert_eq!(
            session_name(&"\u{e9}".repeat(70)).chars().count(),
            NAME_CHARS
        );
    }
}
