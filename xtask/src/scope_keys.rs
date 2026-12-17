//! The keys of the list of old problems say which limit applies: test code has its own
//! entries, so that a large value in a test cannot hide growth in product code.

use crate::limits::Scope;

/// What a key of test code ends with.
const TEST_ENDING: &str = " (tests)";

/// `key` as the list holds it: unchanged for product code, with ` (tests)` after it for
/// test code.
pub fn scoped_key(key: &str, scope: Scope) -> String {
    match scope {
        Scope::Product => key.to_string(),
        Scope::Test => format!("{key}{TEST_ENDING}"),
    }
}

/// The key without the ending that `scoped_key` adds, and the scope the ending says.
pub fn split_scoped_key(key: &str) -> (&str, Scope) {
    match key.strip_suffix(TEST_ENDING) {
        Some(plain) => (plain, Scope::Test),
        None => (key, Scope::Product),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaves_the_key_of_product_code_alone_and_marks_test_code() {
        assert_eq!(scoped_key("crates/a run", Scope::Product), "crates/a run");
        assert_eq!(
            scoped_key("crates/a run", Scope::Test),
            "crates/a run (tests)"
        );
    }

    #[test]
    fn splits_a_key_back_into_the_plain_key_and_its_scope() {
        assert_eq!(
            split_scoped_key("crates/a run (tests)"),
            ("crates/a run", Scope::Test)
        );
        assert_eq!(
            split_scoped_key("crates/a run"),
            ("crates/a run", Scope::Product)
        );
        assert_eq!(
            split_scoped_key("a (tests) b"),
            ("a (tests) b", Scope::Product)
        );
    }
}
