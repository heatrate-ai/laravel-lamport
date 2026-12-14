# Lamport for Laravel

A Laravel for Rust package: an event store built on dynamic consistency boundaries (DCB),
commands, durable commands, and event processors, on an in-memory or PostgreSQL engine.

`../PLAN.md` is the plan: milestones, phases, steps, exit criteria, and the decision log. It sits
beside the repositories, outside version control. Read it before starting work, do the next
unchecked step, and tick it off once the step is committed. Never re-argue a logged
decision in code; change the log first.

## Reference repositories

| Path | Use it for |
| --- | --- |
| `../rust-framework` | Laravel for Rust itself, and the version this package builds against (a path dependency, D28): the layout this repo copies, `docs/packages.md` for the package API, `crates/queue/src/queue/database.rs` for the claim-and-fence pattern. Check APIs there, not in the crates.io 0.3.0 sources |
| `../lamport` | The storage design: `crates/lamport-persistence/src/{dcb,append}.rs`, `postgres/{dcb,append}.rs`, `migrations/0001_schema.sql`, and the contract tests in `tests/store.rs` |
| `../laravel-lamport-demo` | The demo app, a standard Laravel for Rust application that installs this package by path |

All three are read-only from here.

## Layout

Laravel for Rust's layout:
- The repository root is the facade crate `laravel-lamport` (lib `lamport`) and the workspace.
- Subsystems are internal crates under `crates/<name>` (package `laravel-lamport-<name>`, lib name
  `lamport`, `doc = false`), re-exported by the facade. Proc macros live under `macros/<name>`.
- Create a crate, module, or folder only in the step that first needs it. A new crate's
  `lib.rs` copies the `#![cfg_attr(test, allow(clippy::missing_errors_doc,
  clippy::missing_panics_doc))]` of `crates/core`: `check-private-items` would otherwise ask
  for doc sections on private test helpers. Each `tests/suite_*.rs` starts with the same two
  lints allowed, since a test binary is a crate of its own.
- Integration tests are `tests/suite_<area>.rs` binaries, declared as `[[test]]` targets, with
  shared helpers in `tests/support/mod.rs`. What the facade exports is tested through it, in
  `tests/`; unit tests in a crate's `src/` cover only what the facade does not export (such as
  `decide`, the engines, and the error macros).
- Migrations live in `database/migrations/`. Guides live in `docs/`, one per topic.
- SQL appears only in the PostgreSQL modules.

## Workflow

1. One step of `../PLAN.md` is one commit, on the phase branch (`phase-<n>`). A phase branch starts
   from `main` and, once reviewed, merges back into `main` with `--no-ff`.
2. Use `/tdd-task` for every behavior change. Rust specifics for it:
   - Run tests with `cargo nextest run`; filter with `cargo nextest run -E 'test(/name/)'`.
     `slow` tests (PostgreSQL, Docker, trybuild) need `--ignore-default-filter` or `--profile ci`;
     the gate runs them. PostgreSQL tests need the demo's database running
     (`docker compose up -d` in `../laravel-lamport-demo`) or `LAMPORT_TEST_DATABASE_URL`.
   - RED means an assertion failure. Stub with a wrong value or `unsupported!(..)`; never
     `todo!()`, which the lints deny.
   - The end-to-end layer is the demo app's HTTP tests (`#[laravel::test]` in
     `../laravel-lamport-demo/tests`). There is no Playwright: the demo is an API.
   - Commit with `/conventional-commit`, not `/commit`.
3. Read the `ms-rust` and `rusty-dev` skills before writing Rust or editing a manifest. Where
   rusty-dev's workspace layout differs from Laravel's, Laravel's wins.
4. Before every commit, from the repository root, run the gate and fix what it reports:
   ```bash
   bash ../.claude/skills/rusty-dev/scripts/verify.sh
   ```
   ```bash
   cargo nextest run --workspace --profile ci
   ```
   ```bash
   cargo hack check --feature-powerset --workspace
   ```
   ```bash
   cargo deny check
   ```
5. Commit scopes: `core`, `macros`, `store`, `postgres`, `commands`, `durable`, `processors`,
   `testing`, `demo`, `build`, `ci`, `docs`.

## Rules

- No `todo!()`, no stray `dbg!()`, no `assert!` in library code: use `invariant!` and the other
  error macros from `crates/core`. The one exception is `lamport::testing`, whose helpers are
  assertions and panic by design, with `#[track_caller]` and a `# Panics` section.
- No engine-specific branch above the engine enum. Shared logic (`decide`) never touches SQL.
- No `tokio::spawn` without a shutdown path. Background work runs as Laravel ticks or
  `long_running` console commands.
- Every time comes from Laravel's clock and is bound into SQL; no `now()` in SQL.
- Event payloads never appear in logs, errors, or `Debug` output.
- Public items have canonical docs (a first sentence of about 15 words, then details,
  `# Examples`, `# Errors`, `# Panics` where they apply). Docs describe the end state, never the
  design history.
- Mark a deliberate limit with a `ponytail:` comment naming the ceiling and the upgrade path.
- Tests are tagged by module: `serial`, `slow`, `proptest`. No fixed sleeps. Every test asserts
  behavior a user or the store contract depends on.
