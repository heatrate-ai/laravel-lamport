# Ten million events

Run on 2026-12-22, at commit `af1147b` plus the two commands this run added, `load` and `measure`.
The fold missed its bound, was changed to read in pages, and was measured again the same day.

## Summary

| Measured | Bound | Result | |
| --- | --- | --- | --- |
| A conditional append | Within 20% of a small context | 1.33 ms against 1.27 ms, 5% slower | Met |
| A read of a course of 101 events | Within twice a small context | 1.28 ms against 0.96 ms, 33% slower | Met |
| A fold of a million events, no snapshot | Memory stays flat | 1,554 MB at its peak, against 25 MB. 29 MB once it read in pages | Missed, then met |
| A worker catching up | Recorded | 1,900 events a second | |
| A full replay | Recorded | 4,250 events a second, 39 minutes | |
| Tables and indexes | Recorded | 785 MB per million events | |
| Two hours of load with a worker | Memory and connections flat, lag and inbox back to zero | Server at 45 to 51 MB, worker at 21 to 29 MB, 13 to 15 connections. Both at zero when the load stopped | Met |

A context of ten million events appends and reads about as fast as a small one. A command that
folded a million events held them all in memory at once. It now reads them a thousand at a time,
which keeps its memory at 29 MB and makes the fold a third slower.

## Objective

Find what a small database hides before the first release. Each line had its bound set before
the run. A missed bound becomes work in the same phase.

## System under test

Lamport for Laravel on its PostgreSQL store, through the package's workbench: the courses of
`workbench/app`, where a student subscribes to a course. A subscription is an event with two
tags, the course and the student, and the student's email as personal data, kept in a table of
its own. The read model is `CourseRoster`, one row for each subscription.

## Environment

| | |
| --- | --- |
| Machine | Apple M4 Pro, 14 cores, 48 GB, macOS 27.0.1 |
| PostgreSQL | 18.7, the container of `compose.yaml`, in Docker Desktop 29.8.1 with 14 CPUs and 16 GB |
| Build | `cargo build --release --example workbench`, Rust 1.99.0 |
| Client | On the same machine, over the loopback interface |

## Configuration

PostgreSQL ran with the image's settings: `shared_buffers` of 128 MB, `synchronous_commit` on,
`max_wal_size` of 1 GB. The database is 7.5 GB, so most of it is outside the buffers. Lamport and
Laravel ran with their defaults: a pool of ten connections, ten reruns, snapshots every 100
events.

## Workload

`cargo workbench load --events 10000000 --course-size 100 --big 1000000` filled an empty context:

- The course `load-big`, with a million subscriptions.
- 89,108 courses of 100 subscriptions each, and part of one more.
- A million students, so each subscribes about ten times.

The small context that stands for an empty one held 100 courses of 100 subscriptions, 10,100
events. Both databases had `VACUUM (ANALYZE)` run once after the load.

## Method

| Measured | How |
| --- | --- |
| Append | `measure` defines a course of its own on condition that nobody defined it since the context was read. It times the append and not the read before it. 2,000 appends, one after another |
| Read | `measure` reads every event of one loaded course by its tag, as a command that folds them does. 2,000 reads, each of another course, so most find their pages outside the buffers |
| Fold | `measure --fold load-big` runs a command that keeps no snapshots and counts the course's events, under `/usr/bin/time -l` for the peak memory. A fold of a course of 101 events gives the memory to compare with |
| Catching up | A queue worker on the loaded context, its checkpoint sampled every 15 seconds for three minutes |
| Replay | `lamport:replay CourseRoster`, from the first event to the last, under `/usr/bin/time -l` |
| Sizes | `perf/sizes.sql`, after the load and before anything else |
| Soak | `perf/soak.sh 120`: the server and a queue worker on the loaded context, with the read model caught up. Round after round, 200 students race for a course's 10 seats, then 50 students subscribe durably to another. Sampled every 30 seconds |

Append and read ran three rounds, the small context and the large one in turn. The summary gives
the middle round of the three by its median.

## Results

### Append and read

Medians in microseconds, with the 99th percentile in parentheses.

| Round | Append, small | Append, ten million | Read, small | Read, ten million |
| --- | --- | --- | --- | --- |
| 1 | 1,268 (2,330) | 1,325 (2,571) | 959 (2,188) | 1,279 (2,617) |
| 2 | 1,187 (1,659) | 1,258 (2,025) | 831 (1,418) | 1,315 (2,271) |
| 3 | 1,373 (4,228) | 1,350 (1,933) | 1,003 (2,760) | 1,004 (1,918) |

The append is between 2% faster and 6% slower on ten million events. The read is up to 58%
slower while its pages come from outside the buffers, and no slower by the third round.

### Fold

| Course | Events | Time | Peak memory |
| --- | --- | --- | --- |
| `load-0` | 101 | 16 ms | 25 MB |
| `load-big` | 1,000,001 | 5.3 s, then 5.0 s | 1,554 MB, then 1,560 MB |

The fold read every selected event into memory before it folded the first: about 1.5 kB an event.

Reading in pages, each folded before the next is read, on the same database after the soak:

| Course | Events | Page | Time | Peak memory |
| --- | --- | --- | --- | --- |
| `load-0` | 101 | 1,000 | 25 ms | 25 MB |
| `load-big` | 1,000,001 | 1,000 | 7.1 s, then 6.6 s twice | 29 MB |
| `load-big` | 1,000,001 | 10,000 | 6.3 s twice | 57 MB |

The package reads pages of 1,000. A page of 10,000 saves a quarter of a second in a million
events and doubles the memory, past the bound of twice a small fold.

### Catching up and replay

| | Events | Time | Rate | Peak memory |
| --- | --- | --- | --- | --- |
| A worker catching up | 350,001 | 180 s | 1,900 a second | 27 MB |
| A full replay | 9,910,890 | 2,329 s | 4,250 a second | 26 MB |

A worker applies at most 10,000 events in a run and then waits for its next tick, which is why it
goes at less than half the replay's rate. Both apply an event in a savepoint with one insert.

### Sizes

After the load, per million events:

| Relation | MB |
| --- | --- |
| Events | 216 |
| Events' indexes: positions, names, personal references | 115 |
| Tags | 119 |
| Tags' index | 152 |
| Personal data | 116 |
| Personal data's indexes | 67 |
| All | 785 |

The database was 7,852 MB. Without the personal data, its indexes, and the index of the events'
references to it, a million events take 560 MB.

The load itself took 556 seconds, 18,000 events a second in appends of a thousand. The machine
also compiled and ran tests meanwhile, so the figure is a floor.

### Soak

8,284 rounds in two hours: 2.1 million requests, 290 a second, which appended 513,608 events.

| Sampled | Lowest | Highest | First half hour, mean | Last half hour, mean |
| --- | --- | --- | --- | --- |
| The server's memory, MB | 45 | 51 | 48 | 46 |
| The worker's memory, MB | 21 | 29 | 24 | 22 |
| Connections to the database | 13 | 15 | 14 | 14 |
| Commands waiting in the inbox | 0 | 39 | | |
| Events the read model is behind | 0 | 60 | | |

The table leaves out the first sample, taken before the load began. The inbox was empty in 138
of the other 239 and the read model had caught up in 149. Both were at zero in the first sample
after the load stopped.

Afterwards the store agreed with the load:

- Each of the 8,284 courses raced for held its 10 students, and each of the others its 50.
- All 414,200 durable commands were done.
- No event was parked, and no job failed.

## Analysis

- **Appends and reads do not depend on the context's size.** Both go through indexes, and the
  append's check reads only the events its criteria select.
- **The fold's memory grew with the events it read.** A command without snapshots that selected
  a million events needed 1.5 GB for five seconds. A command with snapshots was exposed the same
  way on its first run, and after its snapshot's version changed. Reading and folding in pages
  fixed it with no change to a table, at the cost of a round trip for each thousand events: a
  million now take 6.6 seconds.
- **A read model of ten million events takes 39 minutes to build again.** That is the time a
  changed read model is out of date after a replay starts.
- **Indexes take as much room as the rows.** The tags' index alone is larger than the tags.
- **Two hours of load leak nothing.** Memory and connections ended no higher than they began. No
  sample found the worker more than 39 commands or 60 events behind.

## Threats to validity

- One machine, with the client, the application, and the database on it. A network between them
  adds its round trips to every figure.
- A laptop's disk, and PostgreSQL in Docker Desktop's virtual machine.
- One shape of data: small payloads, two tags an event, personal data on nearly every event.
- Appends and reads ran one after another. Concurrent load is what the soak and the race measure.
- Three rounds. The spread between rounds is as large as the difference between the contexts.
- The paged fold ran after the soak, on 5% more events than the fold it is compared with.
- The soak ran two hours. A leak slower than that would not show.

## How to reproduce

With the server of `compose.yaml` up, and `DATABASE_URL` set to a new database on it:

```bash
cargo build --release --example workbench
```
```bash
target/release/examples/workbench migrate --force
```
```bash
target/release/examples/workbench load --events 10000000 --course-size 100 --big 1000000
```
```bash
target/release/examples/workbench measure --appends 2000 --reads 2000 --courses 89108
```
```bash
/usr/bin/time -l target/release/examples/workbench measure --appends 0 --reads 0 --fold load-big
```
```bash
/usr/bin/time -l target/release/examples/workbench lamport:replay CourseRoster
```
```bash
perf/soak.sh 120 soak.csv
```

For the small context, load `--events 10100` and measure with `--courses 100`.

## Raw data

In `perf/baselines/2026-12-22-ten-million-events/`:

| File | Holds |
| --- | --- |
| `load.txt` | The load's progress and rate |
| `sizes.txt` | Every table and index, in bytes |
| `measure.txt` | The three rounds of appends and reads |
| `fold.txt` | The folds, with their peak memory |
| `fold-in-pages.txt` | The folds once they read in pages |
| `catch-up.csv` | The worker's checkpoint, every 15 seconds |
| `replay.txt` | The replay's time and peak memory |
| `soak.csv` | The soak's samples, every 30 seconds |
