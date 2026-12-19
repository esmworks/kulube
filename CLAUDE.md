# Kulube

Notes for people and coding agents working on this repository.

## Rules

- Explain a decision by its reason. Commit messages, branch names, pull request titles and descriptions, code comments,
  test names and committed documents say why something is done, not which other project it resembles; they hold no
  paths into other repositories. Code adapted from elsewhere keeps the copyright and license notice its license
  requires.
- Commit messages, pull request titles and descriptions are written in English.
- `PRD.md`, `TASKS.md` and anything under `docs/` are local working notes and stay out of the repository (they
  are in `.gitignore`).
- Keep a file to one concern, so a reader and an agent can hold it whole. When a file's code, not counting its tests,
  passes about 1000 lines, put new work in a module of its own instead of growing the file, and split an existing one
  along its concerns when a change already touches that part. Don't split a file only to bring its count down.
  `scripts/file_sizes.py` holds the limit in CI.
- Code that calls Objective-C (`objc2`) is unsafe: keep it in the few modules that own the virtual machine
  (`apps/kulube/src/vm/macos.rs` today), and keep every call to a virtual machine on that machine's own queue, as the
  framework requires. CI fails when `objc2` appears outside that folder; the queue rule is on you.

## Checks

CI (`.github/workflows/check.yml`) runs on macOS, Linux and Windows: `cargo fmt --check -p kulube -p kulube-protocol`,
`cargo clippy -p kulube --all-targets -- -D warnings`, and the tests of those two crates; the agent is checked with
`cargo clippy -p kulube-agent --target <target> -- -D warnings`. The panic lints (`unwrap_used`, `expect_used`,
`panic`, `indexing_slicing`, `await_holding_lock`) are `deny` in `Cargo.toml`; tests may break them (`clippy.toml`).
Before pushing, run clippy for the crate you changed, and the tests of the code you changed by name:
`cargo test -p <crate> <test name>`. There is no pre-push hook.
