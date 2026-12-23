# Commands

- [Introduction](#introduction)
- [Writing commands](#writing-commands)
    - [Criteria](#criteria)
    - [Evolving the state](#evolving-the-state)
    - [Deciding](#deciding)
    - [Deciding on who's asking](#deciding-on-whos-asking)
- [Registering commands](#registering-commands)
- [Running commands](#running-commands)
    - [Running in another context](#running-in-another-context)
    - [Idempotency keys](#idempotency-keys)
    - [Running now or later](#running-now-or-later)
- [Errors](#errors)
- [Concurrency](#concurrency)

<a name="introduction"></a>
## Introduction

A command decides what happens next, given what has happened so far. To run one, Lamport:

1. reads the events the command's criteria select,
2. folds them, in position order, into the command's state,
3. asks the command to decide, which returns the events to append or a rejection, and
4. appends those events on condition that no event the criteria select was appended since the read.

There are no aggregates. The criteria are the consistency boundary: two commands conflict only if one appends an event the other's criteria select.

A run reads its events a thousand at a time and folds each thousand before it reads the next. Its memory is a page of events and the state, however many events the criteria select, and the state must be `Send`, since the run holds it while it waits for a page. Events appended after the first page was read are left out: the append's condition finds them, and the command runs again.

A long fold still takes time, about 7 seconds for a million events in our measurements. A command whose criteria select many events can keep a [snapshot](snapshots.md) of its state, and fold only the events since.

<a name="writing-commands"></a>
## Writing commands

A command is a struct marked `#[lamport::command]`, and it decides for itself: it implements `lamport::Decider`, which says which events it reads, how it folds them into a state, and what it decides. Keep them in `src/commands/`. This command subscribes a student to a course that exists, has a seat left, and doesn't have the student already:

```rust
use lamport::{Decider, Criterion, Event, EventName, Events, StoredEvent, Tag};

use crate::events::{CourseDefined, StudentSubscribed};

#[lamport::command]
pub struct Subscribe {
    pub course: String,
    pub student: String,
}

#[derive(Default)]
pub struct Seats {
    capacity: Option<u32>,
    students: Vec<String>,
}

#[derive(Debug, PartialEq, thiserror::Error)]
pub enum SubscriptionRefused {
    #[error("there is no course {0}")]
    NoCourse(String),
    #[error("the course {0} is full")]
    Full(String),
    #[error("{student} is already subscribed to {course}")]
    AlreadySubscribed { course: String, student: String },
}

impl Decider for Subscribe {
    const NAME: &'static str = "Subscribe";
    type State = Seats;
    type Rejection = SubscriptionRefused;

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        Ok(vec![Criterion {
            names: vec![
                EventName::new(CourseDefined::NAME)?,
                EventName::new(StudentSubscribed::NAME)?,
            ],
            tags: vec![Tag::new("course", &self.course)?],
        }])
    }

    fn evolve(&self, mut seats: Seats, event: &StoredEvent) -> lamport::Result<Seats> {
        if let Some(defined) = event.decode::<CourseDefined>()? {
            seats.capacity = Some(defined.capacity);
        }
        if let Some(subscribed) = event.decode::<StudentSubscribed>()? {
            seats.students.push(subscribed.student);
        }
        Ok(seats)
    }

    fn decide(&self, seats: &Seats) -> Result<Events, SubscriptionRefused> {
        let Some(capacity) = seats.capacity else {
            return Err(SubscriptionRefused::NoCourse(self.course.clone()));
        };
        if seats.students.contains(&self.student) {
            return Err(SubscriptionRefused::AlreadySubscribed {
                course: self.course.clone(),
                student: self.student.clone(),
            });
        }
        if seats.students.len() >= capacity as usize {
            return Err(SubscriptionRefused::Full(self.course.clone()));
        }
        Ok(Events::one(&StudentSubscribed {
            course: self.course.clone(),
            student: self.student.clone(),
        }))
    }
}
```

`#[lamport::command]` derives `Debug`, `Clone`, and `lamport::Command`, which writes the command's fields as JSON, one key per field, as [`#[lamport::event]`](events.md#defining-events) does for an event. So any command marked with it can also be registered as [durable](durable-commands.md), and each field's type needs serde's `Serialize` and `Deserialize`. Add other derives below it; deriving one of those three beside it is a compile error. A command whose fields can't be stored, such as one holding a service handle, leaves the attribute out: implementing `lamport::Decider` is all `lamport::execute` needs.

`NAME` identifies the command in logs, and two registered commands may not share one. `Rejection` is the type `decide` refuses with. Its `Display` output is the message the client sees, so write it for them.

The example derives `Display` with the [thiserror](https://docs.rs/thiserror) crate, which new Laravel applications include: `#[error("...")]` is a variant's message, and it can name the variant's fields. `PartialEq` is for tests, which [compare rejections](testing.md#testing-a-command). A rejection is always answered with `422`, so `#[status(..)]` on one has no effect.

<a name="criteria"></a>
### Criteria

`criteria` returns the events the decision depends on. A `Criterion` selects the events that carry all of its `tags` and have one of its `names`; with no names, it selects events of any name. A list of criteria selects the events any one of them selects. `Subscribe` selects the course's definition and its subscriptions, and nothing else, so subscriptions to other courses never conflict with it.

Select everything the decision reads and no more. An event the criteria leave out can't influence the decision, and the append's condition doesn't guard against it. An event selected without need only makes the command conflict more often.

<a name="evolving-the-state"></a>
### Evolving the state

The state starts as `State::default()`, and `evolve` is called with each selected event in position order, returning the state updated with it. Keep only what `decide` needs. A command whose decision needs one fact may use a `bool` as its state:

```rust
type State = bool;

fn evolve(&self, _defined: bool, _event: &StoredEvent) -> lamport::Result<bool> {
    Ok(true)
}
```

<a name="deciding"></a>
### Deciding

`decide` returns the events to append, or a rejection. Build the events with `Events::one(&event)`, and add more with `.and(&event)`; they are appended together, in that order. A command may also decide that nothing needs to happen, with `Events::default()`, in which case it appends nothing and succeeds.

`decide` doesn't read the database, the clock, or anything else: everything it decides on comes from the state. Give the command any outside values, such as the current time, as fields when you create it.

<a name="deciding-on-whos-asking"></a>
### Deciding on who's asking

When the decision depends on the user, give the command a field for them. Suppose `CourseDefined` records its teacher's id in a `teacher: i64` field, and only that teacher may change the number of seats:

```rust
use lamport::{Criterion, Decider, Event, EventName, Events, StoredEvent, Tag};

use crate::events::{CapacityChanged, CourseDefined};

#[lamport::command]
pub struct ChangeCapacity {
    pub course: String,
    pub capacity: u32,
    pub by: i64,
}

#[derive(Debug, PartialEq, thiserror::Error)]
pub enum ChangeRefused {
    #[error("there is no course {0}")]
    NoCourse(String),
    #[error("only the teacher of {0} can change its seats")]
    NotTheTeacher(String),
}

impl Decider for ChangeCapacity {
    const NAME: &'static str = "ChangeCapacity";
    type State = Option<i64>;
    type Rejection = ChangeRefused;

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        Ok(vec![Criterion {
            names: vec![EventName::new(CourseDefined::NAME)?],
            tags: vec![Tag::new("course", &self.course)?],
        }])
    }

    fn evolve(&self, teacher: Option<i64>, event: &StoredEvent) -> lamport::Result<Option<i64>> {
        Ok(event.decode::<CourseDefined>()?.map(|defined| defined.teacher).or(teacher))
    }

    fn decide(&self, teacher: &Option<i64>) -> Result<Events, ChangeRefused> {
        match teacher {
            None => Err(ChangeRefused::NoCourse(self.course.clone())),
            Some(teacher) if *teacher != self.by => Err(ChangeRefused::NotTheTeacher(self.course.clone())),
            Some(_) => Ok(Events::one(&CapacityChanged {
                course: self.course.clone(),
                capacity: self.capacity,
            })),
        }
    }
}
```

Fill the field from your guard, never from the request's body, where a client can write anyone's id. A rejection is answered with `422`. To answer this one with `403`, match on it:

```rust
use lamport::CommandError;
use laravel::prelude::*;

pub async fn change_capacity(
    Authenticated(user): Authenticated<User>,
    Params(course): Params<String>,
    Valid(input): Valid<NewCapacity>,
) -> laravel::Result<StatusCode> {
    let command = ChangeCapacity { course, capacity: input.capacity, by: user.id };

    match lamport::execute(command).await {
        Ok(_) => Ok(StatusCode::NO_CONTENT),
        Err(CommandError::Rejected(refused @ ChangeRefused::NotTheTeacher(_))) => {
            laravel::abort!(403, "{refused}")
        }
        Err(error) => Err(error.into()),
    }
}
```

A [durable command](durable-commands.md) stores the field with the others, so the worker decides on the user who submitted it. In a test, set the field to whichever user you need.

A rule that needs no events, such as "only teachers define courses", belongs in a policy, which the handler checks before it runs the command. The authorization guide of Laravel for Rust describes them.

Don't decide on `lamport::actor()`. It is untyped text, there to keep [idempotency keys](#idempotency-keys) apart, and it is `None` on a route that doesn't record its user.

<a name="registering-commands"></a>
## Registering commands

Register each command in `src/app.rs`, with `lamport_commands`:

```rust
use lamport::RegistersCommands;

Application::configure()
    .with_services(|app| {
        app.lamport_commands().add::<DefineCourse>().add::<Subscribe>();
    })
```

The application refuses to boot if two registered commands share a `NAME`.

A [durable command](durable-commands.md), one submitted to the inbox with `lamport::submit` and run later by a worker, is registered with `add_command` instead, which needs the `lamport::Command` that `#[lamport::command]` derives: the inbox keeps its fields as JSON, and the worker runs it by its `NAME`.

<a name="running-commands"></a>
## Running commands

Run a command with `lamport::execute`, from a handler or anywhere else inside the application's context. Awaited outside it, such as in a task spawned with `tokio::spawn`, the run fails:

```rust
use laravel::prelude::*;
use serde_json::{Value, json};

use crate::models::User;

pub async fn subscribe(
    Authenticated(user): Authenticated<User>,
    Params(course): Params<String>,
) -> laravel::Result<(StatusCode, Json<Value>)> {
    let student = user.id.to_string();
    lamport::execute(Subscribe {
        course: course.clone(),
        student: student.clone(),
    })
    .await?;

    Ok((StatusCode::CREATED, Json(json!({ "course": course, "student": student }))))
}
```

`execute` returns an `Executed`, which holds the positions of the events appended (`appended.first` up to, but not including, `appended.next`) and whether the run was [deduplicated](#idempotency-keys).

<a name="running-in-another-context"></a>
### Running in another context

A command runs in the default context. To run it in another [declared context](configuration.md#declaring-contexts), name it:

```rust
lamport::execute(ChargeInvoice { invoice }).context("billing").await?;
```

A context the configuration doesn't declare fails the command.

<a name="idempotency-keys"></a>
### Idempotency keys

A client that retries a request after a timeout can't tell whether the first attempt went through. Give the run an idempotency key that names the request, such as the value of an `Idempotency-Key` header:

```rust
lamport::execute(command).idempotency_key(key).await?;
```

The first run under a key leaves a receipt, even if the command decided nothing. A later run under the same key is answered from the receipt, with the same positions, without running the command again, and `executed.deduplicated` is `true`. A run that was rejected leaves no receipt, so a retry after a rejection decides again. A retry that races the original, while it is still running, is answered from the original's receipt too. Receipts are kept for at least the [receipt window](configuration.md#append-receipts), until the daily pruning after it.

A key belongs to the user who sends it, so two users who send the same key each run their own command. Lamport knows the user on routes with the [`Record` middleware](installation.md#recording-who-sends-a-request).

Guests share their keys, on a route that [records them as anonymous](installation.md#recording-who-sends-a-request), because Lamport can't tell them apart: a guest who sends a key another guest has used gets that guest's answer, and their own command doesn't run. Have their clients make up a random key for each request, such as a UUID, and not a guessable one, such as an email address or a counter.

<a name="running-now-or-later"></a>
### Running now or later

`lamport::execute` runs the command while the request waits, so the response carries the outcome. [`lamport::submit`](durable-commands.md#submitting-commands) puts the command in the context's inbox and answers at once, and a worker runs it later. Pick one for each endpoint, by whether its client needs the outcome in the response:

| | `lamport::execute` | `lamport::submit` |
| --- | --- | --- |
| Runs the command | Now, while the request waits | Later, in a worker |
| Returns | `Executed`, with the positions appended | `Submitted`, with the command's id and status |
| A rejection | Reaches the client as `422` | Marks the command `rejected` |
| Usual response | `201 Created` | `202 Accepted` |
| Needs | `lamport::Decider` | `lamport::Command`, registered with `add_command`, and an idempotency key |

Use `execute` when the client acts on the answer, such as a refusal it shows the user. Use `submit` when accepting the request is enough: the client learns how it ended by repeating the request under the same key, which answers with the command's status. A command registered with `add_command` can be run either way, so one handler may [submit when the client sends a key](durable-commands.md#submitting-commands) and execute when it doesn't.

<a name="errors"></a>
## Errors

`execute` fails with a `lamport::CommandError`:

| Variant | Meaning | HTTP status |
| --- | --- | --- |
| `Rejected(rejection)` | `decide` refused | `422` |
| `Invalid(error)` | The command's criteria, its events, or its idempotency key broke the [rule for names](events.md#tags), such as a tag value with a control character, or an event is over the [input limits](configuration.md#input-limits) | `422` |
| `Conflict { attempts }` | Other appends changed the selected events on every run | `409` |
| `Failed(error)` | The store failed, a stored event didn't decode, the context isn't declared, or the run was awaited outside the application | `500` |

A `CommandError` converts into `laravel::Error` with that status, so `?` in a handler answers the client. In a JSON response, the message is the rejection's `Display` output, such as `{"message": "the course rust-101 is full"}`, or what broke the rule, such as `{"message": "invalid input: a tag value must not contain control characters"}`. The message never quotes the value. To handle a rejection yourself, match on the error:

```rust
match lamport::execute(command).await {
    Ok(_) => { /* ... */ }
    Err(CommandError::Rejected(SubscriptionRefused::Full(_))) => { /* offer the waiting list */ }
    Err(error) => return Err(error.into()),
}
```

<a name="concurrency"></a>
## Concurrency

When two requests run commands whose criteria select the same events, only the first to append succeeds as decided. The second's condition fails, because an event it selects was appended since it read, so Lamport runs it again on what is there now, up to `LAMPORT_CONFLICT_RETRIES` more times, 10 by default, after a [short wait](configuration.md#conflict-retries). With five students racing for a course's last seat, one is subscribed and the other four are refused with `Full`. Commands whose criteria select different events, such as subscriptions to different courses, never conflict. On `PostgreSQL`, appends to one context still take turns on a lock for the moment each one is written, which keeps positions gap-free.
