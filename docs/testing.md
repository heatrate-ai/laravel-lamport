# Testing

- [Introduction](#introduction)
- [Testing a command](#testing-a-command)
- [Faking the store](#faking-the-store)
    - [Given events](#given-events)
    - [Assertions](#assertions)
    - [Durable commands](#durable-commands)
- [Running commands in tests](#running-commands-in-tests)
- [Racing commands](#racing-commands)
- [Event processors](#event-processors)
- [Testing on PostgreSQL](#testing-on-postgresql)

<a name="introduction"></a>
## Introduction

Lamport's test helpers live in `lamport::testing`, behind the `testing` feature. Enable it in your tests only:

```toml
[dev-dependencies]
laravel-lamport = { version = "0.1", features = ["database-postgres", "testing"] }
```

The helpers panic when an expectation fails, as `assert!` does, with a message that lists what was appended instead.

<a name="testing-a-command"></a>
## Testing a command

To test a command's decision on its own, without an application, describe a scenario: the events that exist, the command, and what it should decide.

```rust
use lamport::Events;
use lamport::testing::Scenario;

#[test]
fn a_full_course_refuses_another_student() {
    Scenario::given(
        Events::one(&CourseDefined { course: "rust-101".into(), capacity: 1 })
            .and(&StudentSubscribed { course: "rust-101".into(), student: "ada".into() }),
    )
    .when(Subscribe { course: "rust-101".into(), student: "grace".into() })
    .then_rejected(SubscriptionRefused::Full("rust-101".into()));
}

#[test]
fn a_student_takes_a_free_seat() {
    Scenario::given(Events::one(&CourseDefined { course: "rust-101".into(), capacity: 1 }))
        .when(Subscribe { course: "rust-101".into(), student: "ada".into() })
        .then_appended(Events::one(&StudentSubscribed {
            course: "rust-101".into(),
            student: "ada".into(),
        }));
}
```

The command sees only the given events its criteria select, as it would against the store. So if a decision depends on an event the criteria miss, the test fails rather than passing on an event production would never show the command.

The scenario also checks that each event the command appends is selected by the command's own criteria: otherwise the next run of the command wouldn't see it, which is usually a bug. Where it is intended, such as an event that only other parts of the application react to, call `allow_outside_boundary()` before `when`.

`then_rejected` needs the rejection to implement `PartialEq`. Events and commands need neither `PartialEq` nor `Debug`: the scenario compares events by their stored names, tags, and payloads.

<a name="faking-the-store"></a>
## Faking the store

In a test of the application, such as an HTTP test, call `fake` to swap the event store for an empty one in memory:

```rust
use app::models::User;
use lamport::testing::fake;
use laravel::testing::prelude::*;

#[laravel::test]
async fn a_student_subscribes(app: Application) -> laravel::Result<()> {
    let lamport = fake(&app);
    let user = User::factory().create().await?;

    app.post("/api/courses")
        .json(json!({ "course": "rust-101", "capacity": 2 }))
        .await
        .assert_created();
    app.post("/api/courses/rust-101/subscriptions")
        .acting_as(&user)
        .await
        .assert_created();

    lamport.assert_appended_tagged("student", &user.id.to_string());

    Ok(())
}
```

The fake keeps events for the test alone and needs no tables of Lamport's. Its assertions look at the default context only: events a command appends to [another context](commands.md#running-in-another-context) are kept, but not asserted on. The fake has your application's [input limits](configuration.md#input-limits), so it refuses the same events.

<a name="given-events"></a>
### Given events

To start from events that already exist, append them with `given` before the test acts:

```rust
let lamport = fake(&app);
lamport.given(Events::one(&CourseDefined { course: "rust-101".into(), capacity: 1 }));
```

Given events are not counted as appended, so the assertions see only what the application did.

<a name="assertions"></a>
### Assertions

| Method | Checks that the application appended |
| --- | --- |
| `assert_appended::<E>()` | an `E` |
| `assert_appended_where::<E>(predicate)` | an `E` for which `predicate` returns `true` |
| `assert_appended_tagged(key, value)` | an event tagged `key`=`value` |
| `assert_appended_by::<E>(id)` | an `E` for the user with that id |
| `assert_nothing_appended()` | nothing |

Each returns the fake, so assertions chain. `appended()` returns the appended events themselves, for any other check:

```rust
lamport
    .assert_appended_where::<CourseDefined>(|defined| defined.capacity == 2)
    .assert_appended_tagged("student", &user.id.to_string());
assert_eq!(lamport.appended().len(), 2);
```

`assert_appended_by` checks who sent the request, which an event records when the route has the [`Record` middleware](installation.md#recording-who-sends-a-request):

```rust
lamport.assert_appended_by::<StudentSubscribed>(user.id);
```

It holds for a [durable command](#durable-commands) too, whose events are by the user who submitted it. Each event in `appended()` has the rest of its record, such as the request's id, in `metadata`.

<a name="durable-commands"></a>
### Durable commands

The fake has an inbox too, so a route that submits a [durable command](durable-commands.md) with `lamport::submit` works without a database. Check what was submitted, then work the inbox as a worker would and check what the commands did:

```rust
#[laravel::test]
async fn a_subscription_is_accepted_then_carried_out(app: Application) -> laravel::Result<()> {
    let lamport = fake(&app);
    lamport.given(Events::one(&CourseDefined { course: "rust-101".into(), capacity: 1 }));
    let user = User::factory().create().await?;

    app.post("/api/courses/rust-101/subscriptions")
        .acting_as(&user)
        .header("Idempotency-Key", "req-1")
        .await
        .assert_accepted();
    lamport.assert_submitted_with_key::<Subscribe>("req-1");

    lamport.work().await;

    lamport.assert_appended_tagged("student", &user.id.to_string());

    Ok(())
}
```

| Method | Checks that, in the default context |
| --- | --- |
| `assert_submitted::<C>()` | the application submitted a `C` |
| `assert_submitted_with_key::<C>(key)` | the application submitted a `C` under the idempotency key `key` |
| `assert_dead_lettered::<C>()` | a `C` is dead, with a dead letter |

`work()` runs the default context's available commands until none is left, and returns each attempt as a `Worked`; `submitted()` returns every submitted command with its status and attempts. A command whose attempt fails waits its backoff before it is available again, by Laravel's clock, as on PostgreSQL. To see one reach the dead letters, travel in time between calls to `work()`, or give the test application `LAMPORT_COMMAND_MAX_ATTEMPTS=1`, so its first failure makes it dead.

<a name="running-commands-in-tests"></a>
## Running commands in tests

To run a command against the application's store without a route, use `lamport_command` from the `RunsCommands` trait:

```rust
use lamport::testing::RunsCommands;

app.lamport_command(Subscribe { course: "rust-101".into(), student: "ada".into() })
    .await
    .assert_succeeded();
app.lamport_command(Subscribe { course: "rust-101".into(), student: "ada".into() })
    .await
    .assert_rejected(&SubscriptionRefused::AlreadySubscribed {
        course: "rust-101".into(),
        student: "ada".into(),
    });
```

The run takes `.context(name)` and `.idempotency_key(key)` as `lamport::execute` does, and its result offers `assert_succeeded`, `assert_rejected`, `assert_deduplicated`, and `result()` for the `Result` itself.

<a name="racing-commands"></a>
## Racing commands

A rule such as a course's capacity must hold when requests race. `concurrently` awaits HTTP requests, or command runs, together and returns their responses in order:

```rust
use lamport::testing::concurrently;

let users = User::factory().count(3).create().await?;
let responses = concurrently(users.iter().map(|user| {
    app.post("/api/courses/rust-101/subscriptions").acting_as(user)
}))
.await;

let subscribed = responses.iter().filter(|response| response.status() == 201).count();
assert_eq!(subscribed, 1);
```

The runs interleave at each await, so a run's condition fails when another appended between its read and its append, and the command runs again, as with racing requests in production. On a test database from `refresh_database`, every run shares the test's one connection, so they never wait on each other's locks in `PostgreSQL`; the next section shows how to race at the database.

<a name="event-processors"></a>
## Event processors

Queue workers run [event processors](processors.md) in the background. In a test, run a registered processor yourself with `project`, after the requests or commands that append, and then check its read model:

```rust
app.post("/courses/rust-101/subscriptions")
    .acting_as(&user)
    .await
    .assert_created();

lamport::testing::project::<CourseRoster>().await;

app.get("/courses/rust-101/roster")
    .await
    .assert_exact_json(json!([user.id.to_string()]));
```

`project::<P>()` applies every event after the processor's checkpoint, however many there are, and returns its `Processed`. `replay::<P>()` empties the read model with the processor's `reset` and builds it again from the first event, as `lamport:replay` does. Both work on the application's store, the fake included, and panic if the processor is not registered or fails.

They also panic if the processor [parked](processors.md#parked-events) an event, naming its position and error. With parking, a failing event no longer stops the processor, so a test of a broken `apply` would otherwise pass. To test the parking itself, call `lamport::process()` instead, which returns how many events each run parked, and read them with `lamport::parked`. A parked event is tried again by Laravel's clock, so travel past its next try before the next run:

```rust
lamport::process().await?;
assert_eq!(lamport::parked(Some("CourseRoster")).await?[0].failures.len(), 1);

// Fix the cause, then reach the retry, 10 seconds after the failure.
app.travel_to(now + Duration::from_secs(10));
lamport::process().await?;

lamport::testing::project::<CourseRoster>().await;
```

The memory store has no transactions. A batch that fails there keeps its checkpoint, but what the processor wrote before failing stays, and the next run applies those events again. To test that a failed batch leaves the read model as it was, test on PostgreSQL.

<a name="testing-on-postgresql"></a>
## Testing on PostgreSQL

Tests that don't fake the store keep events in `PostgreSQL`, and need Lamport's [migration](installation.md#creating-the-tables) in your application's migrations. With Laravel's `refresh_database`, each test borrows a test database and runs in a transaction that rolls back, so events never outlive the test.

A test that races requests at the database needs its appends to commit: inside one test's transaction, the racing runs share one connection and can't contend for `PostgreSQL`'s locks as they would in production. Give that test an application whose Lamport context is on a connection that commits, to a database of its own, and create and drop the context's tables in the test with `lamport::create_context_tables` and `lamport::drop_context_tables`.

That application must not use `refresh_database`. Lamport's migration creates the tables the configuration names, so a test application that names other tables would build a shared test database with those tables in place of the usual ones, and other tests that borrow it would miss theirs.

A suite can run on both stores by faking only when asked to:

```rust
/// Fakes Lamport's store, unless the tests run with `LAMPORT_STORE=postgres`.
fn lamport(app: &Application) -> Option<StoreFake> {
    let on_postgres = std::env::var("LAMPORT_STORE").is_ok_and(|store| store == "postgres");
    (!on_postgres).then(|| fake(app))
}
```

Tests written this way check statuses and responses, which hold on both stores, and use the fake's assertions only when they have one.
