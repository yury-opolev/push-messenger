//! Whether a file has code that tests can run.

use std::collections::BTreeSet;

use syn::visit::{self, Visit};
use syn::{ImplItemFn, ItemFn, Signature, TraitItemFn};

/// True when the file has a function with a body in product code: a function whose first
/// line is in `product_lines`. A file of types and `mod` lines has none.
pub fn has_function_body(syntax: &syn::File, product_lines: &BTreeSet<usize>) -> bool {
    let mut finder = BodyFinder {
        product_lines,
        is_found: false,
    };
    finder.visit_file(syntax);
    finder.is_found
}

struct BodyFinder<'lines> {
    product_lines: &'lines BTreeSet<usize>,
    is_found: bool,
}

impl BodyFinder<'_> {
    fn note(&mut self, function: &Signature) {
        let line = function.fn_token.span.start().line;
        self.is_found |= self.product_lines.contains(&line);
    }
}

impl<'ast> Visit<'ast> for BodyFinder<'_> {
    fn visit_item_fn(&mut self, function: &'ast ItemFn) {
        self.note(&function.sig);
        visit::visit_item_fn(self, function);
    }

    fn visit_impl_item_fn(&mut self, function: &'ast ImplItemFn) {
        self.note(&function.sig);
        visit::visit_impl_item_fn(self, function);
    }

    fn visit_trait_item_fn(&mut self, function: &'ast TraitItemFn) {
        if function.default.is_some() {
            self.note(&function.sig);
        }
        visit::visit_trait_item_fn(self, function);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code_lines::read_code_lines;
    use crate::test_coverage::parse;

    fn has_body(source: &str) -> bool {
        let file = parse("crates/a/src/lib.rs", source);
        let lines = read_code_lines(&file).unwrap().product;
        has_function_body(&file.syntax, &lines)
    }

    #[test]
    fn finds_a_free_function_and_a_method() {
        assert!(has_body("fn run() {}\n"));
        assert!(has_body("struct S;\nimpl S {\n    fn run(&self) {}\n}\n"));
    }

    #[test]
    fn finds_a_function_inside_a_module_and_a_default_method() {
        assert!(has_body("mod inner {\n    pub fn run() {}\n}\n"));
        assert!(has_body("trait T {\n    fn run(&self) {}\n}\n"));
    }

    #[test]
    fn finds_nothing_in_types_modules_and_declarations() {
        assert!(!has_body(
            "pub struct A;\npub enum B { C }\nmod b;\nuse std::fmt;\n"
        ));
        assert!(!has_body("trait T {\n    fn run(&self);\n}\n"));
        assert!(!has_body("const LIMIT: u32 = 3;\n"));
    }

    #[test]
    fn does_not_count_a_function_in_test_code() {
        let source = "struct S;\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn run() {}\n}\n";
        assert!(!has_body(source));
        assert!(!has_body("struct S;\n#[test]\nfn run() {}\n"));
    }
}
