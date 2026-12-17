//! Which attributes mark code that exists only in tests.

use syn::punctuated::Punctuated;
use syn::{Attribute, Meta, Token};

/// Whether the attributes make the item exist only in tests: `#[cfg(test)]`, a condition
/// that needs `test` (`all(test, unix)`), or a test marker such as `#[test]` and
/// `#[tokio::test]`. `cfg(any(test, ...))` does not: the item also exists outside tests.
pub fn has_test_attribute(attributes: &[Attribute]) -> bool {
    attributes.iter().any(is_test_attribute)
}

fn is_test_attribute(attribute: &Attribute) -> bool {
    let path = attribute.path();
    if path.is_ident("cfg") {
        return attribute
            .parse_args::<Meta>()
            .is_ok_and(|condition| requires_test(&condition));
    }
    let is_marker = matches!(attribute.meta, Meta::Path(_) | Meta::List(_));
    is_marker
        && path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "test")
}

fn requires_test(condition: &Meta) -> bool {
    let list = match condition {
        Meta::Path(path) => return path.is_ident("test"),
        Meta::NameValue(_) => return false,
        Meta::List(list) => list,
    };
    let Ok(parts) = list.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated) else {
        return false;
    };
    if list.path.is_ident("all") {
        return parts.iter().any(requires_test);
    }
    list.path.is_ident("any") && !parts.is_empty() && parts.iter().all(requires_test)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attributes(source: &str) -> Vec<Attribute> {
        let item: syn::ItemFn = syn::parse_str(&format!("{source} fn f() {{}}")).unwrap();
        item.attrs
    }

    #[test]
    fn recognises_code_that_exists_only_in_tests() {
        for source in [
            "#[cfg(test)]",
            "#[test]",
            "#[tokio::test]",
            "#[tokio::test(flavor = \"multi_thread\")]",
            "#[cfg(all(test, unix))]",
            "#[cfg(all(unix, test))]",
            "#[cfg(any(test))]",
        ] {
            assert!(has_test_attribute(&attributes(source)), "{source}");
        }
    }

    #[test]
    fn leaves_code_that_may_exist_outside_tests_as_product_code() {
        for source in [
            "",
            "#[inline]",
            "#[cfg(unix)]",
            "#[cfg(not(test))]",
            "#[cfg(any(test, feature = \"testing\"))]",
            "#[cfg(all(unix, not(test)))]",
            "#[cfg(feature = \"test\")]",
            "#[cfg_attr(test, derive(Debug))]",
            "#[derive(Debug)]",
        ] {
            assert!(!has_test_attribute(&attributes(source)), "{source}");
        }
    }
}
