# Performance

What Lamport for Laravel costs to run, measured. Each run has a report in `reports/` and its raw
data in `baselines/`.

## Ten million events (2026-12-22)

[The report](reports/2026-12-22-ten-million-events.md). One machine, PostgreSQL 18 with its
default settings, the workbench's courses.

| Measured | Result |
| --- | --- |
| A conditional append | 1.3 ms, 5% slower than on a small context |
| A read of a course of 101 events | 1.3 ms, 33% slower than on a small context |
| A fold of a million events, no snapshot | 6.6 s and 29 MB of memory, in pages of 1,000. 5 s and 1.5 GB before it read in pages |
| A worker catching up | 1,900 events a second |
| A full replay of a read model | 4,250 events a second, 39 minutes |
| Tables and indexes | 785 MB per million events, 560 MB without personal data |
| Two hours of load with a worker | Memory and connections flat over 2.1 million requests, inbox and read model caught up at the end |

## Measuring

`cargo workbench load` fills an empty context with courses and their subscriptions, and
`cargo workbench measure` times appends, reads, and a fold in it. `soak.sh` runs the workbench
under load and samples its memory, its connections, its inbox, and its read model's lag.
`sizes.sql` lists every table and index. The report has the commands of a whole run.

`cargo bench` has two more: commands a second through `lamport::execute`, and a read of 10,000
events with and without personal data.
