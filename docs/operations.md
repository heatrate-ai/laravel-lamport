# Operations

- [Introduction](#introduction)
- [The processes you run](#the-processes-you-run)
    - [Database connections](#database-connections)
    - [Stopping a process](#stopping-a-process)
- [Deploying](#deploying)
    - [Workers first](#workers-first)
    - [Changes that need more than a deployment](#changes-that-need-more-than-a-deployment)
- [Upgrading](#upgrading)
    - [Tables](#tables)
    - [Laravel for Rust](#laravel-for-rust)
- [Backups](#backups)
    - [After a restore](#after-a-restore)
- [What to watch](#what-to-watch)
    - [After a lost connection](#after-a-lost-connection)
- [Limits](#limits)
    - [What was measured](#what-was-measured)
    - [What wasn't](#what-wasnt)
    - [Fixed limits](#fixed-limits)

<a name="introduction"></a>
## Introduction

This guide is for running an application that keeps its events in PostgreSQL: which processes it needs, the order to deploy them in, how to upgrade, what a backup holds and what to do after restoring one, what to watch, and how much the package was measured to carry.

The memory store (`LAMPORT_STORE=memory`) is for development. It loses everything when its process exits, so none of this applies to it.

<a name="the-processes-you-run"></a>
## The processes you run

| Process | Command | What it does for Lamport |
| --- | --- | --- |
| The web server | `laravel serve` | Runs commands inside requests, and accepts durable commands into the inbox |
| Queue workers | `laravel queue:work` | Run the [event processors](processors.md#queue-workers) and work the [inbox](durable-commands.md#queue-workers) of every declared context |
| The scheduler | `schedule:run`, every minute | Runs the four daily pruning tasks |
| Inbox workers, if you want them | `laravel lamport:work` | Work the inbox only, for [more throughput](durable-commands.md#the-lamport-work-command) |

Run at least one queue worker. Without one, read models never change, and durable commands wait in the inbox unless a `lamport:work` process runs. Any number of queue workers and inbox workers may run at once: a command is claimed by one worker at a time, and a processor is run by one worker at a time.

Run the scheduler as the scheduling guide of Laravel for Rust describes. Without it, nothing is pruned, and four tables grow without end:

| Task | Removes | Kept for |
| --- | --- | --- |
| `lamport:prune-receipts` | [Append receipts](configuration.md#append-receipts) | `LAMPORT_RECEIPT_WINDOW` days, 7 by default |
| `lamport:prune-commands` | [Finished durable commands](durable-commands.md#finished-commands) | The same window |
| `lamport:prune-snapshots` | [Snapshots](snapshots.md#pruning) no run has written lately | `LAMPORT_SNAPSHOT_WINDOW` days, 30 by default |
| `lamport:prune-personal` | Personal data [in a database of its own](personal-data.md#a-database-of-its-own) that nothing refers to | An hour |

`laravel schedule:list` shows the four under these names. Each logs how many rows it removed. Events are never pruned.

<a name="database-connections"></a>
### Database connections

Each process keeps a pool of up to 10 connections to each database it uses, which `DB_MAX_CONNECTIONS` changes for the default connection. Each queue worker and each `lamport:work` process keeps one more, to [hear appends and submissions](configuration.md#waking-workers) as they commit, for each database its contexts are on. Add these up across your processes and keep the sum under PostgreSQL's `max_connections`.

A request that finds the pool empty waits for a connection. In our race of 200 requests at once against one process with 10 connections, the slowest answer took about 0.6 seconds.

A pooler in transaction mode, such as PgBouncer's, can't carry the listening connection. Point it at the database server with [`LAMPORT_LISTEN_URL`](configuration.md#waking-workers).

<a name="stopping-a-process"></a>
### Stopping a process

Stop every process with `SIGTERM`. A `lamport:work` process finishes the command it is running and exits. A queue worker stops as Laravel's do, and waits up to a second more for its listening connection to close.

A process that is killed instead loses nothing:

- A durable command it was running is done, with its events appended, or appended nothing: the two commit together. One that appended nothing waits until its lease ends, `LAMPORT_COMMAND_LEASE` seconds, 60 by default, and the next worker runs it.
- A processor's batch it was applying is rolled back with its checkpoint, and the next run applies it again.
- A command inside a request appended all of its events or none, and its client can't tell which. One that sent an [idempotency key](commands.md#idempotency-keys) repeats the request, and gets the first run's answer or a first run.

<a name="deploying"></a>
## Deploying

<a name="workers-first"></a>
### Workers first

Deploy the queue workers and the `lamport:work` processes before the web server, and stop the old ones before the new ones start. A release can add an event that a processor selects, or a durable command. A worker older than the code that appends the one or submits the other handles it wrongly:

| An older worker meets | What it does | How you recover |
| --- | --- | --- |
| An event only the new processor selects | Moves the checkpoint past it, unapplied | [Replay](processors.md#replaying-a-read-model) the processor |
| A durable command it doesn't know | Fails the attempt. After the last, about two and a half minutes later with the defaults, the command is dead | [`lamport:retry`](durable-commands.md#dead-letters) each one, once new workers run |

While no worker runs, durable commands wait in the inbox and read models fall behind. Both catch up when the new workers start, and nothing is lost. A release that adds neither an event to a processor nor a durable command can go out in any order.

To roll a release back, go the other way: the web server first, then the workers. Durable commands the release added that still wait then end in the dead letters, until a version that knows them runs and you retry them.

<a name="changes-that-need-more-than-a-deployment"></a>
### Changes that need more than a deployment

| Change | What it takes |
| --- | --- |
| A processor's criteria select more events, or its read model has a new shape | [Replay it](processors.md#changing-a-processor) after deploying. Until the replay ends, the read model shows only the events applied so far |
| A snapshotted command's state or `evolve` | [Raise the snapshot's version](snapshots.md#changing-the-state). The next run of each command then folds every event it selects |
| A processor parks by another tag, or by none | [Replay it](processors.md#changing-the-tag), if it has parked events |
| A processor's `NAME` | Avoid it: under a new name the [processor](processors.md#changing-a-processor) starts again from the first event, onto the read model the old name built |
| A durable command's `NAME` | Wait until the inbox holds none: a worker finds a waiting [command](durable-commands.md#changing-a-waiting-command) by its name |

<a name="upgrading"></a>
## Upgrading

`UPGRADE.md`, beside this folder, lists what each new version of the package asks of your application. Read the sections between your version and the new one.

<a name="tables"></a>
### Tables

When a version changes Lamport's tables, `UPGRADE.md` gives a migration to add to your application, one for each context. Three rules hold for every such version:

- **Migrate first, then deploy.** The version before keeps working on the upgraded tables, so run the migrations while the old processes still run, then deploy as [above](#workers-first).
- **A migration that has nothing to do changes nothing.** `lamport::migration!()` always creates the newest tables, and an upgrade leaves tables that are already at its version alone. So a new database runs all your migrations in order, as an old one does.
- **An upgrade gives up when it can't lock the table.** Changing a table needs its exclusive lock, which waits for every open read and holds up every append behind it. An upgrade sets a lock timeout, so it fails before appends queue up. Run the migrations again when it does, at a quieter moment.

If new code runs on tables that are older, or on a context that has none, every call to the store fails with an error that names the context:

```text
the database failed: SQLSTATE 42703 (Other; the tables of the context `billing` are missing or older than this version of Lamport: create them with `lamport::migration!`, or add the upgrade that `UPGRADE.md` lists for this version, then run the migrations) (Connection: postgres, SQL: ...)
```

The code is `42703` for a missing column and `42P01` for a missing table.

<a name="laravel-for-rust"></a>
### Laravel for Rust

Each version of the package needs one minor version of Laravel for Rust, which the [installation guide](installation.md#adding-the-package) names. Upgrade both in one change. With two versions that don't match, the application doesn't build, and the errors name two versions of the crate `laravel`.

<a name="backups"></a>
## Backups

A context's tables agree with each other only as they were at one moment: the events, their tags, the head that gives the next position, the inbox, the processors' checkpoints, and the snapshots. Back up the whole database, with `pg_dump` or with a base backup and its write-ahead log. Never restore one of a context's tables without the others.

| Where it is kept | In that backup? |
| --- | --- |
| A read model on the context's connection | Yes, and it comes back in step with its processor's checkpoint |
| A read model on another connection, a search index, a cache | No |
| Personal data, by default | Yes |
| Personal data [in a database of its own](personal-data.md#a-database-of-its-own) | No. It has a backup of its own, which you may keep for a shorter time |

We restored a `pg_dump` of a context with 20,000 events and a read model into a new database. The processor's checkpoint came back at the context's head, the next appends took the positions after it, and a queue worker applied them.

<a name="after-a-restore"></a>
### After a restore

A restore takes the database back to the moment of the backup. The events appended since are gone, and **their positions are used again**, by other events. A failover to a replica that was behind does the same. Before the application takes requests again:

1. **Replay every processor whose read model is not in the restored database.** Its checkpoint went back, but the read model still holds rows from events that no longer exist. [`lamport:replay`](processors.md#replaying-a-read-model) empties it and builds it again.
2. **Rebuild whatever else followed the events:** a search index, a cache, another service that remembers positions.
3. **Erase again everyone erased since the backup.** Their personal data is back, and so is the record of who was erased, as it was then. Keep the erasure requests you receive somewhere a restore of this database doesn't reach.

Nothing else needs repair:

- A durable command that was waiting at the backup waits again, and runs even if it had run since: the events it appended are gone too. One submitted later is gone, and its client's key is free, so a repeat submits it again.
- An append receipt written later is gone with its events, so a repeated request runs its command again.
- Snapshots come back with the events they were folded from.

With personal data in a database of its own, there are two databases to restore, and the order of their moments matters. **Never leave the personal data older than the events.**

| Restored | What you find | Do |
| --- | --- | --- |
| The events, to an earlier moment than the personal data | Personal data of events that are gone, referred to by nothing | Nothing: `lamport:prune-personal` removes it |
| The personal data, to an earlier moment than the events | Events appended since have lost their personal values. They [fail to decode](personal-data.md#reading-personal-data), and so does every command and processor that reads one. Erasures made since are undone | Restore the events to that moment too, or earlier. Then erase again, as in step 3 |

So back up the personal data at least as often as the events, and when you restore both, take the personal data's backup from the later moment.

<a name="what-to-watch"></a>
## What to watch

The [metrics guide](metrics.md) describes each metric. This is when to act on them:

| Watch | Where | Act when | Then |
| --- | --- | --- | --- |
| Commands waiting | `lamport_inbox_depth` | It grows for minutes | Run more `lamport:work` processes, and check the dead letters |
| Dead commands | `laravel lamport:dead-letters` | There is one | Fix the cause, then `lamport:retry` |
| Read models behind | `lamport_processor_lag_events`, `laravel lamport:processors` | It stays above 0 for minutes | Find `an event processor failed` in the log. The processor [stops at that event](processors.md#failed-processors) until it applies |
| Parked events | `lamport_processor_parked_events`, `laravel lamport:parked` | It stays above 0 | Fix the cause, then `lamport:retry-parked` |
| Conflicts | `lamport_append_duration_seconds`, the count with `outcome="conflict"` | The rate rises, or clients get `409` | Narrow the [criteria](commands.md), or raise [`LAMPORT_CONFLICT_RETRIES`](configuration.md#conflict-retries) |
| Failed appends | The same, with `outcome="failed"` | They keep coming | Look at the database first |
| Connections | PostgreSQL's `pg_stat_activity` | The count nears `max_connections` | See [database connections](#database-connections) |
| Disk | The database's size | It nears what the disk holds | Size the next one by the figure [below](#what-was-measured) |

Dead commands have no metric. Check them on a schedule and after each deployment, or record a gauge of your own from `Store::dead_letters`.

For a sense of normal: over two hours at 290 requests a second, with one queue worker, no sample found more than 39 commands waiting or a read model more than 60 events behind, and both were at zero in the first sample after the load stopped.

Lamport logs these as errors:

| Message | Means |
| --- | --- |
| `an event processor failed` | A batch rolled back. The processor tries the same event again on its next run |
| `an event processor failed to apply an event and parked it` | The event is set aside, and the processor went on |
| `working a context's durable commands failed` | A `lamport:work` process failed on one context, usually on its database, and goes on with the others |

A worker logs each command it ran as `worked a durable command`, with `settled=Some(Dead)` for one that used its last attempt. Lamport puts no event's payload and no command's fields in a log line or an error of its own.

<a name="after-a-lost-connection"></a>
### After a lost connection

When a query loses its connection, Laravel runs it once more on a new one, unless it is inside a transaction. Appends, a durable command's attempt, a processor's batch, and an erasure run in transactions, so they are never run twice: they fail, and changed nothing unless the connection broke while they committed. An idempotency key covers that case for a request, and a durable command is marked done in the transaction that appends its events. What Lamport writes outside a transaction is safe to run twice: nothing is applied a second time.

An answer can still mislead, when the database did the work and the connection broke before it said so:

- `lamport:retry` may say that a command isn't dead after making it pending. Run `lamport:dead-letters` to see.
- A pruning task may log fewer rows than it removed.
- A worker may log `settled=None` for a command it rejected or made dead. The command is in that state.

<a name="limits"></a>
## Limits

<a name="what-was-measured"></a>
### What was measured

On a context of ten million events, with the application and PostgreSQL 18 on one machine and the database at its default settings:

| Measured | Result | What to do with it |
| --- | --- | --- |
| An append with a condition | 1.3 ms, 5% slower than on a small context | The context's size doesn't slow appends |
| Appends to one context | Near 800 a second, [however many processes write](metrics.md#append-time-and-conflicts) | Contexts don't wait on each other. Split what needs no shared boundary |
| A command that reads 101 events | 1.3 ms | |
| A command that folds a million events | 6.6 s, in 29 MB of memory | Declare [snapshots](snapshots.md) for a command with a long history. An [erase](personal-data.md#erasing-a-person) deletes a context's snapshots, so expect this once for each command afterwards |
| A queue worker catching up | 1,900 events a second | It applies up to 10,000 events a processor on each run |
| A replay | 4,250 events a second: 39 minutes for ten million | That long, a replayed read model is incomplete. After a long stop, a replay is the quicker way back only if the backlog is more than about half of the context |
| Tables and indexes | 785 MB per million events, 560 MB without personal data | Size the disk by it. The indexes take as much room as the rows |
| Memory over two hours of load | Web server at most 51 MB, queue worker at most 29 MB, neither growing | |

The events were the workbench's: courses and their subscriptions, each subscription with two tags, a short payload, and one personal value. Larger payloads and more tags take more room and time. [The report](https://github.com/heatrate-ai/laravel-lamport/blob/main/perf/README.md) has the method and the raw data.

<a name="what-wasnt"></a>
### What wasn't

- **A network between the application and the database.** Each append and each page of a fold is at least one round trip, so add yours.
- **More than ten million events in a context.** Each context has one events table, which is not partitioned, and the package never deletes or archives an event.
- **Several application processes**, another pool size, or more than two hours of load.
- **A quiet application.** Laravel checks a pooled connection that sat idle for more than a second before using it, which adds a round trip to a request that arrives after a pause.

<a name="fixed-limits"></a>
### Fixed limits

| Limit | Value |
| --- | --- |
| PostgreSQL | 18 or newer, at `READ COMMITTED`, its default [isolation level](configuration.md#the-store) |
| An event's or a durable command's payload | 64 KiB, by [`LAMPORT_MAX_PAYLOAD_BYTES`](configuration.md#input-limits) |
| Tags on one event | 32, by `LAMPORT_MAX_TAGS` |
| All the waits of one command between its reruns | Under a second, [whatever the setting](configuration.md#conflict-retries) |
| A durable command's lease | 60 seconds, by `LAMPORT_COMMAND_LEASE`. Keep it longer than your slowest command |
| Events a fold reads at a time | 1,000 |
| Failed events one processor parks before it stops | 100 |
| Waking workers on each commit | Up to 20% slower appends with many writers, which [`LAMPORT_NOTIFY=false`](configuration.md#waking-workers) trades for read models up to three seconds behind |
