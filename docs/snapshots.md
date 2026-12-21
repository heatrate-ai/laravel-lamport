# Snapshots

- [Introduction](#introduction)
- [Declaring snapshots](#declaring-snapshots)
- [When a snapshot is written](#when-a-snapshot-is-written)
- [Changing the state](#changing-the-state)
- [Where snapshots are kept](#where-snapshots-are-kept)
- [Pruning](#pruning)
- [Tracing](#tracing)

<a name="introduction"></a>
## Introduction

Each time a [command](commands.md) runs, it folds every event its criteria select. A course with ten thousand subscriptions means ten thousand events to fold before each new one. A snapshot keeps the folded state, so the next run starts from it and folds only the events appended since.

On PostgreSQL, a command over 10,000 events took 17.4 ms without a snapshot and 1.2 ms from one in our measurements. Over 10 events, both took 0.8 ms: the snapshot comes back in the same statement as the events, so it costs nothing on a short history.

As long as you [raise the version](#changing-the-state) when the state changes, a snapshot never changes a decision. The command decides on the same state it would have folded from the first event, and its append still fails if an event its criteria select was appended since the read.

<a name="declaring-snapshots"></a>
## Declaring snapshots

A command opts in by returning `Snapshots` from `Decider::snapshots`. Its state must implement `serde`'s `Serialize` and `Deserialize`, since a snapshot keeps it as JSON:

```rust
use lamport::Snapshots;
use serde::{Deserialize, Serialize};

#[derive(Default, Serialize, Deserialize)]
pub struct Seats {
    capacity: Option<u32>,
    students: Vec<String>,
}

impl Decider for Subscribe {
    // ...

    fn snapshots() -> Option<Snapshots<Seats>> {
        Some(Snapshots::version(1))
    }
}
```

Nothing else changes: the command runs with `lamport::execute` or `lamport::submit`, as before, and durable commands start from their snapshots too.

Each set of criteria has a snapshot of its own. `Subscribe` for `rust-101` and `Subscribe` for `go-101` select different events, so they keep different snapshots. Fields the criteria don't use, such as the student, share one.

`evolve` must depend on the events alone. A snapshot keeps what `evolve` returned, so one that reads the clock, the configuration, or the command's other fields would keep a state that the next run can't trust.

<a name="when-a-snapshot-is-written"></a>
## When a snapshot is written

A run that folds at least `LAMPORT_SNAPSHOT_EVERY` events, 100 by default, writes a snapshot of its state once it has decided. A command whose state is costly to fold may ask for one sooner, or later, whatever the setting:

```rust
fn snapshots() -> Option<Snapshots<Seats>> {
    Some(Snapshots::version(1).after(20))
}
```

A snapshot is written whatever the command decided, a rejection included, since the events it folded are the same. A durable command's snapshot is written in its attempt's transaction on PostgreSQL, though, so an attempt that is rejected or fails keeps none.

Writing a snapshot never fails a command. If the write fails, or the state doesn't serialize, Lamport logs a warning and the command's result stands.

<a name="changing-the-state"></a>
## Changing the state

Raise the version whenever the state's fields change, or `evolve` folds the same events into something else:

```rust
Some(Snapshots::version(2))
```

The next run ignores the snapshots of version 1, folds every event once, and writes one of version 2. The old snapshots are [pruned](#pruning) later.

Never keep the version across such a change. An old snapshot usually still decodes: serde skips a removed field, and fills an added `Option` field, or one marked `#[serde(default)]`, with its default. The command then folds on from a state that misses what the earlier events said, and decides on it. After a change to `evolve`, the old state decodes as it is, so the command decides on what the old `evolve` folded.

Only a snapshot that no longer decodes, such as one missing a field the state requires, is ignored, with a warning in the log, and every event is folded again. Treat that as a fallback, not as a reason to skip the version.

<a name="where-snapshots-are-kept"></a>
## Where snapshots are kept

On PostgreSQL, each context keeps its snapshots in a table beside its events, `<context>_snapshots` by default, on the context's connection. `LAMPORT_SNAPSHOTS_TABLE` names it for the default context, and `LAMPORT_<CONTEXT>_SNAPSHOTS_TABLE` for a declared one. The context's [migration](configuration.md#migrating-a-context) creates it.

A row holds the command's name, the version, the criteria, the position the snapshot was folded up to, the state as JSON, and when it was written. The state holds whatever the events told the command, so it may hold [personal data](personal-data.md): erasing a person deletes every snapshot of each context that held some of theirs. A `Personal<T>` in the state is kept as an array, `["ada@example.com"]`, or `[]` once it was erased. The criteria are JSON too, so you can find a course's snapshots by its tag:

```sql
SELECT command, version, head, written_at
FROM lamport_snapshots
WHERE criteria @> '[{"tags": [["course", "rust-101"]]}]';
```

Deleting rows is always safe. A command without its snapshot folds every event, and writes a new one.

The memory store keeps snapshots in the application's process, beside its events.

<a name="pruning"></a>
## Pruning

The provider schedules `lamport:prune-snapshots` daily. It removes, from every context, the snapshots not written within `LAMPORT_SNAPSHOT_WINDOW` days, 30 by default. A snapshot in use is written again as its command folds new events, so pruning removes those of commands that no longer run, of old versions, and of criteria nobody asks about anymore. The task runs with Laravel's scheduler, as [append receipts' pruning](configuration.md#append-receipts) does.

<a name="tracing"></a>
## Tracing

The span of a command, `lamport.execute`, says how its run started, as `snapshot`:

| Value | Meaning |
| --- | --- |
| `none` | The command declares no snapshots |
| `hit` | Started from a snapshot |
| `miss` | No snapshot of this version and criteria yet |
| `ignored` | A snapshot whose state no longer decodes |

`folded` is how many events the run folded. From a snapshot, it stays below the command's threshold, since a run that reaches it writes a new snapshot; if those runs are still slow, lower the threshold with `after`. See [tracing](tracing.md) to export spans.
