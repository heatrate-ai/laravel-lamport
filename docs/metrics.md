# Metrics

- [Introduction](#introduction)
- [Exporting metrics](#exporting-metrics)
- [The metrics](#the-metrics)
    - [Append time and conflicts](#append-time-and-conflicts)
    - [Inbox depth](#inbox-depth)
    - [Processor lag](#processor-lag)
    - [Parked events](#parked-events)

<a name="introduction"></a>
## Introduction

A [trace](tracing.md) shows where one command spent its time. Metrics show how the whole store behaves over time: how long appends take, how often commands conflict, how many durable commands wait, and how far each event processor is behind.

Lamport records them through the [`metrics`](https://docs.rs/metrics) crate, the standard facade most Rust exporters plug into. Your application chooses the exporter. Until it installs one, recording costs nothing.

<a name="exporting-metrics"></a>
## Exporting metrics

Install a recorder in `main`, before your application runs. With [`metrics-exporter-prometheus`](https://docs.rs/metrics-exporter-prometheus), for example:

```rust
use std::process::ExitCode;

use metrics_exporter_prometheus::PrometheusBuilder;

fn main() -> ExitCode {
    let prometheus = PrometheusBuilder::new()
        .install_recorder()
        .expect("main installs the only metrics recorder");

    app::configure().run()
}
```

`prometheus.render()` returns the metrics in Prometheus's text format, for a route of your own to serve to your scraper. Any other `metrics` exporter, such as one for OpenTelemetry or StatsD, works the same way.

The names are constants in `lamport::metrics`, so dashboards and tests can refer to them:

```rust
use lamport::metrics::INBOX_DEPTH;
```

<a name="the-metrics"></a>
## The metrics

| Metric | Type | Labels |
| --- | --- | --- |
| `lamport_append_duration_seconds` | Histogram | `context`, `outcome` |
| `lamport_inbox_depth` | Gauge | `context` |
| `lamport_processor_lag_events` | Gauge | `context`, `processor` |
| `lamport_processor_parked_events` | Gauge | `context`, `processor` |

Every label takes one of a few values: a context your config declares, a processor you register, or an outcome. None of them holds an event's or a command's data.

<a name="append-time-and-conflicts"></a>
### Append time and conflicts

`lamport_append_duration_seconds` records how long each append took, from the moment Lamport starts it until it returns, by `context` and `outcome`:

| Outcome | Meaning |
| --- | --- |
| `appended` | The events were appended, or a repeated append was answered from its receipt. |
| `conflict` | The append's condition failed: something its command read changed meanwhile. |
| `failed` | Any other error, such as the database failing. |

The histogram's count under `outcome="conflict"` is how many appends conflicted. Each conflict reruns its command, so a rising rate means commands in one consistency boundary are competing; see [commands](commands.md) for how a command's criteria draw that boundary.

On PostgreSQL, an append takes about one commit's flush. One context takes about one append per flush, near 800 a second however many processes write to it, since each append holds the context's head until it commits. Appends to different contexts don't wait on each other.

<a name="inbox-depth"></a>
### Inbox depth

`lamport_inbox_depth` is how many [durable commands](durable-commands.md) wait in a context's inbox: the pending ones, whether they can run now or are waiting out a failed attempt's backoff. Done, rejected, and dead commands don't count.

Counting the inbox costs a query, so Lamport counts each context every 15 seconds. On PostgreSQL, every queue worker counts every declared context in a tick. `lamport:work` counts the contexts it works when it starts and every 15 seconds while it runs. You may count one yourself with `Store::inbox_depth`, which records the gauge too.

A depth that keeps growing means commands arrive faster than your workers run them: run more `lamport:work` processes, or look in `lamport:dead-letters` for a command that keeps failing.

<a name="processor-lag"></a>
### Processor lag

`lamport_processor_lag_events` is how many events an [event processor](processors.md) is behind its context's head: the events after its checkpoint, whether its criteria select them or not. It is 0 once the processor has caught up. It is recorded after each batch the processor applies, and by queue workers for every registered processor every 15 seconds, on PostgreSQL, so the lag of a processor whose batches fail rises as events are appended.

A lag that stays above 0 for minutes means the processor is failing or can't keep up; its errors are in your logs, and [`lamport:processors`](processors.md#seeing-where-processors-are) shows where it is.

<a name="parked-events"></a>
### Parked events

`lamport_processor_parked_events` is how many events a processor that [parks](processors.md#parked-events) has set aside: those it failed to apply, and those waiting behind them. Queue workers count it for every registered processor every 15 seconds, on PostgreSQL. A parked event doesn't hold up the checkpoint, so the lag stays low while this gauge climbs. Alert when it stays above 0, and run `lamport:parked` to see why.
