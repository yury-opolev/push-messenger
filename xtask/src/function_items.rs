//! Finds the functions of a file, with the name that the list of old problems uses.

use proc_macro2::Span;
use syn::ext::IdentExt;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{
    Attribute, Block, FnArg, ImplItemFn, ItemFn, ItemImpl, ItemMod, ItemTrait, Path, Signature,
    TraitItemFn, Type,
};

use crate::test_attributes::has_test_attribute;

/// One function with a body.
pub struct FunctionItem<'ast> {
    /// The name with its type, such as `Bridge::run` or `<AwsKeys as KeyProvider>::wrap`.
    pub name: String,
    /// The line of the name.
    pub line: usize,
    pub first_line: usize,
    pub last_line: usize,
    /// Without `self`.
    pub parameters: usize,
    pub block: &'ast Block,
    pub is_test: bool,
}

/// Every function with a body, also the ones inside other functions and inline modules.
/// Functions in the bodies of macros are not seen.
pub fn find_functions(file: &syn::File, is_test_file: bool) -> Vec<FunctionItem<'_>> {
    let mut finder = FunctionFinder {
        owner: None,
        in_test: is_test_file,
        functions: Vec::new(),
    };
    finder.visit_file(file);
    finder.functions
}

struct FunctionFinder<'ast> {
    /// The type of the `impl` (or the trait) whose methods are being read.
    owner: Option<String>,
    in_test: bool,
    functions: Vec<FunctionItem<'ast>>,
}

impl<'ast> FunctionFinder<'ast> {
    fn record(
        &mut self,
        signature: &Signature,
        block: &'ast Block,
        attributes: &[Attribute],
        span: Span,
    ) {
        let is_test = self.in_test || has_test_attribute(attributes);
        let name = signature.ident.unraw().to_string();
        let name = match &self.owner {
            Some(owner) => format!("{owner}::{name}"),
            None => name,
        };
        let parameters = signature
            .inputs
            .iter()
            .filter(|input| matches!(input, FnArg::Typed(_)))
            .count();
        self.functions.push(FunctionItem {
            name,
            line: signature.ident.span().start().line,
            first_line: span.start().line,
            last_line: span.end().line,
            parameters,
            block,
            is_test,
        });
        // A function inside this one stands alone: it has no owner.
        let outer = (self.owner.take(), self.in_test);
        self.in_test = is_test;
        self.visit_block(block);
        (self.owner, self.in_test) = outer;
    }

    /// Reads what is inside an `impl` or a trait, with `owner` as the type of its methods.
    fn read_owner(&mut self, owner: String, is_test: bool, read: impl FnOnce(&mut Self)) {
        let outer = (self.owner.replace(owner), self.in_test);
        self.in_test |= is_test;
        read(self);
        (self.owner, self.in_test) = outer;
    }
}

impl<'ast> Visit<'ast> for FunctionFinder<'ast> {
    fn visit_item_fn(&mut self, item: &'ast ItemFn) {
        self.record(&item.sig, &item.block, &item.attrs, item.span());
    }

    fn visit_impl_item_fn(&mut self, method: &'ast ImplItemFn) {
        self.record(&method.sig, &method.block, &method.attrs, method.span());
    }

    fn visit_trait_item_fn(&mut self, method: &'ast TraitItemFn) {
        if let Some(block) = &method.default {
            self.record(&method.sig, block, &method.attrs, method.span());
        }
    }

    fn visit_item_impl(&mut self, item: &'ast ItemImpl) {
        let is_test = has_test_attribute(&item.attrs);
        self.read_owner(impl_owner(item), is_test, |finder| {
            visit::visit_item_impl(finder, item);
        });
    }

    fn visit_item_trait(&mut self, item: &'ast ItemTrait) {
        let is_test = has_test_attribute(&item.attrs);
        self.read_owner(item.ident.unraw().to_string(), is_test, |finder| {
            visit::visit_item_trait(finder, item);
        });
    }

    fn visit_item_mod(&mut self, item: &'ast ItemMod) {
        let outer = self.in_test;
        self.in_test |= has_test_attribute(&item.attrs);
        visit::visit_item_mod(self, item);
        self.in_test = outer;
    }
}

/// `Type` for an inherent `impl`, `<Type as Trait>` for a trait `impl`. Generic arguments
/// are left out, so moving code or changing its generics keeps the name.
fn impl_owner(item: &ItemImpl) -> String {
    let type_name = type_name(&item.self_ty);
    match &item.trait_ {
        Some((_, path, _)) => format!("<{type_name} as {}>", last_segment(path)),
        None => type_name,
    }
}

fn type_name(item_type: &Type) -> String {
    match item_type {
        Type::Path(path) => last_segment(&path.path),
        Type::Reference(reference) => {
            let mutable = if reference.mutability.is_some() {
                "mut "
            } else {
                ""
            };
            format!("&{mutable}{}", type_name(&reference.elem))
        }
        _ => "_".to_string(),
    }
}

fn last_segment(path: &Path) -> String {
    path.segments
        .last()
        .map_or_else(String::new, |segment| segment.ident.unraw().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(source: &str) -> Vec<(String, usize, usize, bool)> {
        let file = syn::parse_file(source).unwrap();
        find_functions(&file, false)
            .into_iter()
            .map(|function| {
                (
                    function.name,
                    function.line,
                    function.parameters,
                    function.is_test,
                )
            })
            .collect()
    }

    fn names(source: &str) -> Vec<String> {
        find(source)
            .into_iter()
            .map(|function| function.0)
            .collect()
    }

    #[test]
    fn names_a_free_function_by_itself() {
        assert_eq!(names("fn parse() {}"), ["parse"]);
    }

    #[test]
    fn names_a_method_with_its_type_and_without_generic_arguments() {
        assert_eq!(
            names("impl<T: Clone> Bridge<T> { fn run<U>(&self, x: U) {} }"),
            ["Bridge::run"]
        );
    }

    #[test]
    fn names_a_method_of_a_trait_implementation_with_both_names() {
        assert_eq!(
            names("impl<T> KeyProvider<T> for AwsKeys { fn wrap(&self) {} }"),
            ["<AwsKeys as KeyProvider>::wrap"]
        );
    }

    #[test]
    fn names_the_default_method_of_a_trait_and_skips_a_method_without_a_body() {
        assert_eq!(
            names("trait KeyProvider { fn wrap(&self) {} fn unwrap(&self); }"),
            ["KeyProvider::wrap"]
        );
    }

    #[test]
    fn names_a_method_in_an_inline_module_without_the_module() {
        assert_eq!(
            names("mod inner { mod deeper { impl Bridge { fn run() {} } } fn free() {} }"),
            ["Bridge::run", "free"]
        );
    }

    #[test]
    fn names_a_type_by_its_last_segment() {
        assert_eq!(
            names("impl crate::a::Bridge { fn run() {} }"),
            ["Bridge::run"]
        );
        assert_eq!(
            names("impl std::fmt::Display for &Bridge { fn fmt(&self) {} }"),
            ["<&Bridge as Display>::fmt"]
        );
    }

    #[test]
    fn names_a_function_inside_a_function_by_itself() {
        let found = names("impl A { fn outer() { fn inner() {} } }");
        assert_eq!(found, ["A::outer", "inner"]);
    }

    #[test]
    fn counts_parameters_without_self() {
        let found = find(
            "impl A { fn a(&self, x: u32, y: u32) {} fn b(self: Box<Self>) {} fn c(x: u32) {} }",
        );
        let counts: Vec<usize> = found.iter().map(|function| function.2).collect();
        assert_eq!(counts, [2, 0, 1]);
    }

    #[test]
    fn reports_the_line_of_the_name_and_the_lines_of_the_function() {
        let file = syn::parse_file("\n#[inline]\nfn a() {\n    b();\n}\n").unwrap();
        let function = &find_functions(&file, false)[0];
        assert_eq!(
            (function.line, function.first_line, function.last_line),
            (3, 2, 5)
        );
    }

    #[test]
    fn marks_test_functions_and_everything_in_a_test_module_or_impl() {
        let source = "fn product() {}\n#[test] fn marked() {}\n#[cfg(test)] mod tests { fn helper() { fn nested() {} } }\n#[cfg(test)] impl A { fn b() {} }\nimpl C { #[cfg(test)] fn d() {} fn e() {} }\n";
        let found: Vec<(String, bool)> = find(source).into_iter().map(|f| (f.0, f.3)).collect();
        assert_eq!(
            found,
            [
                ("product".to_string(), false),
                ("marked".to_string(), true),
                ("helper".to_string(), true),
                ("nested".to_string(), true),
                ("A::b".to_string(), true),
                ("C::d".to_string(), true),
                ("C::e".to_string(), false),
            ]
        );
    }

    #[test]
    fn marks_every_function_of_a_test_file() {
        let file = syn::parse_file("fn a() {}").unwrap();
        assert!(find_functions(&file, true)[0].is_test);
    }

    #[test]
    fn finds_nothing_in_a_macro() {
        assert!(names("macro_rules! m { () => { fn a() {} } } m!();").is_empty());
    }
}
