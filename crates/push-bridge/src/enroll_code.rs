//! Where `enroll` gets the owner's one-time code: an argument, standard input or the
//! environment. The code is a secret: it never shows in a `Debug` text or in an error.

use std::fmt;
use std::io::{BufRead, Read};

/// The name of the variable that holds the code.
pub const ENROLL_CODE_ENV: &str = "PUSH_AGENT_ENROLL_CODE";

/// The longest code, in bytes.
const MAX_CODE_BYTES: usize = 256;

/// The most that is read from standard input: a code with room for blanks around it.
const MAX_LINE_BYTES: usize = 1024;

const TOO_LONG: &str = "the code is longer than 256 bytes";

const NEEDS_A_CODE: &str = "enroll needs a code: --code <code>, --code - or PUSH_AGENT_ENROLL_CODE";

/// Where `enroll` gets the owner's code.
#[derive(Clone, PartialEq, Eq)]
pub enum CodeSource {
    Argument(String),
    StandardInput,
    Environment,
}

impl fmt::Debug for CodeSource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Argument(_) => formatter.write_str("Argument(<hidden>)"),
            Self::StandardInput => formatter.write_str("StandardInput"),
            Self::Environment => formatter.write_str("Environment"),
        }
    }
}

/// The source that the `--code` option names: none is the environment, `-` is standard
/// input, anything else is the code itself.
pub fn code_source(option: Option<String>) -> CodeSource {
    match option {
        None => CodeSource::Environment,
        Some(code) if code == "-" => CodeSource::StandardInput,
        Some(code) => CodeSource::Argument(code),
    }
}

/// Reads the code; the error is a sentence for the person, without the code.
pub fn read_code(
    source: &CodeSource,
    input: &mut dyn BufRead,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<String, String> {
    match source {
        CodeSource::Argument(code) => checked(code, "the code is empty"),
        CodeSource::StandardInput => {
            let line = read_line(input)?;
            checked(&line, "the code on standard input is empty")
        }
        CodeSource::Environment => {
            let value = env(ENROLL_CODE_ENV).unwrap_or_default();
            checked(&value, NEEDS_A_CODE)
        }
    }
}

/// Reads the code from this process's standard input and environment.
pub fn read_process_code(source: &CodeSource) -> Result<String, String> {
    read_code(source, &mut std::io::stdin().lock(), &|name| {
        std::env::var(name).ok()
    })
}

/// The first line of the input, read in a bounded way so that a stream without line ends
/// cannot fill the memory.
fn read_line(input: &mut dyn BufRead) -> Result<String, String> {
    let mut bytes = Vec::new();
    (&mut *input)
        .take(MAX_LINE_BYTES as u64)
        .read_until(b'\n', &mut bytes)
        .map_err(|_| "the code on standard input could not be read".to_owned())?;
    if bytes.len() == MAX_LINE_BYTES && !bytes.ends_with(b"\n") {
        return Err(TOO_LONG.to_owned());
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| "the code on standard input is not text".to_owned())?;
    Ok(without_mark(&text).to_owned())
}

/// The text without the byte order mark that Windows programs may put first.
pub(crate) fn without_mark(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

/// The code without blanks around it; `empty` is the error for a code that is not there.
pub(crate) fn checked(text: &str, empty: &str) -> Result<String, String> {
    let code = text.trim();
    if code.is_empty() {
        return Err(empty.to_owned());
    }
    if code.len() > MAX_CODE_BYTES {
        return Err(TOO_LONG.to_owned());
    }
    Ok(code.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_env(_: &str) -> Option<String> {
        None
    }

    fn read(source: &CodeSource, input: &str) -> Result<String, String> {
        read_code(source, &mut input.as_bytes(), &no_env)
    }

    #[test]
    fn the_option_names_the_source() {
        assert_eq!(code_source(None), CodeSource::Environment);
        assert_eq!(code_source(Some("-".into())), CodeSource::StandardInput);
        assert_eq!(
            code_source(Some("ABCD".into())),
            CodeSource::Argument("ABCD".into())
        );
    }

    #[test]
    fn an_argument_is_the_code() {
        assert_eq!(
            read(&CodeSource::Argument("ABCD-1234".into()), ""),
            Ok("ABCD-1234".into())
        );
    }

    #[test]
    fn standard_input_gives_its_first_line_trimmed() {
        assert_eq!(
            read(&CodeSource::StandardInput, "  ABCD-1234 \r\nsecond\n"),
            Ok("ABCD-1234".into())
        );
        assert_eq!(
            read(&CodeSource::StandardInput, "ABCD-1234"),
            Ok("ABCD-1234".into())
        );
    }

    #[test]
    fn an_empty_line_or_no_input_is_refused() {
        for input in ["", "\n", "   \n"] {
            assert_eq!(
                read(&CodeSource::StandardInput, input),
                Err("the code on standard input is empty".to_owned()),
                "{input:?}"
            );
        }
    }

    #[test]
    fn a_code_over_256_bytes_is_refused_and_256_is_taken() {
        let long = "a".repeat(257);
        let exact = "a".repeat(256);
        let error = Err("the code is longer than 256 bytes".to_owned());
        assert_eq!(
            read(&CodeSource::StandardInput, &format!("{long}\n")),
            error
        );
        assert_eq!(read(&CodeSource::StandardInput, &long), error);
        assert_eq!(read(&CodeSource::Argument(long), ""), error);
        assert_eq!(read(&CodeSource::StandardInput, &exact), Ok(exact));
    }

    #[test]
    fn a_huge_line_is_not_read_whole() {
        let mut input = std::io::Cursor::new(vec![b'a'; 100_000]);
        let result = read_code(&CodeSource::StandardInput, &mut input, &no_env);
        assert_eq!(result, Err("the code is longer than 256 bytes".to_owned()));
        assert!(input.position() < 2_000);
    }

    #[test]
    fn one_leading_byte_order_mark_is_not_part_of_the_code() {
        assert_eq!(
            read(&CodeSource::StandardInput, "\u{feff}ABCD-1234\r\n"),
            Ok("ABCD-1234".into())
        );
        assert_eq!(
            read(&CodeSource::StandardInput, "\u{feff}\r\n"),
            Err("the code on standard input is empty".to_owned())
        );
    }

    #[test]
    fn bytes_that_are_not_text_are_refused() {
        let mut input: &[u8] = &[0xff, 0xfe, b'\n'];
        assert_eq!(
            read_code(&CodeSource::StandardInput, &mut input, &no_env),
            Err("the code on standard input is not text".to_owned())
        );
    }

    #[test]
    fn the_environment_gives_the_variable_trimmed() {
        let env = |name: &str| {
            assert_eq!(name, ENROLL_CODE_ENV);
            Some(" ABCD-1234 ".to_owned())
        };
        let mut input: &[u8] = b"";
        assert_eq!(
            read_code(&CodeSource::Environment, &mut input, &env),
            Ok("ABCD-1234".into())
        );
    }

    #[test]
    fn no_code_at_all_says_where_it_may_come_from() {
        let message = "enroll needs a code: --code <code>, --code - or PUSH_AGENT_ENROLL_CODE";
        assert_eq!(read(&CodeSource::Environment, ""), Err(message.into()));
        let blank = |_: &str| Some("  ".to_owned());
        let mut input: &[u8] = b"";
        assert_eq!(
            read_code(&CodeSource::Environment, &mut input, &blank),
            Err(message.into())
        );
    }

    #[test]
    fn a_long_variable_is_refused() {
        let long = |_: &str| Some("a".repeat(300));
        let mut input: &[u8] = b"";
        assert_eq!(
            read_code(&CodeSource::Environment, &mut input, &long),
            Err("the code is longer than 256 bytes".to_owned())
        );
    }

    #[test]
    fn debug_never_shows_the_code() {
        let shown = format!("{:?}", CodeSource::Argument("SECRET-CODE".into()));
        assert!(!shown.contains("SECRET"), "{shown}");
        assert_eq!(format!("{:?}", CodeSource::StandardInput), "StandardInput");
        assert_eq!(format!("{:?}", CodeSource::Environment), "Environment");
    }
}
