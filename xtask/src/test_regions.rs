//! Where the test code is inside a file.

use std::ops::RangeInclusive;

use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Attribute, ImplItemFn, Item, TraitItemFn};

use crate::test_attributes::has_test_attribute;

/// The lines (first to last, 1-based) of every item that exists only in tests. An item
/// inside such an item is not listed again.
pub fn find_test_regions(file: &syn::File) -> Vec<RangeInclusive<usize>> {
    let mut finder = RegionFinder {
        regions: Vec::new(),
    };
    finder.visit_file(file);
    finder.regions
}

struct RegionFinder {
    regions: Vec<RangeInclusive<usize>>,
}

impl RegionFinder {
    fn add(&mut self, span: proc_macro2::Span) {
        self.regions.push(span.start().line..=span.end().line);
    }
}

impl<'ast> Visit<'ast> for RegionFinder {
    fn visit_item(&mut self, item: &'ast Item) {
        if has_test_attribute(item_attributes(item)) {
            self.add(item.span());
        } else {
            visit::visit_item(self, item);
        }
    }

    fn visit_impl_item_fn(&mut self, method: &'ast ImplItemFn) {
        if has_test_attribute(&method.attrs) {
            self.add(method.span());
        } else {
            visit::visit_impl_item_fn(self, method);
        }
    }

    fn visit_trait_item_fn(&mut self, method: &'ast TraitItemFn) {
        if has_test_attribute(&method.attrs) {
            self.add(method.span());
        } else {
            visit::visit_trait_item_fn(self, method);
        }
    }
}

/// `syn` has no common accessor for the attributes of an item.
fn item_attributes(item: &Item) -> &[Attribute] {
    match item {
        Item::Const(item) => &item.attrs,
        Item::Enum(item) => &item.attrs,
        Item::Fn(item) => &item.attrs,
        Item::Impl(item) => &item.attrs,
        Item::Mod(item) => &item.attrs,
        Item::Static(item) => &item.attrs,
        Item::Struct(item) => &item.attrs,
        Item::Trait(item) => &item.attrs,
        _ => other_item_attributes(item),
    }
}

fn other_item_attributes(item: &Item) -> &[Attribute] {
    match item {
        Item::ExternCrate(item) => &item.attrs,
        Item::ForeignMod(item) => &item.attrs,
        Item::Macro(item) => &item.attrs,
        Item::Type(item) => &item.attrs,
        Item::Union(item) => &item.attrs,
        Item::Use(item) => &item.attrs,
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn regions(source: &str) -> Vec<(usize, usize)> {
        let file = syn::parse_file(source).unwrap();
        find_test_regions(&file)
            .into_iter()
            .map(|region| (*region.start(), *region.end()))
            .collect()
    }

    #[test]
    fn finds_an_inline_test_module_with_its_attribute() {
        let found = regions("fn a() {}\n#[cfg(test)]\nmod tests {\n    fn b() {}\n}\nfn c() {}\n");
        assert_eq!(found, [(2, 5)]);
    }

    #[test]
    fn finds_a_test_function_outside_a_test_module() {
        let found = regions("fn a() {}\n\n#[tokio::test]\nasync fn b() {\n    c();\n}\n");
        assert_eq!(found, [(3, 6)]);
    }

    #[test]
    fn finds_a_test_impl_and_a_test_only_method() {
        let source = "#[cfg(test)]\nimpl A {\n    fn x() {}\n}\nimpl B {\n    fn y() {}\n    #[cfg(test)]\n    fn z() {}\n}\n";
        assert_eq!(regions(source), [(1, 4), (7, 8)]);
    }

    #[test]
    fn finds_a_test_only_method_of_a_trait() {
        let source = "trait T {\n    fn a(&self) {}\n    #[test]\n    fn b() {}\n}\n";
        assert_eq!(regions(source), [(3, 4)]);
    }

    #[test]
    fn finds_other_test_only_items() {
        let source = "#[cfg(test)]\nuse std::fmt;\n#[cfg(test)]\nconst A: u32 = 1;\n#[cfg(test)]\nstruct S;\n";
        assert_eq!(regions(source), [(1, 2), (3, 4), (5, 6)]);
    }

    #[test]
    fn finds_a_test_module_inside_a_product_module() {
        let source = "mod outer {\n    fn a() {}\n    #[cfg(test)]\n    mod tests {\n        fn b() {}\n    }\n}\n";
        assert_eq!(regions(source), [(3, 6)]);
    }

    #[test]
    fn does_not_list_what_is_inside_a_test_module_again() {
        let source = "#[cfg(test)]\nmod tests {\n    #[test]\n    fn a() {}\n}\n";
        assert_eq!(regions(source), [(1, 5)]);
    }

    #[test]
    fn leaves_code_that_may_exist_outside_tests_out() {
        let source = "#[cfg(any(test, feature = \"testing\"))]\nmod helper {\n    fn a() {}\n}\n";
        assert!(regions(source).is_empty());
    }

    #[test]
    fn finds_test_only_statics_types_unions_and_extern_items() {
        let source = "#[cfg(test)]\nstatic S: u8 = 0;\n#[cfg(test)]\nextern crate alloc;\n#[cfg(test)]\nextern \"C\" {}\n#[cfg(test)]\ntype T = u8;\n#[cfg(test)]\nunion U {\n    a: u8,\n}\n";
        assert_eq!(regions(source), [(1, 2), (3, 4), (5, 6), (7, 8), (9, 12)]);
    }
}
