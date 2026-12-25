# Quality gates

One command checks the whole repository. It fails when new code is too complex, too long, copied or untested. It also fails when the format is wrong or a document is hard to read. Old problems stay on a list that can only get shorter.

The same command runs on your machine, in the pre-push hook and in CI.

## Run the check

    cargo xtask check            # every gate, with coverage; Docker must be running
    cargo xtask check --quick    # the format check and the static checks, in seconds
    cargo xtask hook             # run the quick check before every push

The full check needs two tools. Install them once:

    cargo install cargo-llvm-cov --version 0.9.4 --locked
    rustup component add llvm-tools

The full check runs these steps in order and stops at the first one that fails:

1. `cargo fmt --all -- --check`
2. `cargo xtask static`: limits, the old list, silenced rules, copies, documents and the version.
3. `cargo clippy` for the workspace, then for `push-bridge` alone. The second run lints that crate without the `voice` feature that `push-smoke` turns on.
4. `cargo llvm-cov`: all tests, with coverage. The report is `target/coverage.lcov`. Coverage keeps its own build folder, `target/llvm-cov-target`.
5. `cargo xtask coverage`: the verdict on the report.
6. `cargo test --doc`: the documentation tests, which `cargo llvm-cov` skips.

The coverage floors come from Linux. On Windows and macOS the verdict is printed as a note and does not fail. A failing test always fails.

The command `cargo xtask check` prints one line when the hook is off. It never changes your git settings. Only `cargo xtask hook` does that, and only in this repository.

The hook refuses to run when tracked files have uncommitted changes. The check reads your folder, not your commits. Untracked files do not matter.

The hook checks only when a branch with commits is pushed. Pushing a tag or deleting a branch is not checked.

## The limits

Lines never count blank lines or comments. Doc comments are comments. A value over a limit is a problem. `none` means there is no limit.

| Measure | Product code | Test code | Unit |
|---|---|---|---|
| `cyclomatic` | 10 | 10 | per function |
| `cognitive` | 10 | 10 | per function |
| `function-lines` | 60 | none | lines of one function |
| `statements` | 40 | none | per function |
| `parameters` | 5 | 5 | per function, `self` not counted |
| `depth` | 3 | 3 | nesting of blocks |
| `closures` | 3 | 5 | nested closures |
| `file-lines` | 500 | 1000 | lines of one file |
| `duplicates` | 3 | none | percent of product lines, whole repository |
| `doc-sentence` | 30 | none | words in one sentence |
| `doc-average` | 18 | none | average words per sentence in a document |
| `doc-word` | 0 | none | banned words in a document |
| `silenced` | 0 | 0 | attributes that switch a rule off |
| `coverage` | 90 | none | percent of lines of one file |
| `coverage-allowance-percent` | 5 | none | a file may fall short by this percent of its lines |
| `coverage-allowance-lines` | 10 | none | but by no more than this many lines |
| `changed-lines` | 90 | none | percent of changed lines, whole change |

A test checks that these numbers are the same as the ones in `xtask/src/limits.rs`. If you change one, change the other. Only the owner raises a limit.

The owner's branch limit of 85 % is not measured. Stable Rust cannot do it.

## How each one is counted

**Cyclomatic complexity** starts at 1. It adds 1 for each `if`, `while`, `for`, `loop`, `let … else`, match guard, `&&` and `||`. It also adds 1 for each match arm after the first. The `?` operator adds nothing.

**Cognitive complexity** adds 1 plus the nesting level for each `if`, `match`, loop and `let … else`. It adds a flat 1 for `else`, `else if`, a labelled `break` or `continue`, and each run of the same `&&` or `||`. A closure raises the nesting level.

**Closures and `async` blocks** count in the function around them. A named function inside another function counts on its own.

**Macro calls** count as normal code when their content is a list of expressions. Otherwise, as in `tokio::select!`, each `if`, `match`, `while`, `for`, `loop`, `&&`, `||` and each `=>` adds a flat 1 to both complexities.

**Test code** is:

- `#[cfg(test)]` modules, functions and impls, also when the module is in its own file.
- Functions marked `#[test]` or `#[tokio::test]`.
- Files under `tests/`, `examples/` or `fuzz/`.
- The crates `push-testkit`, `push-voice-adapter-testkit`, `push-smoke` and `push-load`.

Code under `cfg(any(test, …))` is product code. Inline test code has its own line count and never counts in the product lines of its file.

**Files.** Every tracked `.rs` file gets all limits. Tracked `.js`, `.mjs`, `.ts`, `.ps1`, `.py`, `.sh`, `.c` and `.h` files get only `file-lines`. These are left out: `crates/push-sdk/vendor/`, the generated `bindings/c/include/push_sdk.h` and `docs/superpowers/`. YAML, SQL, HTML and CSS are not checked. Untracked files do not count, because the lists of files come from `git ls-files`.

**Copies.** Fifty equal tokens over at least five lines count as a copy. Comments and layout make no difference. Copies in test code are not counted.

**Silenced rules.** Any attribute or setting that switches a rule off is a problem. That includes:

- `#[allow]`, `#[expect]`, `#[ignore]`, `#[coverage(off)]`, `#[rustfmt::skip]` and `#[rustfmt_skip]`, also inside `cfg_attr`.
- `cfg(coverage)`, `cfg(not(coverage))`, `cfg(clippy)` and `cfg(not(clippy))`. Code under them is not measured or not linted.
- `allow` in a `[lints]` table, a `clippy.toml`, a `rustfmt.toml` or `.rustfmt.toml`, and `rustflags` in `.cargo/config.toml`.
- A cargo alias in `.cargo/config.toml` other than `xtask`.
- A workspace without a `[workspace.lints]` table, and a package without `[lints] workspace = true`. Then the lints are not on.

The key of a silenced rule names the crate folder, the rule, then in brackets `product` or `test` and `file` or `item`. A `#![...]` attribute and a settings file switch the rule off for the `file`. A `#[...]` attribute switches it off for one `item`.

**The version** in `[workspace.package]` of `Cargo.toml` has three plain numbers. These places hold the same one: the Helm chart (`version` and `appVersion`), the tray (`Cargo.toml` and `tauri.conf.json`), the Node binding (`package.json` and `package-lock.json`) and our own packages in every `Cargo.lock`. A package with version 0.0.0 is not checked; the fuzz packages have it.

**Documents** are Markdown files. Headings, code, tables, HTML and front matter are not counted. A list item is its own sentence. Inline code counts as one word. The banned words, with what to write instead, are in `xtask/src/banned_words.rs`. For example, write "use", not `utilize`. Run `cargo xtask docs <path>` to see every problem of a document, also the old ones.

**Coverage** is measured in lines. Every product file needs 90 %, unless it has a lower floor in `quality/coverage-baseline.txt`. Test code, `build.rs` files, `fuzz/` and `apps/push-agent-tray` are left out. A file that is missing from the report counts as 0 %.

**The allowance.** Tests with timing run a few lines differently from one run to the next. A file therefore fails only when it is short of what it needs by more than 5 % of its lines, and by more than 10 lines. The same allowance applies to a listed file and its floor, to the 90 % limit and to the key `total`. A floor that is out of date (the file reaches 92 %) is only a note. The floors themselves stay strict: a floor may not go down, so coverage can slip by one allowance once and never step by step.

**Changed lines.** The changed lines of a change need 90 % together, with no allowance. Some files are missing from the CI report: the Node tests of `bindings/node` run elsewhere, and some files build only for Windows or macOS. A changed file is skipped, with a note that names it, when it is missing from the report and has floor 0 in the list of the base commit. A new file of this kind needs the owner's approval, because a floor 0 that this change adds does not count. While the base has no list at all, the list in the folder is used.

Two things can surprise you. A `const fn` shows as not run, because the compiler runs it. A generic function that no test uses is invisible, as long as the file has other lines in the report.

## The list of old problems

The repository had many problems before the gates existed. They are in two files:

- `quality/baseline.txt`: one problem per line, sorted: `measure`, key and values, separated by tabs.
- `quality/coverage-baseline.txt`: the same form, with a floor in whole percents.

The key of a function is its crate folder and its name with the type, for example `crates/push-bridge Bridge::run`. It holds no file, line or generic argument, so moving code inside a crate changes nothing. The key of a file or document is its path. Test code has its own entries, so that a big value in a test cannot hide growth in product code. Its key ends with ` (tests)`, for example `crates/push-bridge Bridge::run (tests)`.

The rules for the lists:

- A problem passes when its key is listed and its values are not higher than the listed ones.
- An entry fails the check when nothing matches it any more. Run `cargo xtask baseline` to remove it. The same command lowers numbers that went down.
- Compared with the base commit, an entry may not appear and a number may not go up. For coverage, a floor may not go down.
- A file that git sees as renamed takes its entries along, in both lists. A rename that is staged but not committed counts too, so `git mv` is enough. `cargo xtask baseline` writes the new path.
- `cargo xtask baseline --coverage <report>...` raises floors from coverage reports.

## When a limit is hit

Make the code simpler. Split the function, name the parts and write the test first. Do not add an entry to a list. Do not switch the rule off. Do not raise the limit.

Only the owner raises a limit or adds an entry. The owner does it on purpose, in a pull request of its own.

## The guard in CI

CI has two jobs for this.

The job `rust` runs `cargo xtask check` and keeps the coverage report as an artifact, also when a gate fails. It compares the lists with the tip of the base branch. On a push to `main` it uses the commit before the push.

The job `gate-guard` runs on every pull request, after `rust`, also when `rust` failed. It builds the checker of the base branch and runs it twice on the pull request: the static checks, and the coverage verdict on the report that `rust` made. A pull request therefore cannot loosen its own rules. A higher limit, a new entry, a lower floor or a weaker checker turns the job red. A missing report turns it red too. The owner merges such a change by overriding the job. That is the approval, and everyone can see it.

The guard protects the static rules and the coverage verdict. It does not protect clippy, the formatting check or the workflow file itself. Only review protects those. A pull request can change them, so reviewers read every change to `.github/workflows/ci.yml`.

The job `gate-guard` passes with a notice when the base commit has no checker yet. It does not depend on which files a pull request changes. A change to the checker alone does not turn it red.

## Known gaps

- Bodies of `macro_rules!` count only in the file length.
- A pull request can edit `.github/workflows/ci.yml` itself. Reviewers read that file with care. Branch protection stops a removed job, not a job that was emptied.
- Moving untested old code into a new file makes it new code. It then needs 90 % coverage, so write its tests first.
- Two functions with the same key in a crate can trade places in the list. Their numbers still cannot go up.
- Closures in `static` items, functions inside item macros and const blocks in types are not measured.
- On `main`, the run right after an approved new entry is red once. The entry is new compared with the commit before the push. The next run compares with the new tip and passes.
