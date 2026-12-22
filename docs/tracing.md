# Tracing

- [Introduction](#introduction)
- [Enabling tracing](#enabling-tracing)
- [What's traced](#whats-traced)
    - [Durable commands](#durable-commands)
    - [Failures](#failures)
    - [Idle workers](#idle-workers)
- [The trace of an event](#the-trace-of-an-event)
    - [Sampling](#sampling)
    - [Trusting a trace id](#trusting-a-trace-id)

<a name="introduction"></a>
## Introduction

A trace shows where a request spent its time: in the handler, in a command, in each database query. Laravel [exports traces](https://laravel.com/rust/docs/tracing) with [OpenTelemetry](https://opentelemetry.io), and Lamport adds its commands and event processors to them.

Each event also records the trace it was appended in, so you can go from an event to the request that caused it in your tracing tool.

<a name="enabling-tracing"></a>
## Enabling tracing

Add the `opentelemetry` feature to `laravel-lamport` in your `Cargo.toml`. It turns on the feature of the same name in `laravel-rust`:

```toml
[dependencies]
laravel-lamport = { version = "0.1", features = ["database-postgres", "opentelemetry"] }
```

Then tell Laravel where to send traces, in your `.env`:

```ini
OTEL_SERVICE_NAME=courses
OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4318
```

Lamport has no settings of its own for tracing. Laravel's `OTEL_*` variables decide whether traces are exported, where to, and how many.

If you turned the feature on for `laravel-rust` only, commands still appear in your traces, but events don't record their trace, a durable command doesn't continue its request's trace, and idle workers export their polling.

<a name="whats-traced"></a>
## What's traced

| Work | Span |
| --- | --- |
| A command run by `lamport::execute`, or in a worker's attempt | `lamport.execute` |
| A read or an append by the store | `lamport.read`, `lamport.append` |
| A durable command's submission | `lamport.submit` |
| An erase of a person's [personal data](personal-data.md) | `lamport.erase` |
| Each attempt at a durable command | The command's name, such as `Subscribe` |
| Each batch of events a processor applies | The processor's name, such as `CourseRoster` |

The span of a command records whether it started from a [snapshot](snapshots.md#tracing), as `snapshot`, and how many events it folded, as `folded`. A command reads its events a thousand at a time, so a run that folds more has a `lamport.read` for each page after the first.

The span of an erase records the key of the person's tag, such as `student`, as `subject`, and how many events and durable commands lost data, as `erased`. It never says who was erased.

Laravel's own spans appear among them: each query is beneath the span that made it. A command that conflicts and runs again shows a read and an append for each run.

Spans carry names, contexts, and counts. They never carry an event's payload or a command's fields.

<a name="durable-commands"></a>
### Durable commands

A [durable command](durable-commands.md) runs after its request was answered, often on another server. Its attempts still belong to the request's trace: the inbox keeps the trace with the command, and each attempt is a span beneath the request's, as with Laravel's queued jobs.

An attempt's span has the attributes Laravel gives a job's. `messaging.system` is `lamport`, `messaging.destination.name` is the context, `messaging.message.id` is the command's id in the inbox, and `attempt` counts from 1.

<a name="failures"></a>
### Failures

An attempt that fails marks its span as failed, and `error.type` says what kind of failure it was: `conflict`, `invalid`, `storage`, `internal`, `unsupported`, or `lease_lost`. The error's message isn't exported, since it could quote the command. `lamport:work` prints it, and the [dead letter](durable-commands.md#dead-letters) keeps the last one.

A rejected command doesn't fail its span. It ran, and its answer was no, as with a request answered with a `422`.

A processor's batch that fails marks its span as failed without the error's message. The message goes to your log.

<a name="idle-workers"></a>
### Idle workers

Workers look for work every few seconds, so tracing that would bury your requests. Lamport doesn't export how a worker claims commands, how the inbox is counted, or how a processor finds that it has caught up.

Laravel exports a span for each [tick](https://laravel.com/rust/docs/tasks#ticks), which Lamport can't turn off. A queue worker therefore exports the empty spans `lamport:work`, `lamport:process`, and `lamport:measure`, and on PostgreSQL a `lamport:wake` span each time it wakes, or every 30 seconds while nothing happens. If they bother you, filter them out in your collector. The `lamport:work` command isn't a tick, so it exports nothing while it waits.

<a name="the-trace-of-an-event"></a>
## The trace of an event

The [metadata](events.md#who-did-what) of an event has the span that appended it, as a W3C `traceparent`:

```rust
if let Some(trace) = &event.metadata.trace {
    // 00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01
    println!("{trace}");
}
```

The second part is the trace's id, which you can search for in your tracing tool. The third is the span's, and the last says whether the trace was sampled.

Events keep their trace for as long as they're stored, while a tracing tool deletes traces after days or weeks. For older events, use the request's id in `metadata.correlation` and your logs.

An event has no trace if the feature is off, if Laravel exports no traces, or if your code appended it with `Store::append` and gave it none. Turning tracing on later needs no migration, since the column is there from the start.

<a name="sampling"></a>
### Sampling

On a busy application you may [export only some traces](https://laravel.com/rust/docs/tracing#sampling). An event records its trace either way, and the last part of it is `00` when the trace wasn't sampled, so you won't find that one in your tracing tool. With Laravel's default sampler, the attempts of a durable command follow the choice made for their request.

<a name="trusting-a-trace-id"></a>
### Trusting a trace id

A client that sends a `traceparent` header chooses the trace's id, and can send the same one with every request. Treat the id as a hint for finding a trace: don't use it to tell requests apart, and don't decide anything on it.

If your application serves clients you don't trust, have Laravel start a trace of its own for each request:

```rust
Application::configure()
    .with_logging(|logging, _| {
        logging.continue_incoming_traces(false);
    })
```
