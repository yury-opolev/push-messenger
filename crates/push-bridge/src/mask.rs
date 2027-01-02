//! Secret masking and character caps for everything that leaves the machine: previews,
//! plans, step labels, thinking, text and command results.
//!
//! Masking errs on the side of hiding: a false positive costs a word of output, a false
//! negative leaks a secret into a message history the server keeps unencrypted.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::{Captures, Regex};

mod plain;

/// What a secret becomes.
pub const MASK: &str = "«masked»";

/// The words that make a name a secret's name.
macro_rules! secret_word {
    () => {
        "(?:key|secret|token|password|passwd|pwd)"
    };
}

/// A quoted value up to its closing quote (or the line's end); a backslash escapes the
/// next character, so `"p\"ss w0rd"` is one value.
macro_rules! quoted_value {
    () => {
        r#""(?:[^"\\\r\n]|\\.)*"?|'(?:[^'\\\r\n]|\\.)*'?"#
    };
}

/// A value after a name: a quoted string ([`quoted_value!`]), a string quoted with escaped
/// quotes inside a quoted string (`\"hunter2\"` in `"{\"password\":\"hunter2\"}"`), or
/// an unquoted run up to whitespace, `;`, `,`, `&`, `}` or `)`. An unquoted value never
/// starts with `=`, `:` or `>`, so `a == b`, `Type::path` and `key => value` are no pairs.
macro_rules! value {
    () => {
        concat!(
            "(?P<value>",
            quoted_value!(),
            r#"|\\"(?:[^"\\]|\\[^"])*(?:\\")?|[^\s;,&})"'=:>][^\s;,&})]*)"#,
        )
    };
}

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a valid pattern")
}

/// `-----BEGIN … KEY-----` to its `-----END … KEY-----`, or to the end of the text.
static PEM: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"(?s)-----BEGIN [A-Z0-9 ]*KEY-----.*?(?:-----END [A-Z0-9 ]*KEY-----|\z)")
});

static BEARER: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)\b(?P<scheme>bearer)\s+[A-Za-z0-9\-._~+/]+=*"));

/// Also a JWS with an empty signature (`alg: none`).
static JWT: LazyLock<Regex> =
    LazyLock::new(|| regex(r"\beyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]*"));

static CONNECTION_STRING: LazyLock<Regex> = LazyLock::new(|| {
    regex(r#"(?i)\b(?P<name>AccountKey|SharedAccessKey|SharedAccessSignature)=[^;\s"']+"#)
});

/// The signature of a SAS URL (`…?sv=…&sig=…`): the same secret as a
/// `SharedAccessSignature=` value, in a URL.
static SAS_SIGNATURE: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"(?i)(?P<name>[?&]sig=)[^&\s"'#]+"#));

/// `name=value`, `name: value`, `name := value`, `"name": "value"`, `'name'='value'`,
/// `\"name\":\"value\"` whose name is an identifier (no spaces: `token count: 12` is no
/// pair) containing a secret word.
static PAIR: LazyLock<Regex> = LazyLock::new(|| {
    regex(concat!(
        r#"(?i)(?P<name>\\?["']?[A-Za-z0-9_.-]*"#,
        secret_word!(),
        r#"[A-Za-z0-9_.-]*\\?["']?)(?P<delimiter>[ \t]*(?::=|[=:])[ \t]*)"#,
        value!(),
    ))
});

/// A long command-line flag naming a secret, then its value: `--password X`. The value
/// does not start with `-` (that is the next flag); `--name=value` is a [`PAIR`].
static FLAG: LazyLock<Regex> = LazyLock::new(|| {
    regex(concat!(
        r"(?i)(?P<name>--[A-Za-z0-9_-]*",
        secret_word!(),
        r#"[A-Za-z0-9_-]*)(?P<delimiter>[ \t]+)(?P<value>"#,
        quoted_value!(),
        r#"|[^\s"'-]\S*)"#,
    ))
});

static HEX_RUN: LazyLock<Regex> = LazyLock::new(|| regex(r"\b[0-9a-fA-F]{40,}\b"));

/// A hex run of 40 anywhere in a base64 run.
static HEX_IN_RUN: LazyLock<Regex> = LazyLock::new(|| regex(r"[0-9a-fA-F]{40,}"));

/// Base64 and base64url together, so a run mixing both alphabets is one run.
static BASE64_RUN: LazyLock<Regex> = LazyLock::new(|| regex(r"[A-Za-z0-9+/_-]{40,}={0,2}"));

/// A path segment made of words: lower-case letters and digits, each word optionally
/// capitalised (camelCase, PascalCase), joined by `-` or `_`.
static PATH_SEGMENT: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^(?:[A-Z]?[a-z0-9]+)+(?:[-_](?:[A-Z]?[a-z0-9]+)+)*$"));

/// The password in an address (`https://me:…@host/`): up to the last `@` before the path, so the
/// host stays in sight.
static ADDRESS: LazyLock<Regex> = LazyLock::new(|| {
    regex(r#"(?i)(?P<name>\b[a-z][a-z0-9+.-]*://[^\s/:@"'?#]*:)(?P<value>[^\s/"'?#]+)@"#)
});

/// Masks every secret pattern in `text`.
pub fn mask(text: &str) -> String {
    let text = Cow::Owned(mask_named(text));
    let text = replace(text, &HEX_RUN, |found| {
        (!found.is_git_hash()).then(|| MASK.to_owned())
    });
    let text = replace(text, &BASE64_RUN, |found| {
        (!found.is_git_hash()).then(|| mask_run(&found.caps[0]))
    });
    text.into_owned()
}

/// The same without what only looks random, such as a part of a path.
pub(crate) fn mask_named(text: &str) -> String {
    let text = PEM.replace_all(text, MASK);
    let text = replace(text, &BEARER, |found| {
        Some(format!("{} {MASK}", &found.caps["scheme"]))
    });
    let text = replace(text, &JWT, |_| Some(MASK.to_owned()));
    let text = replace(text, &CONNECTION_STRING, |found| {
        Some(format!("{}={MASK}", &found.caps["name"]))
    });
    let text = replace(text, &SAS_SIGNATURE, |found| {
        Some(format!("{}{MASK}", &found.caps["name"]))
    });
    let text = replace(text, &ADDRESS, |found| {
        let is_secret = !plain::is_variable(&found.caps["value"]);
        is_secret.then(|| format!("{}{MASK}@", &found.caps["name"]))
    });
    let text = replace(text, &PAIR, |found| {
        (!found.is_no_secret()).then(|| mask_value(&found.caps))
    });
    let text = replace(text, &FLAG, |found| {
        (!found.is_no_secret()).then(|| mask_value(&found.caps))
    });
    text.into_owned()
}

/// What a pattern found, and the text that it stands in.
struct Found<'t> {
    text: &'t str,
    caps: Captures<'t>,
}

/// Replaces what `pattern` finds. `None` from `with`: it is no secret, and the search goes on inside
/// it.
fn replace<'t>(
    text: Cow<'t, str>,
    pattern: &Regex,
    with: impl Fn(&Found<'_>) -> Option<String>,
) -> Cow<'t, str> {
    let mut out = String::new();
    let (mut copied, mut from) = (0, 0);
    while let Some(caps) = pattern.captures_at(&text, from) {
        let whole = caps.get_match();
        let found = Found { text: &text, caps };
        if let Some(masked) = with(&found) {
            out.push_str(&text[copied..whole.start()]);
            out.push_str(&masked);
            copied = whole.end();
            from = whole.end();
        } else {
            let value = found.caps.name("value").map_or(whole.end(), |value| {
                let first = value.as_str().chars().next();
                value.start() + first.map_or(1, char::len_utf8)
            });
            from = value;
        }
    }
    if copied == 0 {
        return text;
    }
    out.push_str(&text[copied..]);
    Cow::Owned(out)
}

/// Keeps the name, the delimiter and a quoted value's quotes (escaped or not); masks the
/// value.
fn mask_value(caps: &Captures<'_>) -> String {
    let value = &caps["value"];
    let quote = ["\\\"", "\"", "'"]
        .into_iter()
        .find(|quote| value.starts_with(quote));
    let (open, close) = match quote {
        Some(quote) => {
            let closed = value.len() > quote.len() && value.ends_with(quote);
            (quote, if closed { quote } else { "" })
        }
        None => ("", ""),
    };
    format!("{}{}{open}{MASK}{close}", &caps["name"], &caps["delimiter"])
}

/// A base64 run is masked when it looks random, unless it is a path.
///
/// Random-looking: it has an upper-case letter, a lower-case letter and a digit, or `=`
/// padding, or a `+`, or a hex run of 40 (`HEX_RUN` needs word boundaries, so it misses
/// one after `_`). Long names (`push-bridge-test-3f2a9c1e-…`,
/// `a_very_long_function_name_in_snake_case`) have no such mix and are kept; a random
/// base64 secret of 40 characters almost always has all three.
///
/// Long Unix and relative paths (`/home/me/projects/push-messenger/crates/…`) are runs of
/// the base64 alphabet too. A run counts as a path only when it has at least two `/`, no
/// `+`, no `=` padding, and every segment is shorter than 40 characters and made of words
/// ([`PATH_SEGMENT`]). A random base64 string almost never passes the word test: it has
/// upper-case letters in a row or digits followed by capitals. (Windows paths need no
/// exception: `\` and `:` end a run.)
fn mask_run(run: &str) -> String {
    if looks_random(run) { MASK } else { run }.to_owned()
}

fn looks_random(run: &str) -> bool {
    let has = |is_it: fn(&char) -> bool| run.chars().any(|c| is_it(&c));
    let mixed =
        has(char::is_ascii_uppercase) && has(char::is_ascii_lowercase) && has(char::is_ascii_digit);
    let is_padded = run.contains('+') || run.ends_with('=');
    is_padded || ((mixed || HEX_IN_RUN.is_match(run)) && !is_path(run))
}

fn is_path(run: &str) -> bool {
    let is_name = |name: &str| name.is_empty() || (name.len() < 40 && PATH_SEGMENT.is_match(name));
    run.matches('/').count() >= 2 && run.split('/').all(is_name)
}

/// At most `max` characters; when cut, ends with "…" (the result then has `max` chars).
pub fn cap(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    if max == 0 {
        return String::new();
    }
    let mut capped: String = text.chars().take(max - 1).collect();
    capped.push('…');
    capped
}

/// `cap(mask(text), max)`: masked before it is cut, so a cut never shortens a secret
/// below the length that marks it.
pub fn masked(text: &str, max: usize) -> String {
    cap(&mask(text), max)
}

/// One line: line breaks and tabs become spaces and runs of spaces collapse; then masked
/// and capped.
pub fn masked_line(text: &str, max: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    masked(&line, max)
}

#[cfg(test)]
mod tests {
    use super::*;

    const B64_40: &str = "QWxhZGRpbjpvcGVuIHNlc2FtZQ0K4fG7hJk2LmNo";

    fn masks(input: &str, expected: &str) {
        assert_eq!(mask(input), expected, "input: {input}");
    }

    fn keeps(input: &str) {
        assert_eq!(mask(input), input);
    }

    #[test]
    fn a_private_key_block_is_masked() {
        masks(
            "key:\n-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEA\nabc\n-----END RSA PRIVATE KEY-----\ndone",
            "key:\n«masked»\ndone",
        );
        masks(
            "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY----- and -----BEGIN EC PRIVATE KEY-----x-----END EC PRIVATE KEY-----",
            "«masked» and «masked»",
        );
    }

    #[test]
    fn an_unterminated_private_key_block_is_masked_to_the_end() {
        masks(
            "before -----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjE\nmore",
            "before «masked»",
        );
    }

    #[test]
    fn a_bearer_token_is_masked() {
        masks(
            "Authorization: Bearer abc.DEF-123_~+/xyz== next",
            "Authorization: Bearer «masked» next",
        );
        masks(
            "curl -H 'authorization: bearer t0k3n'",
            "curl -H 'authorization: bearer «masked»'",
        );
    }

    #[test]
    fn a_jwt_is_masked() {
        masks(
            "token eyJhbGciOiJFUzI1NiJ9.eyJzdWIiOiIxIn0.c2lnbmF0dXJl here",
            "token «masked» here",
        );
    }

    #[test]
    fn a_jws_with_an_empty_signature_is_masked() {
        masks("x eyJhbGciOiJub25lIn0.eyJzdWIiOiIxIn0. y", "x «masked» y");
    }

    #[test]
    fn connection_string_secrets_are_masked() {
        masks(
            "DefaultEndpointsProtocol=https;AccountName=demo;AccountKey=abc/def+ghi==;EndpointSuffix=core.windows.net",
            "DefaultEndpointsProtocol=https;AccountName=demo;AccountKey=«masked»;EndpointSuffix=core.windows.net",
        );
        masks(
            "Endpoint=sb://x.servicebus.windows.net/;SharedAccessKeyName=root;SharedAccessKey=k3y",
            "Endpoint=sb://x.servicebus.windows.net/;SharedAccessKeyName=«masked»;SharedAccessKey=«masked»",
        );
        masks(
            "SharedAccessSignature=sv=2020&sig=abc;BlobEndpoint=https://x",
            "SharedAccessSignature=«masked»;BlobEndpoint=https://x",
        );
    }

    #[test]
    fn a_sas_signature_in_a_url_is_masked() {
        masks(
            "https://acct.blob.core.windows.net/c/b?sv=2022-11-02&sig=a%2Bb%3D&se=2026",
            "https://acct.blob.core.windows.net/c/b?sv=2022-11-02&sig=«masked»&se=2026",
        );
    }

    #[test]
    fn a_name_value_pair_with_a_secret_name_is_masked() {
        masks("api_key=abc123 next", "api_key=«masked» next");
        masks("PGPASSWORD=hunter2 psql", "PGPASSWORD=«masked» psql");
        masks("db_pwd=x;user=y", "db_pwd=«masked»;user=y");
        masks(
            "export GITHUB_TOKEN = ghp_abc",
            "export GITHUB_TOKEN = «masked»",
        );
        masks(
            "https://x/cb?access_token=abc&state=1",
            "https://x/cb?access_token=«masked»&state=1",
        );
    }

    #[test]
    fn a_name_colon_value_pair_is_masked() {
        masks(
            "clientSecret: s3cr3t, other: 1",
            "clientSecret: «masked», other: 1",
        );
        masks("{password:abc}", "{password:«masked»}");
    }

    #[test]
    fn a_quoted_pair_is_masked_up_to_its_closing_quote() {
        masks(
            r#"{"client_secret": "two words", "id": "x"}"#,
            r#"{"client_secret": "«masked»", "id": "x"}"#,
        );
        masks("'apiKey'='a b c' rest", "'apiKey'='«masked»' rest");
        masks(r#"$env:API_KEY = "abc""#, r#"$env:API_KEY = "«masked»""#);
    }

    #[test]
    fn an_escaped_json_pair_is_masked() {
        masks(
            r#"curl -d "{\"password\":\"hunter2\"}" https://x"#,
            r#"curl -d "{\"password\":\"«masked»\"}" https://x"#,
        );
        masks(
            r#"echo "{\"api_key\": \"two words\", \"id\": 1}""#,
            r#"echo "{\"api_key\": \"«masked»\", \"id\": 1}""#,
        );
    }

    #[test]
    fn a_go_short_variable_declaration_is_masked() {
        masks(r#"apiKey := "sk-live-abc""#, r#"apiKey := "«masked»""#);
        masks("token:=abc next", "token:=«masked» next");
    }

    #[test]
    fn a_quoted_value_with_escaped_quotes_is_masked_whole() {
        masks(
            r#"{"password": "p\"ss w0rd"}"#,
            r#"{"password": "«masked»"}"#,
        );
        masks(r"pwd='it\'s secret' x", r"pwd='«masked»' x");
        masks(
            r#"tool --password "p\"ss w0rd" x"#,
            r#"tool --password "«masked»" x"#,
        );
    }

    #[test]
    fn common_secret_forms_are_masked() {
        masks(
            "password: hunter2\nuser: me",
            "password: «masked»\nuser: me",
        );
        masks("set API_KEY=abc123", "set API_KEY=«masked»");
        masks(
            r#"$env:GITHUB_TOKEN = "ghp_x""#,
            r#"$env:GITHUB_TOKEN = "«masked»""#,
        );
        masks(
            "https://x/y?token=abc&z=1",
            "https://x/y?token=«masked»&z=1",
        );
        masks(
            "a\n-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjE\nQyNTUxOQ\n-----END OPENSSH PRIVATE KEY-----\nb",
            "a\n«masked»\nb",
        );
        masks("x --password hunter2", "x --password «masked»");
        masks(
            "Authorization: Bearer abc.def",
            "Authorization: Bearer «masked»",
        );
    }

    #[test]
    fn a_long_flag_naming_a_secret_masks_its_value() {
        masks(
            "tool --password hunter2 --verbose",
            "tool --password «masked» --verbose",
        );
        masks(
            "tool --api-token \"a b\" x",
            "tool --api-token \"«masked»\" x",
        );
        masks(
            "tool --client-secret=abc x",
            "tool --client-secret=«masked» x",
        );
        keeps("tool --token-file --verbose");
    }

    #[test]
    fn a_hex_run_of_40_is_masked_and_39_is_not() {
        let hex40 = "0123456789abcdef0123456789ABCDEF01234567";
        masks(&format!("sha {hex40} end"), "sha «masked» end");
        keeps(&format!("sha {} end", &hex40[..39]));
    }

    #[test]
    fn a_base64_run_of_40_is_masked() {
        masks(&format!("k {B64_40} e"), "k «masked» e");
        masks(
            "k QWxhZGRpbjpvcGVuIHNlc2FtZQ0K4fG7hJk2LmNoZQ== e",
            "k «masked» e",
        );
        masks(
            "k QWxh_ZGRpbjpvcGVu-IHNlc2FtZQ0K4fG7hJk2LmNo e",
            "k «masked» e",
        );
    }

    #[test]
    fn a_base64_run_with_slashes_is_masked() {
        masks(
            "k QWxhZGRp/bjpvcGVuIHNlc2/FtZQ0K4fG7hJk2LmNo e",
            "k «masked» e",
        );
        masks(
            "k a/b/QWxhZGRpbjpvcGVuIHNlc2FtZQ0K4fG7hJk2LmNo e",
            "k «masked» e",
        );
        masks(
            "k some/word/like/segments+with/plus/abcdefgh e",
            "k «masked» e",
        );
    }

    #[test]
    fn a_long_path_is_not_masked() {
        keeps("/home/someone/projects/push-messenger/crates/push-bridge/src");
        keeps("docs/superpowers/plans/2026-10-29-agent-bridge-implementation");
        keeps("/Users/Someone/Projects/PushMessenger/crates/push_bridge/src");
    }

    #[test]
    fn ordinary_text_is_not_masked() {
        for input in [
            "src/main.rs",
            r"C:\Users\me\project\file.txt",
            "/usr/local/share/doc/package/README.md",
            "cargo test --workspace",
            "the key is in the drawer",
            "token count: 12",
            "123e4567-e89b-12d3-a456-426614174000",
            "commit 56abe0c fixed it",
            "https://github.com/yury-opolev/push-messenger/pull/123",
            "SecretStore::load(&self, key)",
            "match key => value",
            "if key == other {",
            "count := len(items)",
        ] {
            keeps(input);
        }
    }

    /// Accepted false positives: any identifier containing a secret word counts as a
    /// secret name.
    #[test]
    fn a_name_merely_containing_a_secret_word_is_masked() {
        masks("monkey=banana", "monkey=«masked»");
        masks("keyboard: logitech", "keyboard: «masked»");
    }

    #[test]
    fn masking_twice_changes_nothing_more() {
        let once = mask("api_key=abc Bearer xyz AccountKey=q");
        assert_eq!(mask(&once), once);
    }

    #[test]
    fn random_base64_and_tokens_are_masked() {
        masks(
            "s 9xK2mQ7vLp4RtZ8wNc3BfH6jYd1GsA5eUo0iWq2T e",
            "s «masked» e",
        );
        // Built at run time, so secret scanners do not flag the source.
        let github = format!("{}_{}", "ghp", "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8");
        assert_eq!(github.len(), 40);
        masks(&format!("t {github} e"), "t «masked» e");
        masks(
            "p abcdefghijklmnopqrstuvwxyzabcdefghijklmn== e",
            "p «masked» e",
        );
        masks(
            "p abcdefghijklmnopqrst+vwxyzabcdefghijklmn e",
            "p «masked» e",
        );
        masks(
            "h x_0123456789abcdef0123456789abcdef01234567 e",
            "h «masked» e",
        );
    }

    #[test]
    fn long_names_are_not_masked() {
        keeps("push-bridge-test-3f2a9c1e-7b4d-4e8a-9c21-5d6f7a8b9c0d");
        keeps("/tmp/push-bridge-test-3f2a9c1e-7b4d-4e8a-9c21-5d6f7a8b9c0d/root/work");
        keeps("a_very_long_function_name_in_snake_case_x");
        keeps("a-very-long-kebab-case-name-for-a-feature-flag");
        keeps("SOME_VERY_LONG_CONSTANT_NAME_IN_SCREAMING_CASE");
    }

    /// The bridge does nothing else meanwhile. The time must grow with the text, and not faster.
    #[test]
    fn a_text_full_of_pairs_takes_no_long_time() {
        let hash = "0123456789abcdef0123456789abcdef01234567";
        for piece in [
            "KEY=$A \"k\" ",
            "a_key=\"$A\" ",
            "x://key:$A ",
            "\"key:\" ",
            "KEY=abc ",
            "--key $A ",
            &format!("git show {hash} "),
        ] {
            let time = |count: usize| {
                let text = piece.repeat(count);
                let took = || {
                    let start = std::time::Instant::now();
                    mask(&text);
                    start.elapsed()
                };
                (0..3).map(|_| took()).min().unwrap()
            };
            let (short, long) = (time(1_000), time(16_000));
            // Sixteen times the text. Before, it was up to 256 times the time.
            assert!(long < short * 64, "{piece}: {short:?}, {long:?}");
        }
    }

    #[test]
    fn cap_counts_characters() {
        assert_eq!(cap("short", 10), "short");
        assert_eq!(cap("exactly", 7), "exactly");
        assert_eq!(cap("abcdefgh", 5), "abcd…");
        assert_eq!(cap("ééééé", 3), "éé…");
        assert_eq!(cap("ééééé", 3).chars().count(), 3);
        assert_eq!(cap("abc", 0), "");
    }

    #[test]
    fn masked_masks_before_it_cuts() {
        // Mixed case and digits: a run of lower case and digits alone is kept now.
        let secret = "zQ9".repeat(15);
        let shown = masked(&format!("a long line then the value {secret}"), 30);
        assert!(!shown.contains("zQ9"), "{shown}");
        assert_eq!(shown.chars().count(), 30);
    }

    #[test]
    fn masked_line_flattens_then_masks() {
        assert_eq!(
            masked_line("  first\r\nsecond\t\tthird  \n password:\n hunter2 ", 100),
            "first second third password: «masked»"
        );
        assert_eq!(masked_line("a\nb c d e", 5), "a b …");
    }
}
