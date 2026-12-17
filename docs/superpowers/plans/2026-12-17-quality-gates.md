# Quality Gates Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** One command, `cargo xtask check`, that fails when new code is too complex, too long, copied, untested or badly formatted, or when a document is hard to read. Old problems stay on a list that can only shrink.

**Architecture:** A small workspace crate, `xtask`, holds every limit and measures the Rust code with `syn`, the duplicates, the documents and the coverage report. It compares what it finds with two text files of known old problems. The same command runs on a developer's machine and in CI. A second CI job runs the checker of the *base* branch on the pull request, so a pull request cannot loosen its own rules.

**Tech Stack:** Rust (`syn` 2 with `full` and `visit`, `proc-macro2` with `span-locations`, `pulldown-cmark`, `regex`, `anyhow`; all but the `span-locations` feature are already in `Cargo.lock`), `cargo fmt`, `cargo clippy`, `cargo-llvm-cov` 0.9.4 with the `llvm-tools` component. No Node or Python.

## Global Constraints

- Limits, exact values. Lines never count blanks or comments (doc comments are comments):

  | Measure (`Measure::name`) | Product code | Test code |
  |---|---|---|
  | `cyclomatic` per function | 10 | 10 |
  | `cognitive` per function | 10 | 10 |
  | `function-lines` | 60 | none |
  | `statements` per function | 40 | none |
  | `parameters` per function (`self` not counted) | 5 | 5 |
  | `depth` (nesting) | 3 | 3 |
  | `closures` (nested) | 3 | 5 |
  | `file-lines` | 500 | 1000 |
  | `duplicates`, whole repository | 3 % | not counted |
  | `coverage`, lines per file | 90 % | not counted |
  | Changed lines covered, whole change | 90 % | not counted |
  | `coverage` allowance: a file, a listed file and `total` may fall short by | 5 % of its lines, at most 10 lines | not counted |
  | `doc-sentence`: words in one sentence | 30 | |
  | `doc-average`: average words per sentence | 18 | |
  | `doc-word`: banned words | 0 | |
  | `silenced`: attributes that switch a rule off | 0 | 0 |

- The owner's branch limit (85 %) is **not measured**: stable Rust cannot do it (see "Why these tools"). "One class per file" does not apply to Rust.
- Counting rules. Cyclomatic starts at 1 and adds 1 for `if`, `while`, `for`, `loop`, `let … else`, a match guard, each `&&` and `||`, and each match arm after the first. `?` adds nothing. Cognitive adds 1 plus the nesting level for `if`, `match`, loops and `let … else`; a flat 1 for `else`, `else if`, a labelled `break` or `continue`, and each run of the same `&&`/`||`. A closure raises the cognitive nesting level. Closures and `async` blocks count in the function around them; a named inner function counts on its own.
- Macro calls: when the content parses as expressions separated by commas, it counts as normal code. Otherwise (for example `tokio::select!`) each `if`, `match`, `while`, `for`, `loop`, `&&`, `||`, and each `=>` directly inside `select!`, adds a flat 1 to both complexities.
- Test code is: `#[cfg(test)]` modules, functions and impls, also when the module is in its own file; `#[test]` and `#[tokio::test]` functions; files under `tests/`, `examples/` or `fuzz/`; the crates `push-testkit`, `push-voice-adapter-testkit`, `push-smoke` and `push-load`. `cfg(any(test, …))` is product code. A file is test code only when no product module reaches it: if `mod x;` outside test code names it too, it is product code. Inline test code has its own line count (limit 1000) and never counts in the product lines of its file.
- Covered code: every tracked `.rs` file gets all limits. Tracked `.js`, `.mjs`, `.ts`, `.ps1`, `.py`, `.sh`, `.c` and `.h` files get `file-lines` only. Left out: `crates/push-sdk/vendor/`, the generated `bindings/c/include/push_sdk.h` and `docs/superpowers/` (working papers). YAML, SQL, HTML and CSS are not checked.
- Coverage leaves out `apps/push-agent-tray` (own workspace, no Rust tests), `fuzz/`, `build.rs` files and test code.
- Coverage allowance: a file fails only when it is short of what it needs (90 %, or its floor) by more than `min(5 % of its lines, 10 lines)`. The same holds for `total`. The numbers live in `limits.rs` and on the quality page. An entry that is out of date (92 % or more) is a note, not a failure. The changed-lines check and the growth check on floors stay strict, so coverage can slip by one allowance once and never step by step.
- A changed file is skipped by the changed-lines check, with a note that names it, when it is missing from the coverage report and has floor 0 in the list of the base commit (the Node tests of `bindings/node` and the files for Windows or macOS only). A new file of this kind needs the owner's approval. While the base has no coverage list, the list in the folder is used.
- `.github/copilot/` is not ours: never touch or commit it. File lists come from `git ls-files`, so untracked files do not count.
- New code in `xtask` meets every limit itself. Test first: see each test fail before the code exists.
- Repository rules: edition 2024, Rust 1.91.1 must build the workspace, LF line endings, actions pinned by full commit SHA. Same result on Windows and Linux; keys and messages use `/`.
- This repository is public. Name no private repository, server, tenant or account in code, documents or commits.

## Why these tools

Measured on 2026-12-17 on this repository: 548 tracked `.rs` files, 352 of them product files, 91,195 product lines, 118,329 test lines.

| Candidate | What was measured | Verdict |
|---|---|---|
| lizard 1.26.1 | Counts `?`: 315 functions over 10 (a `syn` count gives 319 with `?`, 175 without). Cannot tell inline tests apart. Skipped a test function in our sample. | No: wrong numbers, needs Python, no baseline. |
| clippy thresholds | 40 s for four crates with a cold cache. Cognitive complexity uses its own formula. No limit for statements or file length. Sees only code for the current system, so not the 122 `cfg(windows)`-style places on Linux. | No: the only baseline is an attribute in the code, which is exactly what may not silence a rule. Clippy stays for its normal lints. |
| rust-code-analysis 0.0.25 | 3.3 s. Counts `?` (525 functions over 10, with tests), lists closures as functions, sees nothing in `select!`. Wrote 527 files into the source tree in our run. | No: wrong numbers, another tool to install. |
| Own checker with `syn` | About 2 s in a release build without duplicates, about 4 s with them. The prototype was under 150 lines. Follows `mod x;` to find test files. | **Yes.** `cargo` is all a contributor needs, and we set the rules. |
| jscpd 5.4.3 | 8 s with download, 2.70 %, inline tests included. | No: needs Node, cannot leave inline tests out. |
| Own duplicate count on the same tokens | 50 equal tokens over at least 5 lines: 1,984 lines, **2.2 %**. | **Yes.** About 50 lines of code, no baseline needed. |
| cargo-llvm-cov 0.9.4 | Works on stable 1.99 for lines. `--branch` failed on stable (needs nightly). `push-domain`: 26 s instead of 15 s from an empty cache. The C program test of `bindings/c` also ran under it. | **Yes,** lines only. Regions are not branches, so they are no stand-in. |

With the rules above, 710 entries in functions are over a limit today. Product code: cyclomatic 189, cognitive 177, lines 137, parameters 34, statements 31, depth 22, closures 0. Test code: cognitive 55, cyclomatic 43, parameters 14, depth 8. Files: 53 product files over 500 lines, 18 over 1000 test lines, 3 other files. Documents: 22 of 24 have a problem, with 724 long sentences. Expect small differences from the prototype.

CI today: the `rust` job takes about 14.5 minutes and is the longest job. Its test step takes 12.5 minutes: 3 to compile and 9.5 to run. Coverage replaces that step, so the tests do not run twice. `cargo llvm-cov` skips documentation tests, so those keep their own short step.

## Review Focus

- **A rule that looks active but is not:** a file that does not parse, a missing report, a wrong root folder or an empty file list must be an error, never "no problems". (Tasks 1, 2, 4)
- **Test or product confusion:** `#[cfg(test)] mod x;` in another file, `#[path]`, `cfg(any(test, …))`. A mistake here hides product code from every limit. (Task 1)
- **Noise in the old list:** adding lines above a function, moving it to another file of the crate, or renaming a file must not change any entry. (Task 2)
- **Loosening unnoticed:** a pull request that raises a number in `limits.rs`, adds an entry, lowers a coverage floor or weakens the checker must turn red. (Tasks 2, 5)
- **Coverage that jumps:** tests with timing differ by a few lines per run, and Windows differs from Linux. The check may not fail at random: the allowance absorbs the jitter, and the growth check on floors stays strict. (Task 4)

## The list of old problems

- `quality/baseline.txt`: one problem per line, sorted: `measure<TAB>key<TAB>value[,value…]`. `quality/coverage-baseline.txt` has the same form with whole percents.
- Test code has its own entries: the key of a function or file in test code ends with ` (tests)`, for example `crates/push-bridge Bridge::run (tests)`, so that a big value in a test cannot hide growth in product code. Every function measure and `file-lines` follow this rule.
- Key of a function: crate folder, a space, then its name with the type: `crates/push-bridge Bridge::run`, `crates/push-blob <AwsKeys as KeyProvider>::wrap`, `crates/push-bridge parse`. No file, module, line or generic arguments, so moving code within a crate changes nothing. Functions with the same key share one entry with several values, largest first. Today 12 of 698 keys are shared.
- Key of a file or document: its path. Key of a silenced rule: crate folder, the rule, then `(product, item)`, `(test, file)` and so on: product or test code, and a whole file (`#![...]`, a settings file) or one item. Example: `crates/push-sdk allow(dead_code) (product, item)`; its value is how often it occurs, and the place lists every occurrence.
- A finding is allowed when its key is listed and the values, sorted from large to small, are each at most the listed value in the same place.
- An entry fails the check when nothing over the limit matches it any more. The message names the command that removes it. A number that went down but is still over the limit does not fail.
- Compared with the base commit, an entry may not appear and a number may not go up (for coverage: not go down). A file that git sees as renamed takes its entries along: git's renames since the base commit, also staged ones, are applied to both lists before judging, shrinking and raising, and `cargo xtask baseline` writes the new path.
- Every message from the list names the limit. A document message says that the value counts sentences, asks for shorter sentences and names `cargo xtask docs <path>`.

---

### Task 1: Measure Rust code (model: standard)

**Files:**
- Create: `xtask/Cargo.toml` (`publish = false`, `[lints] workspace = true`), `xtask/src/main.rs`, `lib.rs`, `limits.rs`, `sources.rs`, `code_lines.rs`, `functions.rs`, `complexity.rs`
- Create: `.cargo/config.toml` (only `[alias] xtask = "run --release --quiet --locked --package xtask --"`)
- Modify: `Cargo.toml` (member `xtask`, workspace dependencies), `Cargo.lock`
- Test: `#[cfg(test)]` modules in each file

**Interfaces (used by later tasks):**
- `limits.rs`: `enum Measure { Cyclomatic, Cognitive, FunctionLines, Statements, Parameters, Depth, Closures, FileLines, Duplicates, DocSentence, DocAverage, DocWord, Silenced, Coverage }` with `const ALL`, `fn name(self) -> &'static str`, `fn limit(self, scope: Scope) -> Option<u32>`; `enum Scope { Product, Test }`; `const CHANGED_LINES_PERCENT: u32 = 90`
- `limits.rs`: `struct Finding { measure: Measure, key: String, place: String, value: u32 }`; `place` is `path:line`, for messages only
- `sources.rs`: `struct RustFile { path: String, text: String, syntax: syn::File, is_test: bool }`, `fn read_rust_files(root: &Path) -> anyhow::Result<Vec<RustFile>>`, `fn crate_folder(path: &str) -> &str`
- `code_lines.rs`: `struct CodeLines { product: BTreeSet<usize>, test: BTreeSet<usize> }`, `fn read_code_lines(file: &RustFile) -> anyhow::Result<CodeLines>`
- `functions.rs`: `fn find_code_problems(files: &[RustFile]) -> anyhow::Result<Vec<Finding>>` (only values over a limit, also `file-lines`)
- `complexity.rs`: `struct Complexity { cyclomatic, cognitive, statements, depth, closures: u32 }`, `fn measure_block(block: &syn::Block) -> Complexity`

- [ ] **Step 1: Add the empty crate** with a `main` that prints its usage and exits 2. `cargo xtask` runs.
- [ ] **Step 2: Write failing tests for the limits:** `has_the_agreed_values` compares every `Measure` and `Scope` with the table above, written out in the test.
- [ ] **Step 3: Write failing tests for `measure_block`,** one row each (source → cyclomatic, cognitive):
  - `a()?; b()?; c()?;` → 1, 0; `if a {}` → 2, 1; `if a {} else if b {} else {}` → 3, 3
  - `if a { if b { if c {} } }` → 4, 6, depth 3; `a && b && c` → 3, 1; `a && b || c` → 3, 2
  - `match x { 1 => {}, 2 => {}, _ => {} }` → 3, 1; the same with a guard on one arm → 4, 1
  - `let Some(x) = y else { return };` → 2, 1; `'a: loop { loop { break 'a; } }` → 3, 4
  - `x.map(|v| if v { 1 } else { 2 })` → 2, 3, closures 1; three closures inside each other → closures 3
  - `assert!(a && b)` → 2, 1; `select! { _ = x => { if a {} } _ = y => {} }` → 4, 3
  - a named function inside → not counted in the outer function
- [ ] **Step 4: Write failing tests for lines and test code:** blank lines, `//`, `/* */`, `///` and `//!` do not count; a string over three lines counts as three; CRLF gives the same result; an inline `#[cfg(test)] mod tests` is in `test` only; `#[cfg(test)] mod helper;` makes `helper.rs`, `helper/mod.rs` and their children test files, also with `#[path = "x.rs"]`; `#[cfg(any(test, feature = "testing"))]` stays product code.
- [ ] **Step 5: Write failing tests for `find_code_problems`:** one generated function per measure, exactly at the limit (no finding) and one over it (one finding with the right value); a 100-line test function gives none; `&self` is not a parameter; keys for a free function, a method with generics, a trait method and a method in an inline module match "The list of old problems". A file with broken syntax is an error that names the file. An empty file list is an error.
- [ ] **Step 6: Run `cargo test -p xtask`.** Expected: the new tests FAIL.
- [ ] **Step 7: Implement.** Use `proc_macro2` token positions for lines: a doc comment is a token whose source starts with `/`. Add the command `measure`, which prints findings as `place  key  measure value (limit n)`.
- [ ] **Step 8: Run** `cargo test -p xtask` (PASS) and `cargo xtask measure`. Expected: within 5 % of the counts in "Why these tools"; explain any larger gap. It prints nothing for `xtask` itself. Run `cargo +1.91.1 build -p xtask --locked` if that toolchain is installed; otherwise CI's `msrv` job proves it.
- [ ] **Step 9: Commit** `feat(xtask): measure complexity and size of Rust code`.

### Task 2: Old problems, silenced rules, duplicates and growth (model: standard)

**Files:**
- Create: `xtask/src/baseline.rs`, `silenced.rs`, `duplicates.rs`, `other_files.rs`, `growth.rs`, `static_checks.rs`, `quality/baseline.txt`
- Modify: `xtask/src/main.rs`, `xtask/src/lib.rs`

**Interfaces:**
- `baseline.rs`: `struct Baseline(BTreeMap<(String, String), Vec<u32>>)` with `parse(&str) -> anyhow::Result<Self>`, `to_text(&self) -> String`, `judge(&self, findings: &[Finding]) -> Vec<String>` (problems as text), `shrink(&self, findings: &[Finding]) -> Baseline`
- `growth.rs`: `fn find_growth(base: &Baseline, head: &Baseline, renames: &BTreeMap<String, String>) -> Vec<String>`, `fn read_base(root: &Path, commit: &str, file: &str) -> anyhow::Result<Option<Baseline>>` (`git show`; `None` only when the commit exists and the file does not)
- `silenced.rs`: `fn find_silenced(files: &[RustFile], root: &Path) -> anyhow::Result<Vec<Finding>>`
- `duplicates.rs`: `fn duplicate_percent(files: &[RustFile]) -> anyhow::Result<f64>`
- `other_files.rs`: `fn find_long_files(root: &Path) -> anyhow::Result<Vec<Finding>>`
- `static_checks.rs`: `fn run_static(root: &Path, base: Option<&str>) -> anyhow::Result<Vec<String>>`
- Commands: `static [--root <folder>] [--base <commit>]`, `baseline` (only lowers numbers and removes entries), `baseline --create` (refuses when the file exists). Without `--base`, the base is `git merge-base origin/main HEAD`; when that fails, the command fails and says how to fetch `main`.

- [ ] **Step 1: Write failing tests for `judge`:** listed 12, found 12 or 11 → nothing; found 13 → problem with both numbers; not listed → problem; listed but nothing found → problem that says `run "cargo xtask baseline"`; listed `20,12`: found 12 and 20 → nothing, found 21 and 5 → problem, found 13 and 13 → problem. Unsorted, doubled or malformed lines → `parse` error with the line number. The text round-trips.
- [ ] **Step 2: Write failing tests for noise:** measure a source, then add lines above the function, reorder functions, move one to another file of the crate, change its generics. `judge` gives nothing each time.
- [ ] **Step 3: Write failing tests for `find_growth`:** a new key, a higher number and an extra value are each reported; a lower number and a removed entry are not; coverage works the other way round; a key with a renamed path is not reported when the number stays the same. Use a temporary git repository for `read_base`; clear all `GIT_*` variables for it, because a hook sets them.
- [ ] **Step 4: Write failing tests for `find_silenced`:** `#[allow(x)]`, `#![allow(x)]`, `#[expect(x)]`, `#[cfg_attr(any, allow(x))]`, the same inside a macro body, `#[rustfmt::skip]`, `#[coverage(off)]`, `cfg(coverage)`, `cfg(not(coverage))`, `#[ignore]`; `rustfmt_skip`, `cfg(clippy)` and `cfg(not(clippy))`; `"allow"` in a `[lints…]` or `[workspace.lints…]` part of a `Cargo.toml`; a `clippy.toml`, a `rustfmt.toml` or `.rustfmt.toml`; `rustflags` and any alias except `xtask` in `.cargo/config.toml`; a package without `[lints] workspace = true` and a workspace without `[workspace.lints]`. Not found: the same words in strings and comments.
- [ ] **Step 5: Write failing tests for duplicates:** 50 equal tokens over 5 lines → both places count; 49 tokens or 4 lines → 0; a repeat that overlaps itself → 0; copies in test code → 0; comments and layout make no difference. And for other files: 501 lines in a `.js` file → a finding; blank lines and full comment lines do not count; `/tests/`, `/test/` and file names starting with `test-` use the test limit; vendored and generated files are skipped.
- [ ] **Step 6: Run `cargo test -p xtask`.** Expected: FAIL. **Implement.** Expected: PASS.
- [ ] **Step 7: Create the list:** `cargo xtask baseline --create`, then `cargo xtask static`. Expected: exit 0, duplicates about 2.2 %, under 10 seconds once built.
- [ ] **Step 8: Try it by hand:** add a `#[allow(dead_code)]`, a seventh parameter, and a changed number in `quality/baseline.txt`, one at a time. Each fails with a clear message. Undo each.
- [ ] **Step 9: Commit** `feat(xtask): keep a shrinking list of old problems`.

### Task 3: Plain language in documents (model: cheap)

**Files:**
- Create: `xtask/src/sentences.rs`, `xtask/src/documents.rs`
- Modify: `xtask/src/static_checks.rs`, `quality/baseline.txt`

**Interfaces:**
- `struct Sentence { text: String, line: usize, words: usize }`, `fn read_sentences(markdown: &str) -> Vec<Sentence>`
- `fn find_document_problems(root: &Path) -> anyhow::Result<Vec<Finding>>`: per path the **number** of sentences over 30 words (`doc-sentence`), the number of banned words (`doc-word`) and the average rounded up (`doc-average`); `fn explain(markdown: &str) -> Vec<String>` gives `line message` for each problem
- Command `docs [<path>…]`: prints every problem of the given documents, also the old ones, so that a writer can fix them

- [ ] **Step 1: Write failing tests for `read_sentences`:** splits on `.`, `!` and `?` before a space; keeps `e.g.`, `i.e.`, `vs.`, `v1.2.3` and `file.rs` inside a sentence; `etc.` ends one only before a capital letter or the end; leaves out headings, code blocks, tables, HTML comments and front matter; a list item is its own sentence; a link counts its visible text; inline code is one word; line numbers start at 1; CRLF equals LF; empty text gives none.
- [ ] **Step 2: Write failing tests for the problems:** 30 words → none, 31 → `Sentence has 31 words; the limit is 30. Split it.`; average 18 → none, 18.1 → `Sentences average 18.1 words; the limit is 18. Use shorter ones.`; `We utilize it.` → `Say "use" instead of "utilize".`
- [ ] **Step 3: Add the banned words,** whole words in any case with the endings -s, -es, -ed and -ing, never in code: utilize → use, leverage → use, facilitate → help, commence → start, terminate → end, subsequently → then, aforementioned → this, "in order to" → to, "prior to" → before, "due to the fact that" → because, functionality → feature, numerous → many, endeavor → try, ascertain → find out, robust → reliable, seamless → smooth, comprehensive → full, plethora → many.
- [ ] **Step 4: Run and see FAIL. Implement** with `pulldown-cmark` (tables and front matter on). **See PASS.**
- [ ] **Step 5: Add today's document problems to the list** (the only new entries; `find_growth` sees no base list on `main` yet). Run `cargo xtask static`. Expected: exit 0. Expect about 724 long sentences in 22 documents and 8 banned words. An old document passes as long as its numbers do not rise, so new text in `CHANGELOG.md` must be plain.
- [ ] **Step 6: Commit** `feat(xtask): check documents for plain language`.

### Task 4: Coverage (model: standard)

**Files:**
- Create: `xtask/src/lcov.rs`, `xtask/src/coverage.rs`, `quality/coverage-baseline.txt`
- Modify: `xtask/src/main.rs`, `xtask/src/static_checks.rs` (`find_growth` also runs on the coverage list)

**Interfaces:**
- Consumes: `CodeLines`, `Baseline`, `find_growth`, `RustFile`
- `lcov.rs`: `fn read_lcov(text: &str, root: &str) -> anyhow::Result<BTreeMap<String, BTreeMap<usize, u64>>>` (path → line → hits; hits of the same line from several records add up)
- `coverage.rs`: `fn judge_files(report, files: &[RustFile], floors: &Baseline) -> anyhow::Result<Vec<String>>`, `fn judge_changes(report, files: &[RustFile], diff: &str) -> Vec<String>`
- Commands: `coverage --report <lcov> [--base <commit>]`; `baseline --coverage <lcov>…` (takes the lowest value of the reports; only raises floors and removes entries; with `--create` writes the first file)

- [ ] **Step 1: Write failing tests for `read_lcov`:** Linux and Windows paths become the same key; files outside the root are left out; two records of a file add up; a report without files is an error.
- [ ] **Step 2: Write failing tests for `judge_files`:** 90 % → nothing, 89.9 % without entry → problem; lines of an inline test module do not count; floor 72 and measured 72.0 → nothing, 71.9 → problem; an entry is out of date only at 92 % or more, and then it is a note, not a failure; a file fails only when it is short by more than `min(5 % of its lines, 10 lines)`, also with a floor and for `total`; a product file with a function body that is missing from the report counts as 0 %; a file with only types or `mod` lines does not; the key `total` covers all product lines.
- [ ] **Step 3: Write failing tests for `judge_changes`** with `git diff --unified=0 -M` text: 9 of 10 changed measurable lines covered → nothing; 8 of 10 → problem that lists the uncovered `path:line`; comments, test code and a pure rename count for nothing; no changed lines → nothing; a changed file that is missing from the report and has floor 0 in the base list is skipped with a note, and one that got floor 0 only in this change is not.
- [ ] **Step 4: Run and see FAIL. Implement. See PASS.**
- [ ] **Step 5: Measure twice on Linux** with Docker running: `cargo llvm-cov --workspace --locked --lcov --output-path target/coverage.lcov`. Use a Linux container with the Docker socket and host network. If that fails, finish this step and Step 6 after Task 5, with the reports that its CI job uploads (pushing the branch needs the owner's agreement). Write each floor as the lower of the two results, rounded down to a whole percent. Files that only build on Windows or macOS get floor 0. Record the run time and the total in the commit message.
- [ ] **Step 6: Run `cargo xtask coverage --report …` on both reports.** Expected: exit 0 for both.
- [ ] **Step 7: Commit** `feat(xtask): check coverage per file and for changed lines`.

### Task 5: One command, hook, CI and rules (model: standard)

**Files:**
- Create: `xtask/src/check.rs`, `xtask/src/quality_page.rs`, `docs/quality.md`, `AGENTS.md`, `CLAUDE.md` (one line: `@AGENTS.md`), `.githooks/pre-push` (executable)
- Modify: `.github/workflows/ci.yml` (job `rust`, new job `gate-guard`), `README.md` ("Build and test"), `xtask/src/static_checks.rs`

**Interfaces:**
- `check.rs`: `fn steps(quick: bool) -> Vec<Step>`, `struct Step { name: &'static str, program: &'static str, arguments: Vec<String> }`. `check --quick`: `cargo fmt --all -- --check`, then static. `check`: the same, both clippy commands of today's CI, `cargo llvm-cov` as in Task 4, the coverage verdict, then `cargo test --doc --workspace --locked`. It stops at the first failure and returns its exit code.
- `quality_page.rs`: `fn find_page_problems(page: &str) -> Vec<String>`: the tables in `docs/quality.md` hold exactly the numbers of `limits.rs`. Part of static.
- Command `hook`: sets `core.hooksPath` to `.githooks`. `check` prints one line when the hook is not set; it never changes git settings by itself.

- [ ] **Step 1: Write failing tests:** the exact step lists, quick and full; a failing step stops the run with a non-zero code; a missing `cargo-llvm-cov` names the two install commands (`cargo install cargo-llvm-cov --version 0.9.4 --locked`, `rustup component add llvm-tools`); a changed, missing or extra number on the page is a problem; `ci.yml` contains `cargo xtask check` in job `rust`, and job `gate-guard`.
- [ ] **Step 2: Run and see FAIL. Implement. See PASS.** On Windows and macOS the coverage numbers are printed as a note and do not fail, because the floors come from Linux. Failing tests always fail.
- [ ] **Step 3: Write the documents.** They pass `cargo xtask static` with no entry on the list. `docs/quality.md`: the limits, how each is counted, what the list is, how to run the check, what to do when a limit is hit (make the code simpler; only the owner raises a limit). `AGENTS.md`, at most 60 lines: test first, simple code, no silencing, plain words, run the check before saying done. `README.md`: the command, the hook, the two install commands, and that coverage keeps a second build folder in `target/llvm-cov-target`.
- [ ] **Step 4: Add the hook:** `cargo xtask check --quick`. It refuses to run with uncommitted changes to tracked files, because the check reads the folder and not the commits. Untracked files do not matter. It checks only when a branch with commits is pushed (git gives the refs on stdin): a tag or a deleted branch passes at once. Test it with `sh .githooks/pre-push`. Expected: exit 0, under 15 seconds once built.
- [ ] **Step 5: Change CI.** In job `rust`: `fetch-depth: 0`, component `llvm-tools`, the pinned `cargo-llvm-cov` from `taiki-e/install-action`, the Docker pulls first, then `cargo xtask check` in place of the format, clippy and test steps; upload `target/coverage.lcov` even on failure; `timeout-minutes: 45`. New job `gate-guard`, pull requests only, `needs: rust` and `if: !cancelled() && …`, so that it runs also when `rust` failed: check out with `fetch-depth: 0`, `git worktree add` the base commit (`github.event.pull_request.base.sha`) beside it, download the artifact `coverage-report` (a missing report is red) and run the base's checker twice on the pull request: `static --root "$GITHUB_WORKSPACE" --base "$BASE_SHA"` and `coverage --root "$GITHUB_WORKSPACE" --report "$REPORT_PATH" --base "$BASE_SHA"`, each with `cargo run --release --locked --manifest-path Cargo.toml -p xtask --` from the base's folder. It passes with a notice only when the base commit has no `xtask/Cargo.toml` yet, and does not turn red merely because tool files changed. The guard protects the static rules and coverage; clippy, formatting and the workflow file are protected only by review. The other jobs stay as they are.
- [ ] **Step 6: Prove the guard** in a throwaway clone with this work as its base: a branch that raises `cyclomatic` to 11 in `limits.rs` and the page, one that adds a list entry, one whose `judge` returns nothing for a function that is too complex, and one with uncovered changed lines, judged by a saved coverage report. The base's checker fails all four.
- [ ] **Step 7: Run `cargo xtask check`.** Expected: exit 0 with Docker running.
- [ ] **Step 8: Commit** `ci: run the quality gates locally, before a push and in CI`.

## After the merge (the owner)

- `main` has no branch protection today, so no check blocks a merge. Turn it on with the required checks `rust` and `gate-guard` and "require branches to be up to date".
- A change the owner does want (a higher limit, a new entry) leaves `gate-guard` red. The owner merges it by overriding the check. That is the approval, and it is visible.

## Known gaps

- Bodies of `macro_rules!` count only in the file length. Eight files have them.
- Closures in `static` items, functions inside item macros and const blocks in types are not measured.
- On `main`, the run right after an approved new entry is red once: the entry is new compared with the commit before the push.
- A pull request can edit `ci.yml` itself. Branch protection stops a removed job, not a job that was emptied. Reviewers look at that file.
- Moving untested old code into a new file makes it new code: it then needs 90 % coverage. Write its tests first.
- Two functions with the same key in a crate can trade places in the list. Their numbers still cannot rise.
