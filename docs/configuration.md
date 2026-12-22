# Configuration

- [Introduction](#introduction)
- [Environment variables](#environment-variables)
- [The store](#the-store)
- [Contexts](#contexts)
    - [Declaring contexts](#declaring-contexts)
    - [Tables and connections](#tables-and-connections)
    - [Migrating a context](#migrating-a-context)
- [Conflict retries](#conflict-retries)
- [Append receipts](#append-receipts)
- [Input limits](#input-limits)
- [Snapshots](#snapshots)
- [Waking workers](#waking-workers)
- [Checks at boot](#checks-at-boot)

<a name="introduction"></a>
## Introduction

`LamportServiceProvider` reads Lamport's configuration from the environment into the `lamport::config::Lamport` section. Most applications need nothing beyond the defaults: one context named `lamport`, kept in `PostgreSQL` on the default database connection.

<a name="environment-variables"></a>
## Environment variables

| Variable | Default | Sets |
| --- | --- | --- |
| `LAMPORT_STORE` | `postgres` | Where events are kept: `postgres` or `memory` |
| `LAMPORT_CONTEXT` | `lamport` | The default context's name |
| `LAMPORT_CONNECTION` | the default connection | The default context's database connection |
| `LAMPORT_EVENTS_TABLE` | `<context>_events` | The default context's events table |
| `LAMPORT_TAGS_TABLE` | `<context>_tags` | Its tags table |
| `LAMPORT_APPEND_RECEIPTS_TABLE` | `<context>_append_receipts` | Its append receipts table |
| `LAMPORT_HEAD_TABLE` | `<context>_head` | Its head table |
| `LAMPORT_COMMANDS_TABLE` | `<context>_commands` | Its inbox of durable commands |
| `LAMPORT_DEAD_LETTERS_TABLE` | `<context>_dead_letters` | Its table of durable commands that kept failing |
| `LAMPORT_CHECKPOINTS_TABLE` | `<context>_checkpoints` | Its event processors' positions |
| `LAMPORT_PARKED_TABLE` | `<context>_parked` | Its events that event processors have [parked](processors.md#parked-events) |
| `LAMPORT_SNAPSHOTS_TABLE` | `<context>_snapshots` | Its commands' [snapshots](snapshots.md) |
| `LAMPORT_PERSONAL_TABLE` | `<context>_personal` | Its events' and commands' [personal data](personal-data.md) |
| `LAMPORT_PERSONAL_TAGS_TABLE` | `<context>_personal_tags` | Its [personal tags](personal-data.md#unique-personal-values) |
| `LAMPORT_ERASURES_TABLE` | `<context>_erasures` | Its record of who was [erased](personal-data.md#erasing-a-person) |
| `LAMPORT_PERSONAL_CONNECTION` | the context's connection | The connection of its personal and erasures tables, for [a database of their own](personal-data.md#a-database-of-its-own) |
| `LAMPORT_CONFLICT_RETRIES` | `10` | How many more times a command runs when its condition fails |
| `LAMPORT_RECEIPT_WINDOW` | `7` | How many days append receipts and finished durable commands are kept |
| `LAMPORT_COMMAND_LEASE` | `60` | How many seconds a worker holds a durable command it claimed before another may claim it again; keep it longer than a command runs |
| `LAMPORT_COMMAND_MAX_ATTEMPTS` | `5` | How many attempts a durable command gets; a failure on the last makes it dead, with a dead letter |
| `LAMPORT_COMMAND_BACKOFF` | `10` | How many seconds a durable command waits after its first failed attempt; each later failure doubles the wait |
| `LAMPORT_MAX_PAYLOAD_BYTES` | `65536` | The longest payload of an event or a durable command, in bytes of its JSON, personal data included; also the limit for the logged context values kept with a durable command |
| `LAMPORT_MAX_TAGS` | `32` | The most tags one event may have, personal tags included |
| `LAMPORT_SNAPSHOT_EVERY` | `100` | How many events a run folds before it writes a [snapshot](snapshots.md), for commands that don't set their own |
| `LAMPORT_SNAPSHOT_WINDOW` | `30` | How many days a snapshot is kept after it was last written |
| `LAMPORT_NOTIFY` | `true` | Whether appends and submissions [wake workers](#waking-workers) as they commit |
| `LAMPORT_LISTEN_URL` | the connection's writer | The PostgreSQL URL workers listen on for the default context's notifications |

A value that doesn't make sense, such as `LAMPORT_STORE=mongo`, stops the application from starting, with every other invalid variable listed alongside it.

<a name="the-store"></a>
## The store

With `LAMPORT_STORE=postgres`, the default, events are kept in `PostgreSQL` 18 or newer, which needs the package's `database-postgres` feature. Appends take turns on a lock that needs `READ COMMITTED`, `PostgreSQL`'s default isolation level; under `REPEATABLE READ` or `SERIALIZABLE`, an append that waits for another fails.

With `LAMPORT_STORE=memory`, events are kept in the application's process and are gone when it exits. Use it for development without a database; tests [fake the store](testing.md#faking-the-store) instead.

<a name="contexts"></a>
## Contexts

A context is a set of tables of its own, the way a database connection is a database of its own. Events in one context never see events in another, and each context has its own positions, starting at zero. Commands run in the default context unless they [name another](commands.md#running-in-another-context).

<a name="declaring-contexts"></a>
### Declaring contexts

Contexts beyond the default one are declared in code. In `src/app.rs`, change Lamport's section in `with_config`:

```rust
use lamport::config::Lamport;

Application::configure()
    .with_providers(|providers| {
        providers.add(LamportServiceProvider);
    })
    .with_config(|config, env| {
        config.section_mut::<Lamport>().add_context(env, "billing");
    })
```

`add_context` returns the context's settings, so you may change them in code too:

```rust
config.section_mut::<Lamport>().add_context(env, "billing").events_table = "ledger".to_owned();
```

<a name="tables-and-connections"></a>
### Tables and connections

A declared context's tables default to `<context>_events`, `<context>_tags`, `<context>_append_receipts`, `<context>_head`, `<context>_commands`, `<context>_dead_letters`, `<context>_checkpoints`, `<context>_parked`, `<context>_snapshots`, `<context>_personal`, `<context>_personal_tags`, and `<context>_erasures`, on the default connection. Durable commands live on the same connection as the events, so a command's events and its inbox update commit together. So do [event processors'](processors.md) checkpoints: a processor reads one context, and a read model on that context's connection commits with its checkpoint, so it updates exactly once. A read model on another connection updates at least once, so applying an event to it twice must change nothing. Environment variables named after the context change them: `LAMPORT_BILLING_CONNECTION`, `LAMPORT_BILLING_EVENTS_TABLE`, and so on. The context's name is uppercased, with every character other than a letter or digit written as `_`, so the context `eu-shop` reads `LAMPORT_EU_SHOP_EVENTS_TABLE`. A variable sets a declared context's settings but never declares a context.

A table name starts with a lowercase letter or an underscore, holds only lowercase letters, digits, and underscores, and has at most 63 bytes. A context whose name breaks that rule, such as `eu-shop`, needs its tables named.

<a name="migrating-a-context"></a>
### Migrating a context

Add a migration for each declared context, naming it:

```rust
// database/migrations/2026_12_13_000001_create_billing_tables.rs
lamport::migration!("billing");
```

The migration creates the tables the configuration names for that context, on the default connection, which migrations run on. It fails for a context the configuration doesn't declare, and for a context configured on another connection, rather than create its tables where the store won't look. For such a context, write the migration with `lamport::create_context_tables`, running it on that connection.

<a name="conflict-retries"></a>
## Conflict retries

A command appends on condition that nothing its criteria select was appended since it read. When another request appended first, the command runs again, reading what is there now, up to `LAMPORT_CONFLICT_RETRIES` more times. If its condition fails on every run, it fails with a [conflict](commands.md#errors).

Before each rerun the command waits a random time, so that commands that lost to the same append don't all read again at the same moment and lose to the next one together. The first wait is under 5 milliseconds, and the limit doubles with each rerun: 5, 10, 20, and so on. All the waits of one command add up to less than a second, however many reruns you allow. A durable command waits the same way within an attempt, and its worker holds the claim meanwhile.

The default suits a boundary where few of the competing commands append, such as 200 students after a course's last 10 seats: each of them is answered with a seat or with `Full`, and none with a conflict. Where every competing command appends, such as 200 requests that each add to one counter, some still end in a conflict under the default. Raise the setting there, or let the client ask again on `409`. More reruns are safe, and they cost time: a contended request takes longer to answer, and reads the database again on each run.

<a name="append-receipts"></a>
## Append receipts

A command run with an [idempotency key](commands.md#idempotency-keys) leaves a receipt, so a repeat of the request is answered without running the command again. The provider schedules `lamport:prune-receipts` daily, which removes the receipts older than `LAMPORT_RECEIPT_WINDOW` days. So a receipt is kept for at least the window, and at most a day longer; once it is gone, a repeat runs the command again. Keep the window longer than any client retries a request. The task runs with Laravel's scheduler, so run the scheduler as the scheduling guide of Laravel for Rust describes. The memory store keeps its receipts until the process exits.

The same window keeps [finished durable commands](durable-commands.md#finished-commands) in the inbox, since a command's key answers repeats as a receipt does. `lamport:prune-commands` removes them daily.

<a name="input-limits"></a>
## Input limits

A command's fields usually come from a request, so without a limit the client decides how much each event stores and how many index rows it writes. Lamport refuses an event whose payload is longer than `LAMPORT_MAX_PAYLOAD_BYTES` or that has more than `LAMPORT_MAX_TAGS` tags, and the command then appends none of its events. `lamport::submit` refuses a durable command whose payload is too long before it reaches the inbox. Either way the client gets a `422`, with a message such as ``invalid input: the event `StudentSubscribed` has 33 tags, over the limit of 32``.

Laravel has a limit of its own on a [request's body](https://laravel.com/rust/docs/middleware#body-size), 2 MB by default, which applies before your handler runs. Lamport's limits cover payloads and tags, wherever they came from.

The inbox also keeps the values your application added to [Laravel's context](durable-commands.md#what-a-worker-carries-over) with each durable command. Together they have the payload's limit, measured apart from the payload, and `submit` answers `422` when they are over it. Since your application added them, shorten a value that a client can make long, such as a search term or a header, before you add it.

A durable command can be small enough for the inbox and still decide on an event that is too large. The client has its answer by then, so the attempt fails, and after its last attempt the command goes to the [dead letters](durable-commands.md#dead-letters). Validate the fields that could cause this before you submit.

You may change the limits at any time. If you lower them, stored events are still read and commands in the inbox still run, and a command repeated under its [idempotency key](commands.md#idempotency-keys) is still answered from its receipt. A durable command submitted again under its key is checked again, so a repeat that is now too long gets a `422`, though the first submission still runs.

<a name="snapshots"></a>
## Snapshots

A command that declares [snapshots](snapshots.md) writes one once a run folds `LAMPORT_SNAPSHOT_EVERY` events, unless it sets its own threshold. The provider schedules `lamport:prune-snapshots` daily, which removes the snapshots not written within `LAMPORT_SNAPSHOT_WINDOW` days. A snapshot in use is written again as events arrive, so the window only needs to outlast the gaps between a command's runs. The memory store prunes its snapshots too.

<a name="waking-workers"></a>
## Waking workers

On PostgreSQL, each append and each durable command's submission notifies the workers as its transaction commits. A queue worker then runs the processors that read the context, and works its inbox, tens of milliseconds after the commit instead of at its next poll. `lamport:work` does the same for its contexts' inboxes. The three-second polls carry on beside it: they catch up whatever a worker missed while it wasn't listening, and run what comes due with time, such as a command's next attempt.

To hear the notifications, each queue worker and each `lamport:work` process keeps one more connection open, for each database its contexts use. It is built from the context's connection settings: the first write host, or else the connection's own URL, the SSL mode and certificates, and the password provider. If it fails, or goes silent for about a minute, the worker logs the error and polls meanwhile, and opens it again no sooner than five seconds later. A stopping queue worker waits up to a second for it to close.

A connection through a pooler in transaction mode, such as PgBouncer's, can't listen. Point the listening connection at the database server itself with `LAMPORT_LISTEN_URL`, or for a declared context with its own variable, such as `LAMPORT_BILLING_LISTEN_URL`:

```ini
DATABASE_URL=postgres://app:secret@pgbouncer:6432/shop
LAMPORT_LISTEN_URL=postgres://app:secret@db:5432/shop
```

Notifying has a cost. PostgreSQL commits notifying transactions one at a time, on a lock shared by the whole server. With 16 writers appending to 16 contexts, appends were about 20% slower in our measurements; with 16 writers on one context, which take turns anyway, about 5%; with one writer, 2%. If appends matter more to you than how soon read models follow, set `LAMPORT_NOTIFY=false`: nothing is notified, no worker listens, and workers poll every three seconds.

The memory store notifies no one: its events never leave the process.

<a name="checks-at-boot"></a>
## Checks at boot

The application refuses to boot, naming the problem, when:

- a context's name or a table name breaks its rule,
- two tables on one connection have the same name, in one context or two,
- the default context is not declared, such as after changing `default_context` in code,
- a listen URL, such as `LAMPORT_LISTEN_URL`, is not a PostgreSQL URL,
- `LAMPORT_COMMAND_LEASE`, `LAMPORT_COMMAND_MAX_ATTEMPTS`, `LAMPORT_MAX_PAYLOAD_BYTES`, `LAMPORT_MAX_TAGS`, or `LAMPORT_SNAPSHOT_EVERY` is `0`,
- `LAMPORT_STORE=postgres` is set without the `database-postgres` feature, or
- two registered commands have the same name.

The table and listen URL checks apply under the memory store too, so a configuration that would fail on `PostgreSQL` fails in development first.
