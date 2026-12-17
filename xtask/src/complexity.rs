//! Complexity of one function body.

use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};
use syn::{
    BinOp, Block, Expr, ExprBinary, ExprBreak, ExprClosure, ExprContinue, ExprForLoop, ExprIf,
    ExprLoop, ExprMatch, ExprWhile, Item, Local, Macro, Stmt, Token,
};

use crate::macro_scan::count_branches;

/// What one function body costs. A named function inside it is measured on its own.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Complexity {
    pub cyclomatic: u32,
    pub cognitive: u32,
    pub statements: u32,
    pub depth: u32,
    pub closures: u32,
}

pub fn measure_block(block: &Block) -> Complexity {
    let mut counter = Counter::default();
    counter.complexity.cyclomatic = 1;
    counter.visit_block(block);
    counter.complexity
}

#[derive(Default)]
struct Counter {
    complexity: Complexity,
    /// How deep the code being read sits in branches and closures.
    level: u32,
    /// Like `level`, but closures do not count: the depth of the branches alone.
    branch_depth: u32,
    closure_level: u32,
}

impl Counter {
    /// A branch that starts a new level: adds to both complexities, the cognitive one
    /// by the level it stands on.
    fn count_branch(&mut self) {
        self.complexity.cyclomatic += 1;
        self.complexity.cognitive += 1 + self.level;
    }

    /// Reads the body of a branch one level deeper.
    fn read_body(&mut self, read: impl FnOnce(&mut Self)) {
        self.level += 1;
        self.branch_depth += 1;
        self.complexity.depth = self.complexity.depth.max(self.branch_depth);
        read(self);
        self.branch_depth -= 1;
        self.level -= 1;
    }

    fn read_loop(&mut self, header: Option<&Expr>, body: &Block) {
        self.count_branch();
        if let Some(header) = header {
            self.visit_expr(header);
        }
        self.read_body(|counter| counter.visit_block(body));
    }

    /// `else if` costs a flat 1 and its body is as deep as the body of the first `if`.
    fn read_if(&mut self, node: &ExprIf, is_else_if: bool) {
        if is_else_if {
            self.complexity.cyclomatic += 1;
            self.complexity.cognitive += 1;
        } else {
            self.count_branch();
        }
        self.visit_expr(&node.cond);
        self.read_body(|counter| counter.visit_block(&node.then_branch));
        match node.else_branch.as_ref().map(|(_, branch)| &**branch) {
            Some(Expr::If(next)) => self.read_if(next, true),
            Some(other) => {
                self.complexity.cognitive += 1;
                self.read_body(|counter| counter.visit_expr(other));
            }
            None => {}
        }
    }

    /// Every operator adds to the cyclomatic count; a run of the same operator adds one
    /// to the cognitive count.
    fn read_logical(&mut self, node: &ExprBinary, parent: Option<&BinOp>) {
        self.complexity.cyclomatic += 1;
        if parent.is_none_or(|parent| !is_same_operator(parent, &node.op)) {
            self.complexity.cognitive += 1;
        }
        for operand in [&*node.left, &*node.right] {
            match operand {
                Expr::Binary(inner) if is_logical(&inner.op) => {
                    self.read_logical(inner, Some(&node.op));
                }
                other => self.visit_expr(other),
            }
        }
    }
}

fn is_logical(operator: &BinOp) -> bool {
    matches!(operator, BinOp::And(_) | BinOp::Or(_))
}

fn is_same_operator(first: &BinOp, second: &BinOp) -> bool {
    matches!(
        (first, second),
        (BinOp::And(_), BinOp::And(_)) | (BinOp::Or(_), BinOp::Or(_))
    )
}

impl<'ast> Visit<'ast> for Counter {
    fn visit_stmt(&mut self, statement: &'ast Stmt) {
        if !matches!(statement, Stmt::Item(_)) {
            self.complexity.statements += 1;
        }
        visit::visit_stmt(self, statement);
    }

    /// A named function, impl or module inside a body is measured on its own.
    fn visit_item(&mut self, _item: &'ast Item) {}

    fn visit_expr_if(&mut self, node: &'ast ExprIf) {
        self.read_if(node, false);
    }

    fn visit_expr_match(&mut self, node: &'ast ExprMatch) {
        self.complexity.cyclomatic +=
            u32::try_from(node.arms.len().saturating_sub(1)).unwrap_or(u32::MAX);
        self.complexity.cognitive += 1 + self.level;
        self.visit_expr(&node.expr);
        for arm in &node.arms {
            self.read_body(|counter| counter.visit_arm(arm));
        }
    }

    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        if arm.guard.is_some() {
            self.complexity.cyclomatic += 1;
        }
        visit::visit_arm(self, arm);
    }

    fn visit_expr_while(&mut self, node: &'ast ExprWhile) {
        self.read_loop(Some(&node.cond), &node.body);
    }

    fn visit_expr_for_loop(&mut self, node: &'ast ExprForLoop) {
        self.read_loop(Some(&node.expr), &node.body);
    }

    fn visit_expr_loop(&mut self, node: &'ast ExprLoop) {
        self.read_loop(None, &node.body);
    }

    fn visit_local(&mut self, node: &'ast Local) {
        let Some(init) = &node.init else {
            return;
        };
        self.visit_expr(&init.expr);
        if let Some((_, diverge)) = &init.diverge {
            self.count_branch();
            self.read_body(|counter| counter.visit_expr(diverge));
        }
    }

    fn visit_expr_break(&mut self, node: &'ast ExprBreak) {
        self.complexity.cognitive += u32::from(node.label.is_some());
        visit::visit_expr_break(self, node);
    }

    fn visit_expr_continue(&mut self, node: &'ast ExprContinue) {
        self.complexity.cognitive += u32::from(node.label.is_some());
        visit::visit_expr_continue(self, node);
    }

    fn visit_expr_binary(&mut self, node: &'ast ExprBinary) {
        if is_logical(&node.op) {
            self.read_logical(node, None);
        } else {
            visit::visit_expr_binary(self, node);
        }
    }

    fn visit_expr_closure(&mut self, node: &'ast ExprClosure) {
        self.closure_level += 1;
        self.level += 1;
        self.complexity.closures = self.complexity.closures.max(self.closure_level);
        visit::visit_expr_closure(self, node);
        self.level -= 1;
        self.closure_level -= 1;
    }

    fn visit_macro(&mut self, node: &'ast Macro) {
        let expressions = node.parse_body_with(Punctuated::<Expr, Token![,]>::parse_terminated);
        if let Ok(expressions) = expressions {
            for expression in &expressions {
                self.visit_expr(expression);
            }
            return;
        }
        let is_select = node
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "select");
        let branches = count_branches(node.tokens.clone(), is_select);
        self.complexity.cyclomatic += branches;
        self.complexity.cognitive += branches;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn measure(source: &str) -> Complexity {
        let block: syn::Block = syn::parse_str(&format!("{{ {source} }}"))
            .unwrap_or_else(|error| panic!("`{source}` does not parse: {error}"));
        measure_block(&block)
    }

    #[test]
    fn counts_cyclomatic_and_cognitive_complexity_as_agreed() {
        let rows: [(&str, u32, u32); 17] = [
            ("a()?; b()?; c()?;", 1, 0),
            ("if a {}", 2, 1),
            ("if a {} else if b {} else {}", 3, 3),
            ("if a { if b { if c {} } }", 4, 6),
            ("a && b && c", 3, 1),
            ("a && b || c", 3, 2),
            ("match x { 1 => {}, 2 => {}, _ => {} }", 3, 1),
            ("match x { 1 if g => {}, 2 => {}, _ => {} }", 4, 1),
            ("let Some(x) = y else { return };", 2, 1),
            ("'a: loop { loop { break 'a; } }", 3, 4),
            ("x.map(|v| if v { 1 } else { 2 })", 2, 3),
            ("assert!(a && b)", 2, 1),
            ("select! { _ = x => { if a {} } _ = y => {} }", 4, 3),
            ("fn inner() { if a { if b {} } }", 1, 0),
            ("loop {}", 2, 1),
            ("while let Some(x) = it.next() {}", 2, 1),
            ("if a {} else {}", 2, 2),
        ];
        let mut mismatches = Vec::new();
        for (source, cyclomatic, cognitive) in rows {
            let measured = measure(source);
            if (measured.cyclomatic, measured.cognitive) != (cyclomatic, cognitive) {
                mismatches.push(format!(
                    "`{source}`: expected ({cyclomatic}, {cognitive}), measured ({}, {})",
                    measured.cyclomatic, measured.cognitive
                ));
            }
        }
        assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
    }

    #[test]
    fn counts_nesting_depth_of_control_flow() {
        assert_eq!(measure("if a { if b { if c {} } }").depth, 3);
        assert_eq!(measure("if a {} else if b {} else {}").depth, 1);
        assert_eq!(measure("for x in y { while z {} }").depth, 2);
        assert_eq!(measure("a()?; b();").depth, 0);
    }

    #[test]
    fn does_not_count_a_closure_as_a_level_of_depth() {
        assert_eq!(measure("x.map(|a| y.map(|b| if b {}))").depth, 1);
        assert_eq!(measure("x.map(|a| if a { if b {} })").depth, 2);
        assert_eq!(measure("if a { x.map(|v| if v {}) }").depth, 2);
    }

    #[test]
    fn counts_the_deepest_nesting_of_closures_not_their_number() {
        assert_eq!(measure("x.map(|v| v)").closures, 1);
        assert_eq!(measure("x.map(|a| y.map(|b| z.map(|c| c)))").closures, 3);
        assert_eq!(
            measure("x.map(|a| a); y.map(|b| b); z.map(|c| c);").closures,
            1
        );
        assert_eq!(measure("a()").closures, 0);
    }

    #[test]
    fn a_closure_raises_the_cognitive_nesting_level() {
        assert_eq!(measure("x.map(|a| y.map(|b| if b {}))").cognitive, 3);
        assert_eq!(measure("if a { x.map(|v| if v {}) }").cognitive, 1 + 3);
    }

    #[test]
    fn an_else_if_chain_does_not_nest_its_branches() {
        let measured = measure("if a {} else if b { if c {} }");
        assert_eq!(measured.cyclomatic, 4);
        assert_eq!(measured.cognitive, 1 + 1 + 2);
        assert_eq!(measured.depth, 2);
    }

    #[test]
    fn counts_a_labelled_continue_but_not_a_plain_one() {
        assert_eq!(
            measure("'a: for x in y { for z in w { continue 'a; } }").cognitive,
            1 + 2 + 1
        );
        assert_eq!(measure("for x in y { continue; }").cognitive, 1);
    }

    #[test]
    fn counts_each_run_of_the_same_logical_operator_once() {
        assert_eq!(measure("a && foo(b && c)").cognitive, 2);
        assert_eq!(measure("a || b || c || d").cognitive, 1);
        assert_eq!(measure("if a && b || c {}").cognitive, 1 + 2);
    }

    #[test]
    fn counts_statements_in_nested_blocks_and_closures() {
        assert_eq!(measure("let a = 1; let b = 2; if a { b; }").statements, 4);
        assert_eq!(measure("x.map(|v| { a; b });").statements, 3);
        assert_eq!(measure("fn inner() { a; b; c; }").statements, 0);
        assert_eq!(measure("").statements, 0);
    }

    #[test]
    fn counts_async_blocks_in_the_function_around_them() {
        let measured = measure("spawn(async move { if a { b().await; } });");
        assert_eq!(measured.cyclomatic, 2);
        assert_eq!(measured.cognitive, 1);
    }

    #[test]
    fn counts_a_macro_with_comma_separated_expressions_as_normal_code() {
        assert_eq!(
            measure("println!(\"{}\", if a { 1 } else { 2 })").cyclomatic,
            2
        );
        assert_eq!(measure("vec![a && b, c || d]").cyclomatic, 3);
        assert_eq!(measure("println!()").cyclomatic, 1);
    }

    #[test]
    fn scans_other_macros_for_branches_and_logical_operators() {
        assert_eq!(measure("matches!(x, Some(y) if y > 1 && z)").cyclomatic, 3);
        assert_eq!(measure("matches!(x, Some(y) if y > 1 && z)").cognitive, 2);
        assert_eq!(measure("vec![0; if a { 1 } else { 2 }]").cyclomatic, 2);
    }

    #[test]
    fn does_not_count_closures_and_references_in_macros_as_operators() {
        assert_eq!(measure("m!(x; || run(), &&y)").cyclomatic, 1);
        assert_eq!(measure("m!(x; a || b)").cyclomatic, 2);
    }

    #[test]
    fn counts_only_the_arrows_directly_inside_select() {
        let measured = measure("select! { _ = x => { match a { 1 => {} _ => {} } } _ = y => {} }");
        assert_eq!(measured.cyclomatic, 1 + 2 + 1);
        assert_eq!(measured.cognitive, 2 + 1);
        let other = measure("other! { _ = x => {} }");
        assert_eq!(other.cyclomatic, 1);
    }
}
