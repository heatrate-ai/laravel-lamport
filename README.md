<p align="center"><picture><source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/heatrate-ai/laravel-lamport/main/art/lamport-lockup-dark.svg"><img src="https://raw.githubusercontent.com/heatrate-ai/laravel-lamport/main/art/lamport-lockup.svg" width="400" alt="Lamport Logo"></picture></p>

## About Lamport

Lamport is an event sourcing library for [Laravel for Rust](https://laravel.com/rust), built on dynamic consistency boundaries (DCB). Your application records what happened as tagged events. A command reads the events its criteria select, decides what happens next, and appends new events only if nothing those criteria select was appended in the meantime. There are no aggregates to design up front: each command's criteria are its consistency boundary.

Lamport gives you:

- Tagged [events](docs/events.md) with gap-free positions, kept in PostgreSQL (18 or newer) or in memory.
- [Commands](docs/commands.md) that decide against the events they read, and nothing else.
- [Durable commands](docs/durable-commands.md), accepted into an inbox and run exactly once by a worker, with dead letters for the ones that keep failing.
- [Event processors](docs/processors.md) that keep your read models up to date, within milliseconds of an append on PostgreSQL, set a failing event aside without holding up the rest, show where each one is, and rebuild them from the first event when their shape changes.
- [Snapshots](docs/snapshots.md) of a command's state, so a long history doesn't slow it down.
- [Personal data](docs/personal-data.md) kept apart from the events, so you can erase a person's without changing an event.
- [Test helpers](docs/testing.md) that state what a command appends, or why it refuses.
- A record of [who did what](docs/events.md#who-did-what): the user, the request, and the command behind each event.
- [Metrics](docs/metrics.md) for append time, conflicts, inbox depth, processor lag, and parked events, and OpenTelemetry [traces](docs/tracing.md).
- A guide to [running it](docs/operations.md): what to deploy first, what a backup holds, what to watch, and what it was measured to carry.

## Installing Lamport

Add the package to your application's `Cargo.toml`, with the `database-postgres` feature to keep events in PostgreSQL:

```toml
[dependencies]
laravel-lamport = { version = "0.1", features = ["database-postgres"] }
```

This version needs Laravel for Rust 0.5. The [installation guide](docs/installation.md) then registers the service provider and creates the tables.

Until 1.0, a new minor version, such as 0.2, may change the package's API or its tables. The [upgrade guide](UPGRADE.md) lists the changes each one asks of your application.

## A first command

A student subscribes to a course once. The command reads the course's subscriptions and refuses a second one:

```rust
use lamport::{Criterion, Decider, Event, EventName, Events, StoredEvent, Tag};

/// A student took a seat in a course.
#[lamport::event]
pub struct StudentSubscribed {
    #[tag]
    pub course: String,
    #[tag]
    pub student: String,
}

/// Subscribes a student to a course, once.
#[lamport::command]
pub struct Subscribe {
    pub course: String,
    pub student: String,
}

impl Decider for Subscribe {
    const NAME: &'static str = "Subscribe";
    type State = Vec<String>;
    type Rejection = String;

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        Ok(vec![Criterion {
            names: vec![EventName::new(StudentSubscribed::NAME)?],
            tags: vec![Tag::new("course", &self.course)?],
        }])
    }

    fn evolve(&self, mut students: Vec<String>, event: &StoredEvent) -> lamport::Result<Vec<String>> {
        if let Some(subscribed) = event.decode::<StudentSubscribed>()? {
            students.push(subscribed.student);
        }
        Ok(students)
    }

    fn decide(&self, students: &Vec<String>) -> Result<Events, String> {
        if students.contains(&self.student) {
            return Err(format!("{} is already subscribed", self.student));
        }
        Ok(Events::one(&StudentSubscribed {
            course: self.course.clone(),
            student: self.student.clone(),
        }))
    }
}
```

Register the command in `src/app.rs`. `add_command` registers it as durable, so it can also be submitted to the inbox:

```rust ignore
use lamport::RegistersCommands;

Application::configure()
    .with_services(|app| {
        app.lamport_commands().add_command::<Subscribe>();
    })
```

Then run it from a handler, on a route that authenticates its users and [records who sends each request](docs/installation.md#recording-who-sends-a-request). A route that doesn't say who's asking runs no command. The student is the logged-in user, never a name from the request's body, where a client can write anyone's. This handler runs the subscription while the request waits, or, when the client sends an `Idempotency-Key` header, accepts it into the inbox for a worker to run later:

```rust ignore
use laravel::prelude::*;
use serde_json::{Value, json};

use crate::models::User;

pub async fn subscribe(
    Authenticated(user): Authenticated<User>,
    Params(course): Params<String>,
    request: Request,
) -> laravel::Result<(StatusCode, Json<Value>)> {
    let student = user.id.to_string();
    let command = Subscribe { course: course.clone(), student: student.clone() };

    if let Some(key) = request.header("idempotency-key") {
        let submitted = lamport::submit(command, key).await?;

        return Ok((
            StatusCode::ACCEPTED,
            Json(json!({ "command": submitted.id.value(), "status": submitted.status.to_string() })),
        ));
    }

    lamport::execute(command).await?;

    Ok((StatusCode::CREATED, Json(json!({ "course": course, "student": student }))))
}
```

## Learning Lamport

After the [installation guide](docs/installation.md), read the guides in this order:

1. [Events](docs/events.md)
2. [Commands](docs/commands.md)
3. [Durable commands](docs/durable-commands.md)
4. [Event processors](docs/processors.md)
5. [Snapshots](docs/snapshots.md)
6. [Personal data](docs/personal-data.md)
7. [Testing](docs/testing.md)
8. [Metrics](docs/metrics.md)
9. [Tracing](docs/tracing.md)
10. [Configuration](docs/configuration.md)
11. [Operations](docs/operations.md)

[ROADMAP.md](https://github.com/heatrate-ai/laravel-lamport/blob/main/ROADMAP.md) lists what comes next, [CHANGELOG.md](CHANGELOG.md) what each version changed, and [UPGRADE.md](UPGRADE.md) the changes each new version asks of your application.

## Credits

Sara Pellegrini introduced dynamic consistency boundaries in 2023, starting with her post [I am here to kill the aggregate](https://sara.event-thinking.io/2023/04/kill-aggregate-chapter-1-I-am-here-to-kill-the-aggregate.html). [dcb.events](https://dcb.events) describes the approach and keeps its specification. Lamport's `Decider` follows Jérémie Chassaing's [Decider pattern](https://thinkbeforecoding.com/post/2021/12/17/functional-event-sourcing-decider): an initial state, `evolve`, and `decide`.

## License

Lamport for Laravel is open-sourced software licensed under the [MIT license](LICENSE.md).

Lamport for Laravel is an independent project. It is not affiliated with, sponsored by, or approved by Laravel.
