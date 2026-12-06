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
- Code that calls Objective-C (`objc2`) is unsafe: keep it in the few modules that own the virtual machine, and keep
  every call to a virtual machine on that machine's own queue, as the framework requires.
