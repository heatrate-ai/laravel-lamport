# Lamport for Laravel: implementation plan

Lamport is a Laravel for Rust package. It adds an event store built on dynamic consistency
boundaries (DCB), commands that decide against it, durable commands with an inbox, and event
processors with checkpoints. It has two storage engines, in memory and PostgreSQL. The storage
design follows the Lamport server in `../lamport`. The repository is laid out the way Laravel
for Rust lays out `../rust-framework`.

This file is the working plan: what gets built, in what order, how each step is checked, and
the decisions made so far. Tick off steps and update the decision log as you go.

## How the work is done

1. **One step = one commit.** Each step is small enough to review in one sitting.
2. **Test first, with `/tdd-task`.** Write the failing test, watch it fail on an assertion (not
   a compile error), implement, refactor with `/simplify`, verify, commit. To get an assertion
   failure, stub with a wrong value or `unsupported!(..)`, never `todo!()`.
3. **Read the Rust skills before writing Rust.** `ms-rust` (API, docs, features, macros) and
   `rusty-dev` (errors, testing, async, observability). Where `rusty-dev`'s workspace layout
   differs from Laravel's, Laravel's wins (rusty-dev: "follow the host project's own conventions
   first"). Climb `ponytail`'s ladder before adding anything: reuse what's in Laravel or the
   workspace, then the std library, then the minimum code.
4. **Gate before every commit**, from this folder:
   ```bash
   bash ../.claude/skills/rusty-dev/scripts/verify.sh
   ```
   ```bash
   cargo hack check --feature-powerset --workspace
   ```
   ```bash
   cargo deny check
   ```
5. **Commit with `/conventional-commit`.** Scopes: `core`, `macros`, `store`, `postgres`,
   `commands`, `durable`, `processors`, `testing`, `demo`, `build`, `ci`, `docs`.
6. **One branch and one PR per phase,** reviewed with `/code-review` before merging. A phase is
   done when its exit criteria hold, not when its code exists.
7. **Decisions go in the log below,** with the reason. If a spike or test proves one wrong,
   change the log first, then the code.

Never: `todo!()` or stray `dbg!()`; `assert!` in library code (use `invariant!`); a skipped
contract test; SQL outside the Postgres modules; an engine-specific branch above the engine
enum; a `tokio::spawn` without a shutdown path; an event payload in a log line or in `Debug`
output.

## Decision log

| # | Decision | Why |
| --- | --- | --- |
| D1 | Folder `laravel-lamport`. Facade package `laravel-lamport` with lib `lamport`; internal crates `laravel-lamport-<subsystem>`, every one also with lib name `lamport` | As Laravel does (`laravel-rust-*`, all lib `laravel`): type names, log targets and compiler paths read `lamport::…` wherever the code lives. `../lamport` is the server, so package names stay distinct |
| D2 | DCB only: no aggregates or aggregate roots | Commands declare criteria and decide from the events those select |
| D3 | Positions are gap-free, assigned from `next_position` under `FOR NO KEY UPDATE` on the one row of the context's head table | As in Lamport: positions are visible in commit order, so checkpoints never skip an event |
| D4 | Tags are key/value pairs, kept on the event row and again in the context's tags table `(key, value, position)` | As in Lamport: a criterion is answered from its first tag's index, in position order |
| D5 | A condition is `(marker, criteria)` and fails if a matching event exists at or after the marker. The marker is the head returned with the read | A command that matched nothing still guards against concurrent appends |
| D6 | Append receipts make an append idempotent. A command's idempotency key is its receipt; a durable command's run appends without one (D36) | One mechanism for the commands a request runs |
| D7 | The decision logic (receipts, then conditions, then positions) is shared code. Engines only read and write | As in Lamport: the engines behave alike by construction, and the contract suite proves it |
| D8 | Users get a concrete `Store` (cheap `Clone`, `Arc` inside) over a private `enum Engine { Memory, Postgres }`, not `dyn Trait` | ms-rust M-DI-HIERARCHY and M-SERVICES-CLONE; the memory engine is the testing implementation (M-MOCKABLE-SYSCALLS) |
| D9 | Config picks the engine (`LAMPORT_STORE=memory\|postgres`). The feature `database-postgres` only adds that engine | Additive features (M-FEATURES-ADDITIVE); memory works out of the box (M-OOBE); the feature name matches Laravel's |
| D10 | The Postgres engine goes through `laravel::db`, not raw sqlx | Queries join the caller's `db::transaction`, so an append commits together with an inbox or checkpoint update |
| D11 | Payloads are stored as `json`, which keeps their text, so every engine stores, returns, and compares the same bytes: a repeated append is the same only if its payloads are written the same. In Rust, events are typed through serde; the untyped escape hatch carries JSON as `Box<str>` | No `serde_json::Value` in the public API (M-DONT-LEAK-TYPES); serde itself is a deliberate, ecosystem-wide exception. `jsonb` reorders keys, rewrites numbers (`1e2` becomes `100`), and refuses `\u0000`, so the engines disagreed on what a repeat is and on which payloads they accept; nothing queries inside a payload |
| D12 | Events get `#[derive(Event)]` in Phase 1, from `macros/core` (package `laravel-lamport-macros`, re-exported as `lamport::Event`). It only implements the `Event` trait, which can still be written by hand. Since Phase 6 (D44) `Event` has no serde bounds: it is `Sized` with `encode` and `decode`, and the derive writes the payload itself, one JSON key per field as serde wrote it before, so stored payloads still decode. A field's type still needs `Serialize` and `Deserialize`, as with Laravel's `Queueable`; the struct does not. `#[lamport(rename = "...")]` keeps a field's stored key, `#[lamport(default)]` fills a field older payloads lack, and a missing `Option` field reads `None`; a decode error names the event and the field, never the payload. Rules: exact version pin (M-MACRO-VERSION-PIN), no hidden items (M-PROC-IMPLIED-ITEMS), generated paths go through `::lamport::` (M-MACRO-MAIN-CRATE), and the expansion is documented (M-MACROS-DONT-LIE) | Your choice: a derive keeps event definitions short and declarative. It overrides ms-rust's M-MACRO-LAST-RESORT and ponytail on purpose, so it's held to the macro rules above |
| D13 | A context is a set of tables of its own, as a database connection is a database of its own: events, tags, append receipts, head, inbox, dead letters, and checkpoints. No table names a context; there is no context column. Each context is configured like Laravel's database cache store: a connection (the default connection unless set) and table names, each defaulting to `<context>_events`, `<context>_tags`, `<context>_append_receipts`, `<context>_head`, `<context>_commands`, `<context>_dead_letters`, `<context>_checkpoints`. The default context is named `lamport` (`LAMPORT_CONTEXT` overrides), so a one-context application gets `lamport_events` and so on. Table names are checked at boot (`[a-z_][a-z0-9_]*`, at most 63 bytes) and quoted in SQL | The owner's decision: contexts are isolated by tables, named by the application with defaults, on the default database unless moved. The memory engine keeps one independent store per context name |
| D14 | Durable commands use their own inbox, not `laravel::queue` | The queue has no idempotency keys and can't mark a job done in the handler's transaction (`../rust-framework/crates/queue/src/queue/database.rs`) |
| D15 | The repo root is the facade crate and the workspace. Subsystems are internal crates under `crates/`, each created by the first step that needs it | Laravel's layout. `crates/core` has no Laravel dependency, so the Phase 1 TDD loop compiles in seconds |
| D16 | Users depend on and import only `laravel-lamport`. Internal crates are `doc = false`, say "Depend on `laravel-lamport` instead", and are pinned with an exact version (`=0.1.0`). Each item is reachable through one path; no glob re-exports; no prelude | Laravel's convention; ms-rust M-SINGLE-ITEM-PATH, M-NO-GLOB-REEXPORTS, M-NO-PRELUDE, M-DOC-INLINE |
| D17 | One error enum for the system (in `crates/core`), with `Internal` and `Unsupported` variants and the `invariant!`, `internal!`, `unsupported!` macros. Commands fail with `CommandError<R>` (rejected, invalid, conflict, failed), whose `From` into `laravel::Error` carries HTTP statuses: 422 for a rejection, and for invalid input (the command's criteria, its events, or its idempotency key breaking the rule for names, as a client's input may), 409 for a conflict. A failure (the store, a stored event that does not decode, an undeclared context) is a `lamport::Error`, which converts through Laravel's own conversion, a 500 unless the application maps it | rusty-dev error handling; ms-rust M-FROM-ERROR. `From<lamport::Error> for laravel::Error` is impossible: the orphan rule forbids it, and Laravel's blanket `From` for every error would overlap it; `CommandError` is not a `std::error::Error` for the same reason, as `laravel::Error` is not |
| D18 | Every time the library uses (`recorded_at`, leases, backoff) comes from Laravel's clock and is bound into SQL. No `now()` in SQL | Laravel's time travel then drives lease and retry tests (M-MOCKABLE-SYSCALLS) |
| D19 | The library spawns no tasks. Pollers run as Laravel ticks and as `long_running` console commands, which own shutdown | rusty-dev: every spawned task needs a shutdown path |
| D20 | Test helpers are the module `lamport::testing`, behind the feature `testing`, which users enable in `[dev-dependencies]` | Laravel puts its helpers at `laravel::testing` and gates workflow test support behind `testing`; production builds never compile them (rusty-dev) |
| D21 | The demo app is a separate sibling project, `../laravel-lamport-demo`, created with `laravel new` and depending on this package by path | Mirrors `../rust-framework` and `../laravel-rust-demo`; it installs the package as a user would |
| D22 | Postgres tests come in two kinds. Behavior tests use `refresh_database` (one connection, rolled back). Concurrency and crash tests use a test app without it, on a database that commits, cleaned per test | Spike 0.3: `refresh_database` pins a test to one connection in a transaction that never commits, so two lockers can't meet there |
| D23 | All store SQL is built at run time, since a context's table names come from configuration: table names are checked and quoted, never bound; every value is bound (`connection.query(AssertSqlSafe(sql)).bind(..)`) with an explicit cast, as Postgres leaves bound strings untyped. Each context's statements are built once, when its tables are resolved | Spike 0.3 showed runtime SQL works and that `db::raw!` can't build a whole statement; `db::query!` takes its SQL at compile time, so it can't name a configured table |
| D24 | A condition's criteria mean what they mean in a read: none, or one asking for nothing, select every event. "No condition" is `condition: None` | Lamport treats empty criteria in a condition as no condition, so a command that read the whole context would not be guarded. Here it is, decided from the head without a query |
| D25 | An append repeated under its id is answered with the first positions only if it carries the same events (names, tags, payloads, in order); otherwise it is refused as `Invalid`. Engines compare against the events stored at the receipt's positions, so no digest is kept | Silently answering a different append with an old receipt drops its events while reporting success; the stored events already hold what to compare |
| D27 | `Store::prune_receipts(window)` removes the receipts older than the window, by Laravel's clock, from every context; an append repeated after its receipt is gone is made again. The memory engine keeps its receipts for the life of the process. The provider schedules pruning daily with the configured window (`LAMPORT_RECEIPT_WINDOW`, default 7 days) | `laravel::now()` panics outside an application, and `crates/core` has no Laravel dependency (D15), so stamping memory receipts would tie `Store::memory()` and `Scenario` to an app; a test's memory store does not live long enough to need pruning. The schedule and the window are configuration, which the provider owns |
| D28 | Laravel for Rust is the unreleased framework in `../rust-framework`, a path dependency next to `version = "0.3"` (at commit `b20a52dc` when chosen), not crates.io 0.3.0. The demo app depends on it the same way | The owner's decision. The command registry (3.3) needs `Registrar::builder` (#976), which 0.3.0 lacks. Publishing waits for a release that has what the package uses |
| D29 | Contexts are declared in code, as Laravel's extra cache stores are. The provider sets the `Lamport` section from `Lamport::from_env(env)` (the store, the default context and its tables, the receipt window), and the application declares each further context in its `with_config` callback: `config.section_mut::<Lamport>().add_context(env, "billing")`. A declared context starts from D13's defaults, overridden by `LAMPORT_<CONTEXT>_CONNECTION`, `LAMPORT_<CONTEXT>_EVENTS_TABLE`, and so on, so environment variables change a declared context's settings but never declare one. `migration!()` creates the tables the config names, and refuses a context it does not declare | The owner's decision. The provider cannot learn which contexts exist from per-context variables alone; declaring them in code is the framework's own pattern, and the code is where the application already names its contexts. `#[config::section]` takes only the framework's sections, so a package section is changed with `section_mut`, as `docs/packages.md` shows |
| D30 | An idempotency key names one request. A run under a key whose receipt is kept is answered from it (`Store::receipt`) without reading or deciding, so a repeat gets the first run's positions even though the command, deciding again, would now refuse. A command deciding nothing under a key still leaves a receipt. A run racing another under its key, refused because the other appended other events under it, is answered from the other's receipt too | A repeated `Subscribe` would otherwise see its own subscription and reject. Extends D6 |
| D31 | The inbox's SQL lives with the store's PostgreSQL engine and is reached through `Store` (`Store::submit`, and the claim and completion to come); `crates/commands` holds the durable worker's logic. `lamport::submit(command, key)` stores a command once per key: a repeat is answered with the first's id and current status, and a key submitted before for another command (name or payload) is refused as `Invalid` (422), as D25 refuses an append id. A command must be registered to be submitted, so no worker meets a command it cannot run. The memory engine has no inbox until the fake inbox (4.8) | All SQL stays in the PostgreSQL modules, which hold the statement builder and the contexts' connections, and the engine enum stays the one place that branches on the engine. A durable command's body must not be silently dropped for an older one under the same key |
| D32 | A durable command is registered with `Commands::add_command::<C>()` (named `add_durable` before Phase 6), which needs `Command` (D44, D45; it needed `Serialize + DeserializeOwned` before Phase 6) and keeps a type-erased runner that decodes the payload and runs the executor without a key (D36); `add` stays for commands only run directly. A worker's attempt runs in one transaction on the context's connection (`Store::complete`): what the executor reads and appends joins it, as a savepoint, and the command is marked done where `(id, claims)` still match (D37); otherwise everything rolls back (`Attempted::LeaseLost`). A rejection is carried as its text | Commands run only by `execute` need no encoding. Laravel's nested `transaction` makes the executor's own append transaction a savepoint of the worker's, so the executor runs unchanged and its append commits with the done-update or not at all |
| D33 | Durable commands run in every queue worker, as a tick, on the PostgreSQL store, and in `lamport:work` processes; both work every declared context unless told otherwise. `lamport:retry {id}` gives a dead command all its attempts again and removes its dead letter, so it can die again with a new one. Dead letters are listed without payloads | Queue workers are already running, so an application gets durable commands without a new process; a dedicated `lamport:work` adds throughput, and `SKIP LOCKED` lets both share an inbox. A retried command that kept its attempts would be dead at its next claim, and a kept dead letter would block its next one (`command_id` is unique). Payloads never reach logs or output |
| D34 | Failpoints use the `fail` crate (as rusty-dev's failure-injection pattern does), and its `FailScenario` guard in place of `serial_test`: it resets every failpoint when dropped and holds a process-wide lock, so crash tests never overlap under plain `cargo test`; nextest gives each test a process of its own anyway | The owner's decision, to add only `fail`. A second crate would only repeat the lock `FailScenario` already takes. `fail` brings `rand` 0.8 beside the `rand` 0.10 in the lock, which `cargo deny` reports as a warning, not an error |
| D35 | The memory engine has an inbox with the PostgreSQL inbox's rules, so the fake (and `LAMPORT_STORE=memory`) runs durable commands; this replaces D31's last sentence. `crates/core` stays without a clock: `MemoryEngine`'s inbox takes the time as an argument, and `Store` holds a clock for it, the system's by default, Laravel's in stores the provider and `fake` build. The memory engine has no transactions, so an attempt that lost its lease mid-run keeps its append, which only a test moving the clock mid-attempt can cause | Laravel's fakes swap the service in the container, so the faked `Store` must answer `submit` and `work`; a test-only branch above the engine would break the one-branch rule. Reading Laravel's clock keeps leases and backoffs under the test's time travel, as D27 keeps `Store::memory()` usable without an application |
| D36 | A worker runs a durable command without an idempotency key, so its append leaves no receipt; this amends D6 and D32. The inbox key still makes a submission once per request, and the transaction that marks the command done makes its run once on PostgreSQL | Receipts and inbox keys would share one namespace per context, and D30 answers a key with a receipt without deciding, so a synchronous run's receipt under a key a client reused would mark another durable command done with nothing appended. On PostgreSQL the receipt added nothing: a run that does not commit its done-update leaves no events either. On the memory store, a run whose lease ran out mid-attempt may now append twice, within D35's limit |
| D37 | A claim is fenced on `claims`, a count of every claim of the command that nothing resets, not on `attempts`, which `lamport:retry` resets to give the command all its attempts again (D33) | Fenced on `attempts`, a worker that stalled past its lease before a retry could complete its stale attempt once the retried command reached the same attempt number |
| D38 | A worker works each context on its own: a context whose inbox fails is reported and skipped for the round, and the others go on. The tick fails after trying every context, with the first error; `lamport:work` prints the error and exits with status 1 when every context failed in a round, or, with `--stop-when-empty`, when a context failed in its last round | One context on a connection that is down, or not migrated, would otherwise stop every other context's commands, in every queue worker and `lamport:work` process |
| D39 | Boot refuses a zero `LAMPORT_COMMAND_LEASE` or `LAMPORT_COMMAND_MAX_ATTEMPTS`. A repeated submission is the same command when its name matches and its payload is the same JSON value (`jsonb` equality; parsed values in memory), not the same text | A zero lease fails every claim and zero attempts makes every command dead unrun, so both are mistakes to stop at boot, as D29's checks do. serde writes a `HashMap` in a per-process order, so comparing text refused a client's retry handled by another process |
| D40 | A processor implements `lamport::Processor`, in `crates/processors`: `const NAME`, `const CONTEXT: Option<&str>` (`None` reads the default context), `criteria`, and async `apply(&self, &StoredEvent)` and `reset(&self)`, both returning `laravel::Result<()>`. An instance is registered with `app.lamport_processors().add(processor)`; adding a type again keeps the first. Names are one namespace across contexts and follow the rule for names (`ProcessorName`). Boot refuses a name used twice, a name breaking the rule, and an undeclared context | As `Decider` has `const NAME`. A read model is written through Laravel's database layer, whose queries join the runner's transaction (D10), so `apply` returns Laravel's error, and the trait stays out of `crates/core`, which has no Laravel (D15). An instance, unlike a command type, can hold what its read model needs. The context is fixed per processor because its checkpoint lives in that context's tables, and one namespace lets `lamport:replay {processor}` name a processor alone |
| D41 | `Store::process(context, processor, criteria, limit, apply)` runs one batch. On PostgreSQL, a statement of its own creates a missing checkpoint at 0; then, in one transaction on the context's connection, it locks the checkpoint with `FOR UPDATE SKIP LOCKED` (`Batch::Busy` if another worker holds it), reads at most `limit` selected events from it with the head in one snapshot, applies them, and moves the checkpoint past the last one if the batch is full, else to the head read, so events the criteria skip are not scanned again. A failed `apply` rolls the batch back and keeps the checkpoint (`Batch::Failed`). `lamport::process()` runs every registered processor in batches of 100 until it is caught up, at most 100 batches a call, each processor on its own: a failing one is reported in its `Processed` and the others go on (as D38). The tick `lamport:process` runs it every three seconds in queue workers on PostgreSQL. The memory store's runner is D43 | Positions become visible in commit order (D3) and the head comes from the read's snapshot, so a checkpoint never passes an event it has not applied. Creating the checkpoint outside the batch keeps a worker from waiting on another's batch to find the row locked. A failing event stops its processor at that event, retried each tick, rather than skipping it and leaving the read model wrong |
| D42 | `lamport:replay {processor}` (and `lamport::replay(name)`) rewinds, then runs. `Store::rewind` locks the processor's checkpoint with a plain `FOR UPDATE`, waiting for a worker's batch to end, calls `reset`, and sets the checkpoint to 0, in one transaction on the context's connection: a failed `reset` changes nothing. The processor then runs until it is caught up, past the 100-batch cap of one run, and stops as `Busy` if another worker takes its checkpoint between batches. The result tells a reset that failed (`Replayed::NotRewound`: nothing changed) from a rewind whose rebuild did not finish (`Replayed::Rewound` with its `Processed`: the read model is emptied and partly rebuilt), and the command says which. An unknown name fails the command with status 1 | Emptying the read model and rewinding its checkpoint together means no worker ever applies events after the checkpoint to a read model that lost those before it. Waiting, rather than skipping, makes the replay happen even while a worker is busy with the processor |
| D43 | The memory store runs processors too, from code in the process that appended the events; the console command `lamport:replay` refuses it, since a console process's memory store holds no events and would only empty the read model. Each processor's checkpoint is an async mutex per context: `process` takes it with `try_lock` (`Busy` if a batch holds it), `rewind` waits for it. Without transactions, what a failed `apply` or `reset` wrote before failing stays; only the checkpoint is kept. `lamport::testing::project::<P>()` runs the registered processor `P` until it is caught up, past a run's cap, and `replay::<P>()` rewinds it first; both work on either store, return its `Processed`, and panic if `P` is not registered, fails, or is busy | Tests with `fake` use the memory store, and a read model is what they check. Transactions in memory would mean snapshotting whatever a processor writes, which the store cannot see; a test that needs rollback runs on PostgreSQL. The helpers panic, as the other assertions in `lamport::testing` do |
| D44 | Events and commands are not tied to serde. `Event` and the new `Command` trait (named `Durable`, then `DurableCommand`, during Phase 6; D45) own how an event's payload and a durable command's inbox row are written and read; `#[derive(Event)]` and `#[derive(Command)]` generate it field by field, with the same `#[lamport(rename)]` and `#[lamport(default)]` attributes (D12). On top, the attributes `#[lamport::event]` and `#[lamport::command]` derive `Debug` and `Clone` with `Event`, or with `Command`, so every `#[lamport::command]` can be registered as durable; they refuse a `Debug`, `Clone`, `Event`, or `Command` derive written beside them, and other derives stay the application's. A command whose fields cannot be stored skips the attribute and implements `Decider` alone. A derived `Debug` shows an event's or command's fields, so Lamport never formats one with `Debug` outside `lamport::testing` (the payload rule) | Laravel for Rust's own: a job derives `Queueable`, which stores it field by field and leaves serde to the fields, and `#[model]` derives `Clone` and `Debug` and refuses them beside it. Decoupling the stored form from serde lets Lamport own schema evolution (`rename`, `default`) with one attribute vocabulary across events and commands |
| D45 | The trait with `NAME`, `State`, `Rejection`, `criteria`, `evolve`, and `decide` is `Decider`; `Command` is the command as Lamport stores it (`encode` and `decode`, named `DurableCommand` until 6.6), with `Command: Decider`. `#[derive(lamport::Command)]` and `#[lamport::command]` derive it. `execute`, `Commands::add`, and the test helpers take a `Decider`; `submit` and `add_command` take a `Command`. `CommandName`, `CommandError`, `Commands`, and `NewCommand` keep their names. | Your choice: `#[lamport::command]` then derives `lamport::Command` as `#[lamport::event]` derives `lamport::Event`, and `add_command` takes a `Command`. `Decider` is the name of the pattern the trait already follows (an initial state, `evolve`, `decide`), and reads right on the command itself, where `Decider` would suggest a separate type. A type that cannot be stored, such as one holding a service handle, implements `Decider` alone |
| D46 | Lamport records metrics through the `metrics` crate's facade, and the application installs the recorder and its exporter (Laravel for Rust exports traces, not metrics); without one, recording costs nothing. Names are constants in `lamport::metrics`, with the unit in the name, labeled only by context, processor, and outcome. `lamport_append_duration_seconds`, a histogram labeled `context` and `outcome` (`appended`, `conflict`, `failed`), is recorded by `Store::append`; its `conflict` count is the conflicts. `lamport_processor_lag_events`, a gauge labeled `context` and `processor`, is the events between a processor's checkpoint and the head, recorded by `Store::process` after each batch that applied (`Batch::Applied` carries the head it read). `lamport_inbox_depth`, a gauge labeled `context`, is the context's pending commands (`Store::inbox_depth`), counted every 15 seconds by a tick in queue workers on PostgreSQL and by `lamport:work`, since counting costs a query. |
| D47 | CI runs the package's gate only: `check` (fmt, clippy, no-default-features check, `cargo hack`, `cargo deny`) and `test` (nextest `ci` profile on a `postgres:19-alpine` service, doctests), every cargo command `--locked`. Laravel for Rust is checked out next to the package at `FRAMEWORK_REF`, the commit Cargo.lock was built with, bumped together with `../rust-framework`. The demo app's tests stay local | The demo has no remote, and the owner chose to leave it out of CI rather than publish it or move it into this repository (D21 stands). Its tests remain part of the local end-to-end check |
| D26 | Postgres tests run against a server, `LAMPORT_TEST_DATABASE_URL`, by default the demo's `compose.yaml` Postgres on 5433, through `refresh_database` (a borrowed copy per test). No testcontainers | The demo already runs the same image; testcontainers would add a dependency and a container start per test binary. `refresh_database` creates and migrates the copies itself |

Open questions, to settle before the first publish (Phase 7): crates.io availability of the
`laravel-lamport*` names; how to phrase "for Laravel" under Laravel's trademark guidelines; the
format of ms-rust's "compliance stamp", which its workflow mentions but the skill doesn't define.

## Repository layout (target)

Mirrors `../rust-framework`:

```
laravel-lamport/
  Cargo.toml              package laravel-lamport (lib `lamport`, autotests = false, [[test]]
                          suites) and [workspace] members = ["crates/*", "macros/*"]; shared version,
                          edition 2024, rust-version 1.99, [workspace.dependencies], lints
  Cargo.lock
  build.rs                reruns when tests/database/migrations changes (packages.md)
  src/                    the facade: what users import
    lib.rs                crate docs, the feature table, and the re-exports: every public item
                          of the internal crates at the crate root, one path each
    foundation.rs         LamportServiceProvider
    config.rs             LamportConfig section
    console.rs            lamport:work and its tick, lamport:replay, lamport:retry, lamport:dead-letters
    testing.rs            lamport::testing (feature `testing`): fake (store and inbox), Scenario, assertions
  crates/
    core/                 laravel-lamport-core: errors, types, criteria, decide, memory engine,
                          Event and Command traits. No Laravel dependency
    store/                laravel-lamport-store: Store, Postgres engine and inbox SQL (`database-postgres`)
    commands/             laravel-lamport-commands: executor; durable worker (`database-postgres`)
    processors/           laravel-lamport-processors: processors, checkpoints, runner
  macros/
    core/                 laravel-lamport-macros: #[derive(Event)], #[derive(DurableCommand)], #[lamport::event],
                          #[lamport::command] (as Laravel's macros/core)
  tests/database/migrations/  the test app's migrations: `lamport::migration!` per context
  tests/
    support/mod.rs        configure(), create(), Postgres test databases
    suite_store.rs        engine contract suite, store and model tests
    suite_commands.rs     executor and command tests
    suite_durable.rs      inbox and failure injection (required-features: database-postgres)
    suite_processors.rs   processor and replay tests
  docs/                   one guide per topic: installation.md, events.md, commands.md,
                          durable-commands.md, processors.md, testing.md, configuration.md
  scripts/rustdoc         points internal crates' doctests at the facade (as in Laravel)
  .cargo/config.toml      [build] rustdoc = "scripts/rustdoc", aliases
  .config/nextest.toml    test tags (serial, slow, proptest)
  .github/workflows/ci.yml   the gate on GitHub Actions (D47)
  rust-toolchain.toml  rustfmt.toml  clippy.toml  deny.toml
  README.md  UPGRADE.md  LICENSE.md  CLAUDE.md  PLAN.md

../laravel-lamport-demo/  the demo app, a standard Laravel for Rust application:
  src/app.rs  src/routes/  src/models/  src/events/  src/commands/  src/processors/
  database/migrations/  tests/  compose.yaml
```

The `src/` modules and the `crates/*` and `macros/*` subfolders appear only when a step needs them.

**Lints.** ms-rust's base set (the rustc lints; the clippy categories `cargo`, `complexity`,
`correctness`, `pedantic`, `perf`, `style`, `suspicious`; its `restriction` picks), plus
rusty-dev's extras (`todo` deny, `dbg_macro`, `undocumented_unsafe_blocks`,
`multiple_unsafe_ops_per_block`, `missing_safety_doc`). `clippy::multiple_crate_versions` is
allowed with a reason, because Laravel's dependency tree has duplicates we can't control.
`clippy.toml`: `allow-dbg-in-tests`, `allow-panic-in-tests`, `check-private-items`. Modules on
the control path (`decide`, the append path, the durable worker, the processor runner) add
`#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented,
clippy::unreachable)]`.

**Docs.** Every public item has canonical docs: a first sentence of about 15 words, then
details, `# Examples`, `# Errors`, `# Panics` where they apply (M-CANONICAL-DOCS). Every module
has module docs. Docs describe the end state, never the design journey
(M-NO-META-DESIGN-DOCUMENTATION). The guides in `docs/` follow the style of
`../rust-framework/docs/`. Doctests that need Postgres are `no_run`.

**Known limits** are marked in code with a `ponytail:` comment naming the ceiling and the
upgrade path. For example: `// ponytail: one row lock per context; group commit if a context
needs more appends per second`.

## Testing strategy

| Level | Where | What it proves | Tag |
| --- | --- | --- | --- |
| Unit | `crates/*/src` (`#[cfg(test)]`, private items only) | `matches`, `decide`, invariants | none |
| Integration | root `tests/suite_*.rs` (M-INTEGRATION-TESTS) | Public API behavior, through `lamport::…` | none |
| Property | `tests/suite_store.rs` | Criteria laws; a stateful model test that drives memory and Postgres with the same random operations and compares the results | `proptest` |
| Engine contract | `tests/suite_store.rs`, one suite run on every engine | Gap-free positions, conditions, receipts, reads, exactly one winner per tag under concurrency | Postgres half: `slow` |
| Failure injection | `tests/suite_durable.rs`, `tests/suite_processors.rs`, feature `failure_injection` (`fail` crate) | Crashes between append and inbox update, between apply and checkpoint, during claim | `serial` |
| Package | `tests/suite_*.rs` with `#[laravel::test(app = support::create)]` | Provider wiring, config, migrations, ticks, console commands | Postgres: `slow` |
| User-facing (the end-to-end layer) | `../laravel-lamport-demo/tests`, HTTP tests | Every behavior a user can reach through the demo's routes | Postgres: `slow` |

Rules (rusty-dev, ms-rust):
- **Suites, as in Laravel.** Each `tests/suite_<area>.rs` is one test binary declaring topic
  modules. That keeps link times low (rusty-dev's "combine test binaries" advice). Suites that
  need a feature declare `required-features`.
- **Tags are module paths** inside the suites: `mod serial`, `mod slow`, `mod proptest`.
  `.config/nextest.toml` serializes `serial`, hides `slow` locally (CI runs everything) and never
  retries `proptest`. Under plain `cargo test`, a `serial` test holds `fail::FailScenario`
  (D34).
- **Failpoints.** Their names are `pub const` strings in `lamport::failpoints`, always compiled;
  only the call sites are behind the `failure_injection` feature, which the package's own
  dev-dependency on itself enables. Each test holds `fail::FailScenario`, which resets every
  failpoint when dropped and lets one such test run at a time in a process (D34).
- **Waiting.** No fixed sleeps: poll with a bound. Proptest regression files are committed.
- **No tautologies.** Every test fails without the change and asserts behavior a user or the
  store contract depends on (M-TAUTOLOGICAL-TESTS).
- **Postgres.** Tests use the demo's Postgres server, or `LAMPORT_TEST_DATABASE_URL` (D26). Behavior
  tests use `refresh_database`; concurrency and crash tests use a database that commits (D22).
- **App context.** Package tests take `_app: Application`; without it the test runs outside the
  application and `laravel::db` panics.
- **The end-to-end rule.** tdd-task requires an end-to-end test for anything a user can observe.
  Here that means an HTTP test in the demo app for every user-facing slice.

---

## Phase 0: Foundations

Goal: a gated, empty repository in Laravel's layout; a running demo app; answers to the risky
questions. No domain code yet.

**Prerequisites:** `cargo install cargo-nextest cargo-hack cargo-deny`, the `laravel` CLI
(`../rust-framework/docs/installation.md`), and Docker. `cargo-udeps` needs nightly, so it's an
occasional manual check, not part of the gate.

- [x] **0.1 Repository and rules.** `git init`. Root `Cargo.toml` as the facade package
      `laravel-lamport` (lib `lamport`, `src/lib.rs` with crate docs only, `autotests = false`)
      and the workspace (empty `members` until step 1.1, since Cargo refuses a glob that matches
      nothing; shared version, edition, MSRV, lints,
      profiles including a `ci` profile). `rust-toolchain.toml`, `rustfmt.toml`, `clippy.toml`,
      `deny.toml` (licenses and advisories hard; duplicates warn, with a reason),
      `.cargo/config.toml`, `.config/nextest.toml`, `README.md`, `LICENSE.md`. `CLAUDE.md` with
      the rules from "How the work is done", the commit scopes, the layout rules, and tdd-task's
      Rust specifics: test commands, the stub rule, and that the end-to-end layer is the demo's
      HTTP tests.
      *Check:* the full gate passes.
- [x] **0.2 Demo app.** `laravel new laravel-lamport-demo --rust` in `..` (Laravel CLI 0.5.5,
      `laravel-rust` 0.3 from crates.io). Its `compose.yaml` runs Postgres on port 5433, because
      `../laravel-rust-demo` holds 5432. It doesn't depend on the package yet.
      *Check:* its own `cargo test` passes and `cargo run -- serve` answers `/up` with 200.
- [x] **0.3 Spike (throwaway branch `spike/0.3` in the demo; only findings are kept).** Against
      PostgreSQL 19 with `laravel::db`, `laravel-rust` 0.3. All six answers are yes:

      | # | Question | Answer |
      | --- | --- | --- |
      | 1 | The single CTE append through `db::query!` | Yes, two ways. `(VALUES {...rows(a, b, c)}) AS r(a, b, c)` works inside a CTE, but every column needs a cast (`r.payload::jsonb`, `r.ord::bigint`): Laravel leaves string parameters untyped. `jsonb_to_recordset({batch}::jsonb)` with one `serde_json::Value` also works. Chosen: the `VALUES` expansion (typed fields, no JSON round trip of the whole batch). Ceiling: 65,535 parameters per statement |
      | 2 | Criteria SQL built at run time, every value bound | Yes, but not with `db::raw!`. Use `db::default_connection()?.query(AssertSqlSafe(sql))` with `$n` placeholders and `.bind(value)` per value. The SQL text comes only from our own code; values never enter it |
      | 3 | `FOR NO KEY UPDATE` serializes two appenders | Yes. A second `NOWAIT` locker fails with "could not obtain lock on row"; a plain locker waits for the first commit. Two `db::transaction` futures under `tokio::join!` in one task get separate connections and transactions, so `concurrently` needs no spawning |
      | 4 | Helpers join the caller's `db::transaction` | Yes, both `db::query!` and the raw `connection.query(..)` API, and they roll back with it. A nested `db::transaction` is a savepoint |
      | 5 | Extension trait on the test `Application`; swap for one app only | Yes. `impl Ext for Application` works, and `app.swap(value)` changes only that app's container. `Application::resolve` returns `Inject<T>`; `laravel::resolve::<T>()` returns a `Result` |
      | 6 | Library code reads Laravel's clock | Yes. `laravel::now()` in library code moves with `app.travel(..)` |

      Testing constraints found on the way, which change later steps:
      - A `#[laravel::test]` with no `Application` parameter runs outside the application, so
        `laravel::db` panics. Package tests take `_app: Application`.
      - `refresh_database` runs each test on one connection inside a transaction that never
        commits. Concurrency tests (2.5, `concurrently` on Postgres, 4.x claims, 5.3 `SKIP
        LOCKED`) can't run there. They use a test app built from `configure()` without
        `refresh_database`, against a database of their own that commits (D22).

**Exit:** the gate is green; the demo app is green; all six answers are logged. *Done.*

## Phase 1: The core model and the memory store

Goal: the whole DCB model working in memory, with the contract suite and `Scenario` that every
later phase relies on.

- [x] **1.1 Errors (create `crates/core`).** Add `crates/*` to the workspace members. The `Error`
      enum (`#[non_exhaustive]`, every variant documented) starts with `Internal` and
      `Unsupported`; each later step adds the variant it first returns. The `Result` alias, and
      the `internal!`, `unsupported!`, `invariant!`, `invariant_eq!` macros (hidden from docs;
      debug builds prefix the location). Add `scripts/rustdoc` once the first doctest uses a
      `lamport::` path.
      *Tests:* `invariant!` returns `Internal` with its message instead of panicking.
- [x] **1.2 Types (`crates/core`).** Newtypes that guard their invariants: `Position` (a `u64`
      from zero), and `ContextName`, `EventName`, `TagKey`, `TagValue`, which share one rule (not
      empty, at most 255 bytes, no control characters; `Error::Invalid` otherwise). `Payload` is
      one JSON value kept as text, checked when built so the memory engine refuses what `json`
      would. Plus `Tag`, `Criterion { names, tags }`, `Condition { marker, criteria }`,
      `NewEvent`, `StoredEvent`, `Appended { first, next }`. `Debug` never shows a payload.
      *Tests:* invalid names, tags, and payloads are refused at construction; `matches` requires
      all tags and any name (empty names match every name); `select_everything`; a property test
      that adding a tag never widens what a criterion matches.
- [x] **1.3 `decide` (`crates/core`, deny-panics module).** A pure function: given the head, the
      receipt of an earlier append under the same `AppendId`, whether stored events violate the
      condition, and the `Append`, it returns `Accept(Appended)` or `Repeat(Appended)`, or
      `ConditionFailed`, `Invalid` (marker past the head), `Internal` (position overflow). The
      rules of `../lamport/crates/lamport-persistence/src/append.rs`, for one append at a time
      (`ponytail:` batch it if group commit is added).
      *Tests:* a refused append consumes no positions; a repeated identifier returns the first
      positions, even once the condition fails; events of one append get consecutive positions;
      a condition selecting everything is decided from the head alone (D24).
- [x] **1.4 Memory engine (`crates/core`).** `MemoryEngine`, synchronous, behind one
      `std::sync::Mutex` for every context (`ponytail:` a lock per context if tests contend). Reads
      return a `Selection { head, events }` filtered by `Criterion::matches`; appends go through
      `decide`, and an event's position is its index.
- [x] **1.5 `Store` (create `crates/store`).** A concrete, cheaply cloneable `Store` with
      `async fn read(context, criteria, from, limit) -> Selection` and
      `async fn append(context, &Append) -> Appended`, over the private engine enum (memory
      variant only for now). The facade re-exports it and the core types at the crate root
      (`lamport::Store`, `lamport::Criterion`, …) with `#[doc(inline)]`. Spans `lamport.read` and
      `lamport.append` carry the context and counts, never payloads. First suite:
      `tests/suite_store.rs`.
- [x] **1.6 Contract suite v1 (`tests/contract.rs` in `tests/suite_store.rs`, `tests/support/`),**
      written once against `Store` and run per engine by `on_every_engine!` (memory only for
      now; Phase 2 adds `postgres` under `slow`). Ported from
      `../lamport/crates/lamport-persistence/tests/store.rs`: gap-free positions; conditions
      hold against what was appended since the marker; 32 concurrent appenders never share a
      position; one winner per tag among 48 concurrent conditional appends, six rounds; an id
      answers a repeat; reads by name, by tags, and by either of two criteria, page by page;
      separate contexts. Payloads read back as written (D11).
      The cases passed on first run, as they describe what 1.3 and 1.4 built test-first; two
      mutations of the memory engine (conditions never fail, ids never kept) each failed them.
- [x] **1.7 `Event` and `Command` traits (`crates/core`).** `Event: Serialize + DeserializeOwned`
      with `const NAME` and a fallible `fn tags(&self) -> Result<Vec<Tag>>` (tags are checked
      names). `NewEvent::from_event` and `StoredEvent::decode::<E>() -> Result<Option<E>>`
      (`None` for another name); JSON errors report their kind and place, never the data.
      `Command` with `const NAME`, `type State: Default`, `type Rejection`, fallible
      `criteria`, `evolve(&self, state, &StoredEvent)`, and `decide -> Result<Events, Rejection>`,
      where `Events` converts events as they are added and fails the run, not `decide`.
      *Tests:* a hand-written `Event` impl round-trips through `NewEvent` and `StoredEvent` with
      its payload and tags (`tests/events.rs`). This is the reference the derive must match.
- [x] **1.8 `#[derive(Event)]` (create `macros/core`; re-exported as `lamport::Event`).**
      Add `macros/*` to the workspace members. `#[lamport(name = "…")]` sets `NAME` (default:
      the type name); each `#[tag]` field becomes a tag, keyed by the field name or
      `#[tag(key = "…")]`, valued through `Display`. It generates only the `Event` impl, through
      `::lamport::` paths. Exact version pin from the facade; the macro crate takes the facade
      as a dev-dependency for its doctests.
      *Tests:* the derived impl stores exactly what the hand-written one from 1.7 stores;
      `trybuild` cases in `tests/ui/derive/` for an enum, a tuple struct, unknown, repeated, or
      misplaced attributes, a name or tag key that breaks the rule for names, and a tag field
      without `Display`; doctests of the usage and of the expansion.
- [x] **1.9 `Scenario` (`src/testing.rs`, feature `testing`).** `given(Events)`, `when(command)`,
      `then_appended(Events)`, `then_rejected(rejection)`, `allow_outside_boundary()`. Given
      events are appended to a memory engine and read back through the command's criteria, so
      the command sees only what it selects; a failure lists the given events it did not select.
      An appended event outside the command's criteria fails the test unless allowed. The helpers
      panic like `assert!`. The facade's own tests enable `testing` through a self
      dev-dependency, so the gate never skips them.
      *Tests (`tests/suite_commands.rs`):* a decision that depends on an unselected event fails
      and names it; an emitted event outside the boundary fails with a message naming it.

**Exit:** the contract suite is green on memory; the derive matches the hand-written impl;
`Scenario` catches both boundary mistakes; every public item has canonical docs. *Done:* 46
tests and 4 doctests pass, and `cargo doc` builds with warnings as errors.

## Phase 2: The PostgreSQL engine (`crates/store`, feature `database-postgres`)

Goal: the same contract suite green on PostgreSQL, under concurrency, with a performance baseline.

- [x] **2.1 Context tables and their migration (`crates/store/src/postgres/tables.rs`, facade
      feature `database-postgres`).** `TableName` checks a name (`[a-z_][a-z0-9_]*`, at most 63
      bytes). `ContextTables { connection, events, tags, append_receipts, head }` gives the
      default names (D13); an application renames a table by setting its field.
      `lamport::migration!()` (the default context, now named `lamport`) and
      `lamport::migration!("billing")` are whole migration files, as `laravel::cache::tables!()`
      is; they call `lamport::create_context_tables`, which refuses two tables with one name and
      lets Postgres name the indexes and keys. Tables: head `(single, next_position)`, one row at
      zero; events `(position PK, name, payload json, tags jsonb, recorded_at)` and an index
      on `(name, position)`; tags `(key, value, position)` as the key; append receipts
      `(id PK, first_position, next_position, written_at)` and an index on `written_at`.
      `scripts/rustdoc` points internal crates' doctests at the facade, as Laravel's does.
      *Tests (`tests/tables.rs`):* default names, refused names, a context whose name makes no
      table name; under `slow`, the test migrations create the `lamport` and `billing` tables
      apart on one database, and duplicate names are refused before anything is created.
- [x] **2.2 Reads (`crates/store/src/postgres/read.rs`, `statement.rs`).** One statement: the
      head row `LEFT JOIN LATERAL` the events, so both come from one snapshot. Criteria that
      select less than everything find their positions first (each criterion from its first
      tag's index, `EXISTS` for the other tags and `IN` for the names, or from the names' index
      without tags), joined with `UNION` in a `MATERIALIZED` CTE, then look the events up.
      `Statement` binds every value with a cast (`$n::text`, `$n::bigint`); the text holds only
      checked, quoted table names. Tags are stored as a JSON array of `[key, value]` pairs, in
      order. A database failure is the new `Error::Storage`; a row that does not decode is
      `Internal`, without the payload.
      *Tests (unit, private items):* the SQL and binds for everything, one criterion with
      several tags and names, and names-only plus tags joined with `UNION`; decoding rows and
      refusing bad ones. The statement first runs against Postgres in 2.4's contract suite.
- [x] **2.3 Append (`crates/store/src/postgres/append.rs`, deny-panics module).** In one
      transaction on the context's connection: lock the head row (`FOR NO KEY UPDATE`), read the
      receipt of the append's id and compare the events stored at its positions (names, tags in
      order, payloads as text, which `json` keeps, D11), check the condition with one
      `SELECT EXISTS … OR EXISTS …` built from the read's per-criterion SQL (skipped when `decide`
      would not look, or the head answers it), run `decide`, then one CTE statement that moves
      `next_position` and inserts the events, their tags (`ON CONFLICT DO NOTHING` for a tag an
      event carries twice), and the receipt. Every value is bound with a cast (D23);
      `recorded_at` and `written_at` are one `laravel::now()` per append. The transaction carries
      a `lamport::Error` out through `laravel::Error` and back.
      `// ponytail: 65,535 bound values per statement; split larger appends inside the transaction`.
      *Tests (unit, private items):* the write statement with tags and a receipt, and without;
      the condition statement; comparing stored events with an append's. The path first runs
      against Postgres in 2.4.
- [x] **2.4 The Postgres variant of `Store`.** `Store::postgres(contexts)` takes each
      context's `ContextTables` and refuses a context given twice or a table claimed twice on one
      connection (inside an application, a context on the default connection counts as on its
      name); reading or appending to a context it was not given is `Invalid`, naming it.
      The contract suite runs every case in an application (`#[laravel::test]`), on memory with a
      bare app and on Postgres under `slow::postgres` with the test migrations' two contexts;
      concurrent cases spawn with `laravel::task::spawn`, which keeps the app's context. Under
      `refresh_database` one connection serializes them; 2.5 runs them where they meet.
      All nine cases passed on Postgres on first run; disabling the condition check failed
      three of them.
- [x] **2.5 Concurrency and model tests.** `tests/concurrency.rs`: twenty appenders, each
      conditional on one tag being unused, race for it 100 rounds in a row; every round exactly
      one wins and positions stay gap-free. They run on the `lamport_commit` database, which the
      test creates if missing and registers at run time as connection `committed` (D22); each
      process's context `race_<pid>` has its tables dropped before and after. `tests/model.rs`: 48 random sequences of up
      to 24 appends (with conditions, ids, repeated tags) and reads run on both engines, which
      must give the same answers, payload text included; its payloads include ones equal as JSON
      but written differently, and `\u0000`, which `jsonb` would rewrite or refuse (D11). Both passed first time;
      without the head lock the race test fails on a duplicate position, and with an off-by-one
      read bound the model test fails, naming the operation where the engines differ.
- [x] **2.6 Baseline benchmark** (criterion, `crates/store/benches/append.rs`; run with
      `cargo bench -p laravel-lamport-store`). One appender appends one tagged event per append
      to context `bench` in database `lamport_bench` (created if missing, its tables dropped
      before and after), each append its own committed transaction.
      Baseline, 2026-12-13, Apple M4 Pro, PostgreSQL 19 in Docker (`postgres:19-alpine`,
      `synchronous_commit = on`) on 127.0.0.1:5433:

      | Append | Time per append (95% interval) | Appends per second |
      | --- | --- | --- |
      | Unconditional | 1.193 ms (1.178 to 1.212) | 838 |
      | Conditional on a fresh tag | 1.444 ms (1.438 to 1.451) | 693 |

      Measured again with payloads stored as `json` (D11), which ran 2 to 6% faster than with
      `jsonb`. The condition's `EXISTS` query is the extra round trip (about 0.25 ms). Both are bound by
      round trips and the commit's flush, not by the SQL (M-HOTPATH).
- [x] **2.7 Receipt pruning (D27).** `Store::prune_receipts(window)` deletes, in each context,
      the receipts written before `laravel::now() - window` (`postgres/prune.rs`, one bound
      `DELETE` on the `written_at` index) and returns how many; on memory it removes none.
      `// ponytail: one DELETE per context; batch by written_at ranges if it grows too large`.
      Scheduling it moves to 3.1, with the window's configuration.
      *Tests:* with time travel, a receipt inside the window still deduplicates, one outside it
      is gone and its append is made again, across two contexts; the memory engine keeps its
      receipts.

**Exit:** the contract suite and the model test pass on both engines; the concurrency test
passes 100 times in a row; the baseline numbers are recorded.

## Phase 3: Laravel integration and synchronous commands

Goal: an application installs the provider, picks a store, runs commands from handlers, and
tests them with the user-facing helpers.

- [x] **3.1 `LamportServiceProvider` (facade `src/foundation.rs`, `src/config.rs`).** A config
      section `Lamport` (D29): `Lamport::from_env(env)` reads `LAMPORT_STORE`, `LAMPORT_CONTEXT`,
      `LAMPORT_CONFLICT_RETRIES`, `LAMPORT_RECEIPT_WINDOW`, and the default context's tables;
      `add_context(env, name)` declares a further context, with D13's defaults and the
      `LAMPORT_<CONTEXT>_CONNECTION`, `..._EVENTS_TABLE` (and so on) overrides. Registers `Store`
      as a singleton chosen from config, built inside the application so the shared-table check
      sees the default connection's name. A boot check refuses a context or table name that
      breaks its rule, a table claimed twice, an undeclared default context, and `postgres`
      selected without the feature. The provider schedules `lamport::prune_receipts` daily with
      the receipt window (D27). `migration!()` creates the tables the config names.
- [x] **3.2 Executor (create `crates/commands`, re-exported at the root; deny-panics module).**
      `lamport::execute(command)`, awaited, reads, folds with `evolve`, `decide`s, then appends
      with `Condition { marker: head, criteria }`, in the default context or the declared one
      `.context(..)` names. It runs again on `ConditionFailed` up to `conflict_retries` times,
      then fails as `CommandError::Conflict`. `.idempotency_key(..)` is used as the receipt
      (D30), looked up with the new `Store::receipt`. `From<CommandError<R>> for laravel::Error`
      returns 409 for conflicts and 422 for rejections (D17).
- [x] **3.3 Command registry,** as a custom registrar builder
      (`app.lamport_commands().add::<T>()`, see `../rust-framework/docs/packages.md`): the
      `Commands` service, which the provider binds even when nothing is registered. A command
      added twice is kept once; a boot check refuses two commands with one name, naming both
      types. It holds names only; Phase 4 adds what the inbox needs to run a command by name.
- [x] **3.4 Test helpers (`lamport::testing`).** `lamport::testing::fake(&app)` swaps in a memory
      `Store` for that app only and returns a `StoreFake` on its default context: `given`,
      `appended`, `assert_appended::<E>`, `assert_appended_where`, `assert_appended_tagged`,
      `assert_nothing_appended`; given events are not counted as appended. Through the extension
      trait `RunsCommands`, `app.lamport_command(cmd)` (with `.context`, `.idempotency_key`)
      runs in a fresh context of the app and gives `assert_succeeded`, `assert_rejected(&r)`,
      `assert_deduplicated`. And `concurrently([...])`, which joins the futures in one task
      (spike 0.3: each `db::transaction` gets its own connection).
      *Tests:* in `tests/suite_commands.rs`, with ten students racing for one seat on Postgres.
- [x] **3.5 Demo app, first slice.** Add the package by path, and point the demo's
      `laravel-rust` at `../rust-framework` too (D28), so both build against one framework. The courses domain in the demo's
      own layout: events in `src/events/courses.rs`, `DefineCourse` and `Subscribe` (capacity, no double
      subscription) in `src/commands/`, JSON routes in `src/routes/api.rs` with handlers in
      `src/http/handlers/courses.rs`, and HTTP tests in `tests/courses.rs`.
      *Check:* the demo's tests pass with the fake, and again with `LAMPORT_STORE=postgres`. The
      `concurrently` test on Postgres uses a committed test database (D22): a connection to the
      server's `postgres` database, from an app without `refresh_database` (`testing::committing()`),
      since `migration!()` follows the config and would build shared test slots with the race's tables.
- [x] **3.6 Guides:** `docs/installation.md`, `docs/events.md`, `docs/commands.md`,
      `docs/testing.md`, `docs/configuration.md`, linked from the README. `docs/testing.md` warns
      that a test app whose Lamport config names other tables must not use `refresh_database`.
      *Check:* the guides' examples compile and pass against the demo's courses domain.
- [x] **3.7 Command benchmark** (criterion, `benches/execute.rs`; run with
      `cargo bench -p laravel-lamport --bench execute`). `lamport::execute` through
      `LamportServiceProvider`, one command at a time, each registering an entity of its own (it
      reads no events, decides one, and appends it on condition), in context `bench` of database
      `lamport_bench` on a connection that commits.
      Baseline, 2026-12-13, Apple M4 Pro, PostgreSQL 19 in Docker, as the append baseline (2.6):

      | Run | Time per command (95% interval) | Commands per second |
      | --- | --- | --- |
      | No key | 2.032 ms (2.017 to 2.049) | 492 |
      | A new idempotency key | 2.675 ms (2.647 to 2.701) | 374 |
      | A repeated key, answered from its receipt | 0.310 ms (0.308 to 0.312) | 3,227 |
      | No key, memory store, fresh each sample | 9 µs (8.5 to 9.5) | about 110,000 |

      A command is the read plus the conditional append: about 0.4 ms over the append alone
      (1.61 ms conditional, rerun the same day; the 2.6 baseline measured 1.44 ms, and the Phase 2
      code measured 1.68 ms that day, so the difference is the environment). A new key adds the
      receipt check before deciding, one more round trip (about 0.3 ms), and the receipt's
      write. The executor itself costs 9 µs: the rest is round trips and the commit's flush. The
      memory store scans every event of a context on each read, so its time grows with the
      context (0.6 ms per command at tens of thousands of events); it is for tests and
      development (D8), and the scan is marked as a deliberate limit.

**Exit:** the demo holds the capacity rule under `concurrently` on both stores.

## Phase 4: Durable commands (`crates/commands`, feature `database-postgres`)

Goal: commands accepted into a Postgres inbox are carried out exactly once, survive crashes,
and end in a dead-letter table when they keep failing.

- [x] **4.1 Migration,** for each context's commands and dead-letter tables, on the context's
      connection, so a command's append and its inbox update commit in one transaction (D10,
      D13); `create_context_tables`, and so `lamport::migration!`, creates them, named by
      `LAMPORT_COMMANDS_TABLE` and `LAMPORT_DEAD_LETTERS_TABLE`. Commands `(id, idempotency_key
      UNIQUE, name, payload json, status ∈ pending|done|rejected|dead, attempts, available_at,
      locked_until, last_error, result json, created_at, updated_at)`, with a partial index on
      `(available_at, id)` of the pending ones; dead letters `(id, command_id UNIQUE → commands,
      attempts, error, failed_at)`, the command row keeping its name and payload.
      `drop_context_tables` drops every table of a context, for tests and benchmarks that create
      their own.
- [x] **4.2 Submit.** `INSERT … ON CONFLICT DO NOTHING`. A repeat returns the existing id and status.
      `lamport::submit(command, key)`, with `.context(name)`, through `Store::submit` (D31):
      pending, available at Laravel's now. A repeat reads the row in a statement of its own,
      which sees a racing submission's commit. *Tests:* `tests/suite_durable.rs` (`submit`), with
      twenty submissions racing on one key a hundred times on a committed database.
- [x] **4.3 Claim (deny-panics module).** A short committed lease taken with `SKIP LOCKED` and
      fenced on `(id, attempts)`, the trick Laravel's database queue driver uses. Lease times come
      from Laravel's clock.
      `Store::claim(context, lease)`: one statement takes the pending command available longest
      (`available_at`, then `id`) whose lease is unset or over, counts the attempt, and sets
      `locked_until`; it returns `Claimed { id, name, payload, attempts }`. *Tests:*
      `tests/suite_durable.rs` (`claim`), with lease expiry by time travel and twenty workers
      claiming ten commands at once, fifty times, on a committed database.
- [x] **4.4 Execute.** In one transaction: run the command (append with receipt = idempotency
      key), then mark it done where `id` and `attempts` still match. If no row matches, roll back.
      `lamport::work()`, with `.context(name)`: claims for `LAMPORT_COMMAND_LEASE` (seconds,
      default 60) and runs the command through its `add_command` runner inside
      `Store::complete` (D32), returning `Worked { id, attempts, outcome }`. A failed attempt
      rolls back and leaves the command pending, for 4.5 to handle. *Tests:*
      `tests/suite_durable.rs` (`work`), including a lost lease and a committing database.
- [x] **4.5 Failure handling.** A rejection sets `rejected`. A transient error or repeated
      conflict backs off. At `attempts >= max` the command becomes `dead` and gets a dead-letter
      row (the key stays claimed).
      *Tests (time travel):* backoff and lease expiry, with no real waiting.
      `Store::fail(context, claimed, Failure)`, fenced on `(id, attempts)`: `Rejected` sets
      `rejected`; `Retry` sets `available_at` to now plus `LAMPORT_COMMAND_BACKOFF` (default 10 s)
      doubled per attempt; `Dead`, at `LAMPORT_COMMAND_MAX_ATTEMPTS` (default 5), sets `dead`
      and writes the dead letter in the same statement. Every failure but a rejection retries:
      the worker can't tell a transient error from a lasting one, and a lasting one reaches the
      dead letters after its attempts. A command claimed past its last attempt, whose last worker
      stopped mid-attempt, is made dead without running. `Worked::settled` reports where the
      attempt left the command. *Tests:* `tests/suite_durable.rs` (`failures`).
- [x] **4.6 Running it (facade `src/console.rs`).** A tick in queue workers, and `lamport:work` as
      a `long_running` console command (D19). Console commands `lamport:dead-letters` and
      `lamport:retry {id}` (D33).
      `lamport:work` takes one command from each context in turn (`--context`, repeatable, narrows
      them), waits `--sleep` seconds (3) when none is available or stops with
      `--stop-when-empty`, and stops after the current command on Ctrl+C or `SIGTERM`. The tick
      `lamport:work` runs on the PostgreSQL store only, every 3 s with 1 s of jitter, working up to
      100 commands per context. `Store::dead_letters(context)` lists the dead letters with their
      command's name, never its payload; `Store::retry(context, id)` makes a dead command pending
      with no attempts and removes its dead letter, in one statement. `Worked` carries the
      command's name, and each worked command is logged. *Tests:* `tests/suite_durable.rs`
      (`console`).
- [x] **4.7 Failure injection** (`tests/suite_durable.rs`, `mod serial`): failpoints after claim,
      after append, and before the done-update.
      *Tests:* every crash leads to exactly one append and a completed command; a poison command
      reaches the dead-letter table.
      `AFTER_CLAIM` fires in the worker, `AFTER_APPEND` in the executor once its append
      succeeds, `BEFORE_DONE` in `Store::complete`'s transaction. A panic there stands in for a
      worker that stops: the tests run the worker through the `lamport:work` tick, which catches
      it as a queue worker would, on a committing database (D22), so the abandoned transaction
      rolls back on a pooled connection that later attempts reuse. The command keeps its lease
      until it runs out, then the next worker appends exactly once and marks it done. A command
      that stops every worker is made dead without running once its attempts are used.
      *Tests:* `tests/suite_durable.rs` (`crashes::slow::serial`).
- [x] **4.8 Test helpers:** the fake inbox, `assert_submitted`, `assert_submitted_with_key`,
      `work()`, `assert_dead_lettered`.
      The memory engine has an inbox (D35), so `fake(&app)`, and `LAMPORT_STORE=memory`, run
      durable commands: `MemoryEngine` keeps each context's commands and dead letters with the
      PostgreSQL inbox's rules (one command per key, leases, the doubling backoff, dead letters,
      retry), taking the time as an argument; the provider gives memory stores Laravel's clock.
      `StoreFake` gains `submitted()`, `assert_submitted::<C>()`,
      `assert_submitted_with_key::<C>(key)`, `work()` (the default context until no command is
      available, returning each `Worked`), and `assert_dead_lettered::<C>()`. *Tests:*
      `tests/suite_durable.rs` (`memory_inbox`, `fake_inbox`); `docs/testing.md` gains
      "Durable commands".
- [x] **4.9 Demo app:** `POST` with `Idempotency-Key` returns 202, plus an HTTP test that drains
      the inbox.
      `POST /api/courses/{course}/subscriptions` with an `Idempotency-Key` header submits
      `Subscribe`, now `add_command` and serde, and answers 202 with `{ command, status }`; a
      repeat under the key answers with where the command stands, and a key reused for another
      student is a 422. Without the header it runs at once, as before. *Tests* (the demo's
      `tests/courses.rs`, on the fake and with `LAMPORT_STORE=postgres`): drained with
      `lamport:work --stop-when-empty`, a subscription is carried out once and its key then
      answers `done`; one the course refuses answers `rejected`.
- [x] **4.10 Guide:** `docs/durable-commands.md`.
      Writing, submitting (with the demo's handler), running workers (queue workers,
      `lamport:work`, `lamport::work`), how a command runs exactly once, failed commands, dead
      letters, the memory store, and testing; linked from the README, `docs/commands.md`, and
      `docs/testing.md`.

**Exit:** every failpoint test passes; the demo's durable path works on real Postgres.

## Phase 5: Event processors and projections

Goal: read models that track their position, update exactly once, and can be replayed.

- [x] **5.1 Migration:** each context's checkpoints table `(processor, position)`;
      `lamport::migration!` gains it. A processor reads one context. Its read model updates
      exactly once only if it is on that context's connection, where the checkpoint commits with
      it; elsewhere it is at least once, and `apply` must be idempotent. The guide says so.
      `create_context_tables` creates `<context>_checkpoints` (`processor text PRIMARY KEY`,
      `position bigint NOT NULL CHECK (position >= 0)`, the first event not yet applied), and
      `drop_context_tables` drops it; `LAMPORT_CHECKPOINTS_TABLE` and
      `LAMPORT_<CONTEXT>_CHECKPOINTS_TABLE` rename it. docs/configuration.md says where a read
      model updates exactly once; `docs/processors.md` (5.8) will repeat it. *Tests:* the
      migration creates the table in each context and under a configured name, one checkpoint
      per processor and no negative position, the config reads the variables.
- [x] **5.2 The `Processor` trait (create `crates/processors`, re-exported at the root)**
      (`name`, `criteria`, `apply`, `reset`) and a registry builder. A boot check refuses two
      processors with one name.
      As D40 has it: `const NAME`, `const CONTEXT`, `criteria`, async `apply` and `reset`;
      `app.lamport_processors().add(processor)` fills `Processors` (`Registrar::builder`), which
      holds each processor type-erased for the runner, and the provider binds it. Boot also
      refuses a name breaking the rule (`ProcessorName`, in `crates/core`) and an undeclared
      context. *Tests* (`tests/suite_processors.rs`, `tests/registry.rs`): the registry lists
      processors in order, each type once, and is empty without any; boot refuses a name used
      twice (naming both types), an empty name, and an undeclared context.
- [x] **5.3 Runner (deny-panics module).** In one transaction: lock the checkpoint row with
      `FOR UPDATE SKIP LOCKED` (one ordered consumer per processor across all processes), read a
      batch after it, apply, advance. Runs as a tick.
      `// ponytail: ticks poll; LISTEN/NOTIFY if latency matters`.
      As D41 has it: `Store::process` (`postgres/checkpoint.rs`) runs one batch and returns a
      `Batch` (`Applied`, `Busy`, `Failed`); the runner (`crates/processors/src/run.rs`) and
      `lamport::process()` run each processor until caught up and return a `Processed` per
      processor (`Progress::Advanced`, `Busy`, `Failed`); the tick `lamport:process` runs in
      queue workers on PostgreSQL. *Tests* (`tests/process.rs`, PostgreSQL): events applied in
      order and the checkpoint moved past the skipped ones; only new events applied, and an
      idle run applies nothing; 250 events over three batches; a failing processor keeps its
      checkpoint and nothing it applied while another goes on; a processor reads its own
      context's events and checkpoint; the tick applies events; on a database that commits, a
      second worker finds a held checkpoint `Busy`.
- [x] **5.4 Console command `lamport:replay {processor}`.** A status command waits until someone
      asks for it. As D42 has it: `Store::rewind` locks the checkpoint (waiting for a batch),
      calls `reset`, and sets the checkpoint to 0 in one transaction; `lamport::replay(name)`
      then runs the processor until it is caught up. *Tests* (`tests/replay.rs`, PostgreSQL):
      a replay rebuilds a read model with a stale row into what incremental processing built;
      a failed reset leaves the read model and checkpoint as they were; the command reports
      how far it got, exits 1 when the reset fails, and refuses an unknown processor.
- [x] **5.5 Memory runner and test helpers:** `project::<P>()` (run until caught up) and
      `replay::<P>()`. As D43 has it: the memory engine keeps each checkpoint behind an async
      mutex (`process` skips a held one, `rewind` waits), and the runner's `catch_up` runs a
      processor without a run's cap, for `replay` and the helpers. *Tests*
      (`tests/memory_processors.rs`): on the memory store, new events applied and a failing
      processor kept at its checkpoint while another goes on; one task at a time; a rewind
      waits for the batch applying and starts over; a failed reset keeps the checkpoint;
      `project` catches up 10,050 events on the fake; `replay` rebuilds; `project` panics for
      an unregistered or failing processor. `docs/testing.md` gains "Event processors".
- [x] **5.6 Failure injection** (`tests/suite_processors.rs`): a crash between apply and
      checkpoint leaves nothing applied, because both are in one transaction.
      The failpoint `lamport::before-checkpoint` fires after a batch applied, before its
      checkpoint moves. *Tests* (`tests/processor_crashes.rs`, on a database that commits): a
      worker stopped there commits nothing and leaves the checkpoint free, and the next run
      applies each event once; a worker stopped in its second batch keeps the first, and the
      next run applies the rest. Both fail against a batch that commits its checkpoint before
      applying.
- [x] **5.7 Demo app:** a course roster read model in `src/processors/` with its route, and an
      HTTP test that replay gives the same result. `CourseRoster` keeps `course_roster` (a
      migration of the demo) from `StudentSubscribed`; `GET /api/courses/{course}/roster` lists
      a course's students in order. *Tests* (demo `tests/roster.rs`, on the fake and on
      PostgreSQL): the roster is empty until `project`, then exact; after `replay`, the same.
- [x] **5.8 Guide:** `docs/processors.md`: writing, registering, and running processors, how a
      batch runs, failures, `lamport:replay`, the memory store, and testing; linked from the
      README, `docs/testing.md`, and `docs/configuration.md`.

**Exit:** replay equals incremental processing on both stores; the crash test passes.

## Phase 6: Events and commands without serde

Goal: events and commands declared with one attribute, stored by Lamport field by field rather
than by serde on the struct (D44, D12, D32), with stored payloads and inbox rows still readable.

- [x] **6.1 The `Event` trait without serde.** `Event: Sized` with `NAME`, `tags`, `encode`
      (to a `Payload`), and `decode` (from one). `Events::one`, `StoredEvent::decode`, `Scenario`,
      the fake, and the processors use them. A hand-written impl stays possible; the trait's docs
      show one. *Tests:* a hand-written event round-trips; `StoredEvent::decode` returns `None`
      for another event's name.
      `NewEvent::from_event` stores what `encode` writes, and `StoredEvent::decode` calls
      `decode`, prefixing its error with the event's position. Until 6.2 the derive's `encode`
      and `decode` go through serde, via the hidden `lamport::__private::{encode_json,
      decode_json}`. *Tests* (`tests/events.rs`): an event without serde, whose `encode` writes
      keys of its own, is stored as written and read back; a payload that does not fit a
      derived event fails with its position and where, without its content.
- [x] **6.2 `#[derive(Event)]` writes the payload.** One JSON key per field, as serde wrote it,
      through `::lamport::` paths only (no serde dependency in the application for the struct);
      `#[lamport(rename = "...")]`, `#[lamport(default)]`, and a missing `Option` reading `None`.
      A decode error names the event and the field, never the payload. *Tests:* payloads written
      by the Phase 5 code (kept as fixtures) decode unchanged; a renamed field reads its old key;
      an added `Option` or `default` field reads older payloads; a missing required field fails
      with its name; trybuild: an unknown `#[lamport(...)]` key, `default` on a tag field.
      `lamport::__private::{Writer, Reader}` write and read the object; a missing `Option` reads
      `None` through a deserializer that only answers `deserialize_option`, as serde's derive does.
      A tag's key defaults to the field's payload key, so one `rename` keeps both. A field-less
      struct stays `null`, as serde stored it. `#[serde(..)]` beside the derive is refused, since
      it would no longer change the payload. *Tests* (`tests/payloads.rs`): an event with ten field
      kinds is written byte for byte as serde wrote it and its stored payload decodes, keys in
      any order and unknown keys too; trybuild also: `#[serde(..)]` on a field, two fields under
      one key, a field type without serde.
- [x] **6.3 The `DurableCommand` trait and `#[derive(DurableCommand)]`.** `add_command::<C>()` needs
      `Command + DurableCommand`, with a `diagnostic::on_unimplemented` note to add the derive; the
      inbox stores and the worker reads the command through it, with the same `rename` and
      `default`. *Tests:* inbox rows written by the Phase 5 code decode; a command waiting in the
      inbox reads a field added later; trybuild: `add_command` of a command without `DurableCommand`.
      `DurableCommand: Command + Sized` with `encode` and `decode`; `NewCommand::from_command` stores
      what `encode` writes, and the worker prefixes a decode error with the command's name. The
      derive shares the Event derive's field code, names errors by `Command::NAME`, and takes no
      struct-level `#[lamport(..)]`. `lamport::submit` needs `DurableCommand` too. *Tests*
      (`tests/command_payloads.rs`): `Enroll` and the field-less `Refuse` are written byte for
      byte as serde wrote them, and rows stored that way still run; a row that does not fit fails
      naming the field, not its value; trybuild also: an enum, a tuple struct, `#[lamport(..)]`
      on the struct, `#[serde(..)]` on a field, a `DurableCommand` type without `Command`. The demo's
      `Subscribe` derives `DurableCommand` instead of serde, and two guides lost advice that no longer
      compiles (`#[serde(default)]`, serde derives on a durable command).
- [x] **6.4 `#[lamport::event]` and `#[lamport::command]`.** Each derives `Debug` and `Clone`
      with `Event` or `DurableCommand`, keeps `#[tag]` and `#[lamport(...)]`, and documents its
      expansion. *Tests* (trybuild): the expansions compile with other derives beside them; a
      `Debug`, `Clone`, `Event`, or `DurableCommand` derive beside an attribute fails with "`#[lamport::event]`
      derives `Clone` itself; remove it"; enums, unions, and tuple structs are refused. A check
      that Lamport formats no event or command with `Debug` outside `lamport::testing`.
      Each puts `#[derive(Debug, Clone, Event)]` (or `DurableCommand`) first among the struct's
      attributes and takes no arguments. A derive written before the attribute is not seen by
      it, so rustc refuses the pair as conflicting impls instead; the docs say to put it first.
      `Execution`, `Submission`, and `TestCommandRun` show a command's name in `Debug`, not its
      fields, and no longer need `C: Debug`. *Tests:* trybuild pass (`tests/ui/attributes/pass`)
      runs the expansions beside `PartialEq`, `Eq`, and `Hash`; compile-fail for each refused
      derive, an enum, a union, a tuple struct, arguments, and a function; the durable suite's
      `Enroll` has no `Debug` and runs through `submit`, `work`, and `execute`, and its `Remind`
      and `Reminded` use the attributes; `Debug` of a waiting command shows its name only.
- [x] **6.5 Guides.** `docs/events.md` (the attribute, the derive beneath it, field types that
      need serde, changing a stored event), `docs/commands.md`, `docs/durable-commands.md`
      (`#[lamport::command]`, changing a waiting command), `docs/testing.md`, and the README's
      example.
      `docs/events.md` gains sections on field types, the derive beneath the attribute, and
      changing events (rename, `default`, `Option`, removed fields, changed types);
      `docs/durable-commands.md` gains "Changing a waiting command"; `docs/commands.md` declares
      its example with `#[lamport::command]` and says when to leave it out; `docs/testing.md`
      says the helpers need neither `PartialEq` nor `Debug` on events. The README had no example,
      so it gains a short one: an event, a command, and how to register and run it. The
      `Scenario` rustdoc example uses both attributes. Every new snippet was compiled once in a
      throwaway module.
- [x] **6.6 `Command` and `Decider` (D45).** Rename the trait `Command` to
      `Decider`, then `DurableCommand` (trait and derive) to `Command`, so `Command:
      Decider`; `#[lamport::command]` derives `lamport::Command`, and the compile error
      for `add_command` says to add `#[derive(lamport::Command)]`. Bounds follow D45. Rustdoc,
      the guides, the README, and the decision log's entries that name the traits follow; the
      demo's `impl Command for` becomes `impl Decider for`, and `Subscribe` derives
      `lamport::Command`. *Tests:* the suites and trybuild cases renamed, with their recorded
      errors; a type implementing only `Decider` runs with `execute` and is refused by
      `add_command`; the demo's tests on both stores.
      Two passes over the code, guides, and demo: whole-word `Command` to `Decider`, then
      `DurableCommand` to `Command`; the dead-letters table keeps its "Command" column. The two
      traits' docs say how they relate, and `docs/commands.md` opens by saying a command decides
      for itself. `Contended`, `Nothing`, `Raced`, and the courses suite's `Subscribe` are
      `Decider` only and run with `execute`; `tests/ui/durable/not_durable.rs` is the refusal.
- [x] **6.7 Demo app:** its events use `#[lamport::event]` and its commands `#[lamport::command]`,
      without serde derives; serde stays a dependency only where a field's type needs it. *Tests:*
      the demo's tests on the fake and on PostgreSQL, unchanged.
      `CourseDefined` and `StudentSubscribed` are `#[lamport::event]` alone, since nothing
      compared them; `DefineCourse` and `Subscribe` are `#[lamport::command]`. No field needs
      serde of the demo's own, and the user model's `#[serde(skip)]` belongs to Laravel's
      `#[model]`, so the demo drops its `serde` dependency.

**Exit:** no event or command in the demo derives serde; events and inbox rows stored before the
phase decode; each refusal has a compile-fail test.

## Phase 7: Hardening and the first release

- [x] Benchmarks again, compared with the Phase 2 append baseline (2.6) and the Phase 3
      command baseline (3.7). Decide on group commit from the numbers, not before.
      Rerun 2026-12-14, same machine and PostgreSQL as 2.6 and 3.7:

      | Run | Baseline | Now (95% interval) |
      | --- | --- | --- |
      | Append, unconditional | 1.193 ms | 1.276 ms (1.265 to 1.286) |
      | Append, conditional | 1.444 ms | 1.605 ms (1.591 to 1.619) |
      | Command, no key | 2.032 ms | 1.978 ms (1.948 to 2.009) |
      | Command, a new key | 2.675 ms | 2.511 ms (2.490 to 2.535) |
      | Command, a repeated key | 0.310 ms | 0.292 ms (0.287 to 0.298) |
      | Command, memory store | 9 µs | 9.4 µs (8.9 to 9.9) |

      Commands are as fast as at 3.7 or faster, and appends are within the drift 3.7 already
      measured between days (the conditional append ran 1.61 ms then). Phase 6's encoding,
      field by field with a read-back, doesn't show: the memory-store command, which is all
      executor, is unchanged. The first new-key run measured 2.72 ms with a wide interval; two
      reruns measured 2.49 and 2.51 ms, so it was noise.
      Group commit: not for 0.1. One append holds its context's head row until it commits, so a
      context takes about one append per flush, near 800 a second, whatever its writers; group
      commit would lift that ceiling, not speed up one append. No context of the demo, or any
      application yet, comes near it, and contexts are independent, so load splits across them.
      `lock_head` carries the ceiling as a `ponytail:` comment, and the backlog keeps group
      commit for a context that needs more.
- [x] Metrics (append latency, conflicts, inbox depth, processor lag) alongside the existing spans.
      Per D46.
- [x] CI (`.github/workflows/ci.yml`, with the `github-actions` skill) as soon as the repo has a
      remote: the full gate, nextest `ci` profile with Postgres, doctests, `cargo deny`,
      `cargo hack`, every cargo command `--locked`. The demo app's tests stay local (D47).
- [ ] `README.md` in the style of `../rust-framework/README.md`, linking the guides in `docs/`,
      edited with `stop-slop`; `UPGRADE.md` started.
- [ ] `cargo package --list` for each crate; settle the open questions; publish `0.1.0`.

## Backlog (after 0.1, only when needed)

- Group commit for hot contexts (Lamport `append.rs`).
- `pg_notify` after commit, plus a LISTEN connection to wake processors. This is the first
  spawned task, so it needs a shutdown path.
- Keyed snapshots for state that is slow to fold.
- A cache of conditions already known to hold (Lamport `known.rs`).
- Adding and removing tags on stored events.
- A `lamport:processors` status command.
- A third engine that talks to the Lamport server.
