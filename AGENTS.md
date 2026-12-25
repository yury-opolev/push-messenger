# Rules for people and AI agents

This is a Rust workspace. Rust 1.91.1 must build it. It uses edition 2024 and LF line endings. The repository is public. Never write the name of a private repository, server, tenant or account in code, documents or commits.

The rules below are checked by `cargo xtask check`. The full explanation is in `docs/quality.md`.

## How to work

1. **Test first.** Write the test. Watch it fail for the right reason. Then write the code.
2. **Keep code simple.** One job for each function and one responsibility for each file. Use full names, not short forms. Make a function smaller before you raise a limit.
3. **Never switch a rule off.** Do not add `#[allow]`, `#[expect]`, `#[ignore]`, `#[rustfmt::skip]` or a lint setting. Fix the cause.
4. **Never loosen the gates.** Do not raise a number in `xtask/src/limits.rs`. Do not add an entry to `quality/baseline.txt` or `quality/coverage-baseline.txt`. Only the owner does that.
5. **Write plain words** in documents. Use short sentences. Say "use", not `utilize`. Check a document with `cargo xtask docs <path>`.
6. **Run the check before you say you are done.** Run `cargo xtask check`. Docker must be running. If you cannot, run `cargo xtask check --quick` and say what you did not run.
7. **Pin actions by commit.** In workflows, use the full commit id and write the version in a comment beside it.

## Commands

- `cargo xtask check`: every gate.
- `cargo xtask check --quick`: the format check and the static checks.
- `cargo xtask measure`: every function and file over a limit.
- `cargo xtask hook`: run the quick check before each push.
- `cargo test --workspace`: the tests. They start Docker containers.

## Version

- A pull request that changes what the server, the bridge or the tray does raises the last digit of the version by one: 0.1.1 becomes 0.1.2.
- Only the owner raises the middle digit, for a major new feature.
- A pull request with only documents, tests or CI does not raise it.
- The version stands in several files. `cargo xtask check --quick` names each place that differs from `Cargo.toml`.
- Write the change in `CHANGELOG.md` under the new version.

## Do not touch

- `.github/copilot/` belongs to someone else. Do not change it or commit it.
- `crates/push-sdk/vendor/` is vendored code.
- `docs/superpowers/` holds working papers.

## Git

- Add files by name. Do not use `git add .`.
- Commit messages follow the style of `git log`: `feat(scope): ...`, `fix: ...`, `docs: ...`, `ci: ...`.
- Do not skip the hook with `--no-verify`.
