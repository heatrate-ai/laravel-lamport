# Event Processors

- [Introduction](#introduction)
- [Writing processors](#writing-processors)
    - [Reading another context](#reading-another-context)
    - [Changing a processor](#changing-a-processor)
- [Registering processors](#registering-processors)
- [Running processors](#running-processors)
    - [Queue workers](#queue-workers)
    - [Running from code](#running-from-code)
    - [Seeing where processors are](#seeing-where-processors-are)
- [How a batch runs](#how-a-batch-runs)
- [Failed processors](#failed-processors)
- [Parked events](#parked-events)
    - [When to park](#when-to-park)
    - [Retries](#retries)
    - [Seeing and retrying parked events](#seeing-and-retrying-parked-events)
    - [Changing the tag](#changing-the-tag)
- [Replaying a read model](#replaying-a-read-model)
- [The memory store](#the-memory-store)
- [Testing](#testing)

<a name="introduction"></a>
## Introduction

[Commands](commands.md) decide against the events themselves, but pages and API responses usually want the data in another shape: a course's roster, a student's courses, a count. An event processor keeps such a read model, an ordinary table of your application, up to date from the events. It reads the events it selects in order, applies each one to its read model, and remembers how far it got in a checkpoint.

The read model follows the events a few seconds behind. On PostgreSQL, Lamport applies each event to a read model on its context's connection exactly once (see [writing processors](#writing-processors) for other connections), and can empty it and build it again from the first event whenever its shape changes.

<a name="writing-processors"></a>
## Writing processors

A processor implements `lamport::Processor`. Its `NAME` is the key of its checkpoint; `criteria` selects the events it reads, as a [command's criteria](commands.md#writing-commands) do; `apply` applies one event to the read model; and `reset` empties the read model, before a replay builds it again:

```rust
use lamport::{Criterion, Event, EventName, Processor, StoredEvent};
use laravel::db::{self, values};

use crate::events::StudentSubscribed;

pub struct CourseRoster;

impl Processor for CourseRoster {
    const NAME: &'static str = "CourseRoster";

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        Ok(vec![Criterion {
            names: vec![EventName::new(StudentSubscribed::NAME)?],
            tags: Vec::new(),
        }])
    }

    async fn apply(&self, event: &StoredEvent) -> laravel::Result<()> {
        if let Some(subscribed) = event.decode::<StudentSubscribed>()? {
            db::table("course_roster")
                .insert(values! { course: subscribed.course, student: subscribed.student })
                .await?;
        }
        Ok(())
    }

    async fn reset(&self) -> laravel::Result<()> {
        db::table("course_roster").delete().await?;
        Ok(())
    }
}
```

If the read model copies [personal data](personal-data.md#read-models), have the processor select `PersonalDataErased` too, and delete the copy when a person is erased.

`apply` receives the events in position order, the order they were appended. Create the read model's table with a migration of your application, as you would any other table.

Write the read model on the connection of the context the processor reads, the default connection unless [configured](configuration.md#contexts) otherwise. There, what `apply` writes commits in one transaction with the checkpoint, so each event changes the read model exactly once. A read model on another connection is written at least once: a worker that stops after writing it, before the checkpoint commits, leaves the event to be applied again, so applying an event twice must change nothing there.

<a name="reading-another-context"></a>
### Reading another context

A processor reads the default context. To read another [declared context](configuration.md#contexts), set `CONTEXT`:

```rust
impl Processor for Ledger {
    const NAME: &'static str = "Ledger";
    const CONTEXT: Option<&'static str> = Some("billing");

    // ...
}
```

Its checkpoint is kept in that context's checkpoints table, and its read model commits with it when it is on that context's connection.

<a name="changing-a-processor"></a>
### Changing a processor

The checkpoint is kept under the processor's `NAME`, so keep the name once the processor has run. A processor with a new name starts again from the first event, onto the read model the old name built.

The checkpoint moves past every event the criteria did not select. A processor whose criteria now select more events, or whose read model has a new shape, does not see the events it has already passed: [replay it](#replaying-a-read-model) after deploying the change.

<a name="registering-processors"></a>
## Registering processors

Register each processor in your application's services, next to your commands:

```rust
use lamport::RegistersProcessors;

.with_services(|app| {
    app.lamport_processors().add(CourseRoster).add(Ledger);
})
```

Lamport checks the registered processors when the application boots, and refuses to start if a name breaks the [rule for names](events.md#tags), if two processors share a name, or if a processor reads a context the config does not declare.

<a name="running-processors"></a>
## Running processors

<a name="queue-workers"></a>
### Queue workers

On the PostgreSQL store, every queue worker (`queue:work`) of your application also runs the event processors, so an application that runs one needs nothing more. When an append commits, the workers [wake](configuration.md#waking-workers) and run the processors that read its context. Every three seconds, each worker also runs every registered processor until it has caught up: in batches of 100 events, up to 100 batches a processor each time, so a large backlog catches up over a few runs.

Any number of workers may run at once. Each processor is run by one worker at a time; the others skip it until that worker's batch commits, so its events are always applied in order. A processor that another worker is running, or that fails, doesn't stop the others.

<a name="running-from-code"></a>
### Running from code

`lamport::process` runs every registered processor until it has caught up, as a queue worker does, and returns how each one went:

```rust
use lamport::Progress;

for processed in lamport::process().await? {
    if let Progress::Failed { error } = &processed.progress {
        tracing::warn!(processor = %processed.processor, %error, "a processor failed");
    }
}
```

`Progress::Advanced` holds the checkpoint before and after the run, `from` and `to`, how many events were `applied`, and how many the run [`parked`](#parked-events). `Progress::Busy` means another worker was running the processor, and `Progress::Failed` holds the error that stopped it.

<a name="seeing-where-processors-are"></a>
### Seeing where processors are

`lamport:processors` shows every registered processor, or one if you name it:

```shell
laravel lamport:processors
```

Each row has the processor's context, its checkpoint, the context's head, how many events it is behind, the tag it parks by, and how many events it has parked, failed and waiting. Behind counts every event after the checkpoint, whether the processor's criteria select it or not, as the [lag gauge](metrics.md#processor-lag) does, so a processor that has caught up shows 0. The command reads what batches have committed and never waits for one that is running.

From code, `lamport::processors(None)` returns the same, one `ProcessorState` a processor:

```rust
for state in lamport::processors(None).await? {
    tracing::info!(
        processor = %state.processor,
        behind = state.status.behind(),
        failed = state.status.failed,
    );
}
```

On the memory store the command refuses to run, since its own process holds none of what the processors did. Call `lamport::processors` in the process that runs them.

<a name="how-a-batch-runs"></a>
## How a batch runs

A processor's events are applied in batches, each in one transaction on the context's connection:

1. Lamport locks the processor's checkpoint, the position of the first event it has not applied yet. A worker that finds it locked skips the processor.
2. It reads up to 100 selected events from the checkpoint on.
3. It passes them to `apply`, one at a time, in position order.
4. It moves the checkpoint past the last event, or, when fewer than 100 were selected, to the end of the context, so the events the criteria skip are not read again.
5. The transaction commits the read model's writes and the checkpoint together.

Positions become visible in the order their appends commit, so a checkpoint never moves past an event that has yet to appear. A worker that stops partway through a batch commits none of it, and the next run applies the batch again from the checkpoint.

A processor that [parks](#parked-events) differs in two steps. Before reading new events, the batch tries again the parked events that are due, with those waiting behind them, and fills the rest of its 100 with new events. And `apply` runs in a savepoint: if one event fails, Lamport rolls back to it, keeping the lock, and applies the batch again one event at a time, each in a savepoint of its own. The events before and after the failed one then commit, and the failed one's writes are undone. So on PostgreSQL `apply` may run twice for an event in one batch. That changes nothing on the context's connection, but a side effect elsewhere, such as an email, must tolerate it.

> [!NOTE]
> A read model follows the events by tens of milliseconds, or by up to three seconds with `LAMPORT_NOTIFY=false`, but never at once. Code that needs a read model to show what it just appended should read the events, or [run the processors](#running-from-code) itself.

<a name="failed-processors"></a>
## Failed processors

When `apply` returns an error or panics, the batch rolls back: its writes are undone and the checkpoint stays. The processor stops at the failing event, the worker logs the error, and the next run tries the same event again. Lamport never skips an event, since a read model that missed one would be wrong without anyone knowing.

A processor that keeps failing therefore falls behind until you fix the cause, by deploying a fixed processor or repairing the data `apply` depends on. It then catches up on its own. The other processors run meanwhile. [`lamport:processors`](#seeing-where-processors-are) and the [lag gauge](metrics.md#processor-lag) show how far behind it is.

When the read model's rows each belong to one value of a tag, such as a course, one failing event doesn't have to stop the rest: [park](#parked-events) it.

<a name="parked-events"></a>
## Parked events

A processor that names a tag in `PARK_BY` sets a failing event aside, or parks it, instead of stopping. Every later event that shares one of its values of the tag is parked behind it, unapplied, since it may depend on the one that failed. The other events go on:

```rust
impl Processor for CourseRoster {
    const NAME: &'static str = "CourseRoster";
    const PARK_BY: Option<&'static str> = Some("course");

    // ...
}
```

Say `apply` fails on ada's subscription to `rust-101`. That event is parked, and so is every later subscription to `rust-101`, while subscriptions to `go-101` are applied as usual. Once ada's subscription applies, the ones parked behind it are applied in order, before any new events. An event with several values of the tag waits if any of them is held up, and then holds up all of them.

Each failure is logged as an error, with the processor and the event's position, and the checkpoint moves on. `apply` may still fail for good, but nothing is skipped without a trace: the event stays parked, and [listed](#seeing-and-retrying-parked-events), until it applies or you [replay](#replaying-a-read-model) the processor.

<a name="when-to-park"></a>
### When to park

Set `PARK_BY` only if an event changes nothing but the rows of its own values of the tag. A roster, with a row for each course and student, qualifies. A read model that keeps a total over all courses doesn't: while one course's events are parked, the total is wrong, and nothing says so. Leave `PARK_BY` out for such a read model, and the processor stops at a failing event, as [above](#failed-processors).

Parking has limits that stop the processor anyway:

- An event without the tag may depend on anything, so it is never parked. If it fails, the processor stops there. While anything is parked, the processor stops at such an event, and goes on once nothing is parked.
- When 100 failed events are parked, the next failure stops the processor. That many failures usually means an outage or a broken deployment, not bad events, so this stops healthy values of the tag too. Events that only wait behind a failed one don't count.

<a name="retries"></a>
### Retries

A failed event is tried again 10 seconds later, then after 20, 40, and so on, doubling each time up to an hour, with no limit on attempts. Retries follow Laravel's clock, so a test can travel in time to reach them. A retry that succeeds lets the events waiting behind it go next, in order.

<a name="seeing-and-retrying-parked-events"></a>
### Seeing and retrying parked events

`lamport:parked` lists the events each processor failed to apply, or one processor's if you name it:

```shell
laravel lamport:parked CourseRoster
```

Each row has the event's position, name, attempts, next try, how many events wait for it, and the last error. It never shows a payload. Once you have fixed the cause, `lamport:retry-parked` makes every failed event of a processor due at once, rather than at its next try:

```shell
laravel lamport:retry-parked CourseRoster
```

Queue workers try them again on their next run. From code, `lamport::parked(Some("CourseRoster"))` and `lamport::retry_parked("CourseRoster")` do the same. With parking, the checkpoint moves past a failing event, so the [processor lag](metrics.md#processor-lag) stays low. Watch [`lamport_processor_parked_events`](metrics.md#parked-events) instead.

<a name="changing-the-tag"></a>
### Changing the tag

Parked events wait behind values of the tag they were parked by. A processor that has parked events and now parks by another tag, or by none, fails until you replay it, and its error says so. The replay lets go of the parked events and applies every event again, from the first.

<a name="replaying-a-read-model"></a>
## Replaying a read model

To build a read model again from the first event, after changing its shape or criteria or to repair it, run `lamport:replay` with the processor's name:

```shell
laravel lamport:replay CourseRoster
```

In one transaction, Lamport waits for any batch a worker is applying, calls the processor's `reset`, and sets its checkpoint back to the first event. It then applies every selected event, however many there are, and prints how many it applied, such as ``Replayed `CourseRoster`: 2 events applied, up to position 2.`` If a queue worker takes the processor over between batches, the worker finishes the read model instead, and the command says so.

The command exits with status `1` in two cases, and says which:

- `reset` failed. Nothing changed: the read model and the checkpoint are as they were.
- The rebuild failed, at an event `apply` refused or on a database error. The read model was emptied and holds the events applied before the failure, and queue workers [go on from there](#failed-processors) once you fix the cause.

The replay lets go of the events the processor [parked](#parked-events), and applies them again with the rest. One that fails again is parked again, and the command counts it: ``Replayed `CourseRoster`: 2 events applied and 1 parked, up to position 3.``

While the read model is rebuilt, it shows only the events applied so far. From code, `lamport::replay("CourseRoster")` does the same, and returns a `Replayed`: `NotRewound` with the error when the reset failed, or `Rewound` with the processor's `Processed` when the rebuild ran.

<a name="the-memory-store"></a>
## The memory store

The memory store (`LAMPORT_STORE=memory`) runs processors too, from `lamport::process` and `lamport::replay`, but queue workers don't run them: call them yourself, in the process that appends the events. Its events and checkpoints live in that process and are lost when it exits. For the same reason `lamport:replay` refuses the memory store: a console process's memory store holds none of the application's events, so a replay there would only empty the read model.

The memory store has no transactions. A batch that fails keeps its checkpoint, as on PostgreSQL, but what `apply` wrote before the error stays, and the next run applies those events again. What a failed `reset` removed stays removed. A processor that parks gets one event at a time there, and what a failed event wrote stays too.

<a name="testing"></a>
## Testing

In a test, run a processor with `lamport::testing::project`, after the requests that append, and check its read model; `lamport::testing::replay` builds it again from the first event. Both work on the store fake, and both panic if the processor parked an event, naming its position and error. See [testing event processors](testing.md#event-processors).
