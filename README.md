# Lamport for Laravel

Event sourcing with dynamic consistency boundaries (DCB) for [Laravel for Rust](https://laravel.com/rust).

Lamport stores tagged events with gap-free positions. Commands read the events their criteria
select, decide what happens next, and append new events only if nothing matching those criteria
was appended in the meantime. Durable commands run from an inbox in the database, and event
processors keep read models up to date with checkpoints. The store runs in memory or on
PostgreSQL.

```rust
use lamport::{Decider, Criterion, Event, EventName, Events, StoredEvent, Tag};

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

Register the command with `app.lamport_commands().add_command::<Subscribe>()`. Then run it at
once with `lamport::execute(command).await?`, or accept it and run it later with
`lamport::submit(command, key).await?`.

Lamport is in early development and not yet published.

## Documentation

- [Installation](docs/installation.md)
- [Events](docs/events.md)
- [Commands](docs/commands.md)
- [Durable commands](docs/durable-commands.md)
- [Event processors](docs/processors.md)
- [Testing](docs/testing.md)
- [Metrics](docs/metrics.md)
- [Configuration](docs/configuration.md)

## License

Lamport for Laravel is open-sourced software licensed under the [MIT license](LICENSE.md).
