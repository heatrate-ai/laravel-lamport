# Events

- [Introduction](#introduction)
- [Defining events](#defining-events)
    - [Event names](#event-names)
    - [Tags](#tags)
    - [Field types](#field-types)
    - [Personal data](#personal-data)
    - [The derive beneath the attribute](#the-derive-beneath-the-attribute)
- [Changing events](#changing-events)
- [Reading events back](#reading-events-back)
- [Who did what](#who-did-what)
- [Positions](#positions)

<a name="introduction"></a>
## Introduction

An event records something that happened: a course was defined, a student subscribed. Events are never changed or removed once stored. Everything your application knows comes from them, and [commands](commands.md) decide what happens next by reading them.

Each event is stored with a name, a set of tags, and a JSON payload. The name says what kind of event it is, and the tags say what it concerns. Commands select the events they need by name and tag.

<a name="defining-events"></a>
## Defining events

An event is a struct marked `#[lamport::event]`. Keep them in `src/events/`:

```rust
/// A course was defined with a number of seats.
#[lamport::event]
pub struct CourseDefined {
    #[tag]
    pub course: String,
    pub capacity: u32,
}

/// A student took a seat in a course.
#[lamport::event]
pub struct StudentSubscribed {
    #[tag]
    pub course: String,
    #[tag]
    pub student: String,
}
```

The attribute derives `Debug`, `Clone`, and `lamport::Event`. Put it first among the struct's attributes, and add any other derive you need below it:

```rust
#[lamport::event]
#[derive(PartialEq, Eq)]
pub struct CourseDefined {
    // ...
}
```

Deriving `Debug`, `Clone`, or `lamport::Event` beside the attribute is a compile error, since it derives them itself. So is putting it on an enum, a union, or a tuple struct: an event is a struct with named fields, or with none.

Lamport stores the payload as a JSON object with one key per field, in field order, such as `{"course":"rust-101","capacity":2}`. An event without fields is stored as `null`.

<a name="event-names"></a>
### Event names

An event is stored under its type's name, so `CourseDefined` is stored as `CourseDefined`. Stored events are found by that name, so if you rename the type, keep the stored name with `#[lamport(name = "...")]`:

```rust
#[lamport::event]
#[lamport(name = "CourseDefined")]
pub struct CourseOpened {
    #[tag]
    pub course: String,
    pub capacity: u32,
}
```

The name is available as the constant `CourseOpened::NAME`, from the `lamport::Event` trait.

<a name="tags"></a>
### Tags

Each field marked `#[tag]` becomes a tag. The tag's key is the field's key in the payload, and its value is the field's `Display` output, so any field that implements `Display` may be a tag. To give the tag another key, write `#[tag(key = "...")]`:

```rust
#[lamport::event]
pub struct StudentSubscribed {
    #[tag]
    pub course: String,
    #[tag(key = "student")]
    pub student_id: u64,
}
```

Tag what a command may need to find the event by, usually the identifiers of the things it concerns. A tag isn't a copy of the field for queries: the payload still holds every field.

Names, tag keys, and tag values are never empty, hold at most 255 bytes, and contain no control characters. Names and keys are checked when the event compiles. A tag value is checked when a command appends the event, and a value that breaks the rule fails the command. So does an event with more than 32 tags, or a payload over 64 KiB, unless you change the [input limits](configuration.md#input-limits).

<a name="field-types"></a>
### Field types

Lamport writes and reads each field with serde, so a field's type must implement `Serialize` and `Deserialize`. Strings, numbers, booleans, `Option`, `Vec`, and maps already do. Derive them on your own types that you use as fields:

```rust
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub enum Level {
    Beginner,
    Advanced,
}

#[lamport::event]
pub struct CourseLevelSet {
    #[tag]
    pub course: String,
    pub level: Level,
}
```

`level` is stored as `"Beginner"` or `"Advanced"`. A field whose type lacks serde's traits is a compile error at that field. A value that wouldn't read back from the JSON it writes, such as an `f64` that is NaN or infinite, which JSON writes as `null`, fails the command that appends it, so every stored event can be read.

The event struct itself doesn't derive serde. `#[serde(..)]` attributes on it or on its fields are refused, since they wouldn't change what Lamport stores; use the `#[lamport(..)]` attributes in [Changing events](#changing-events) instead.

<a name="personal-data"></a>
### Personal data

A field that holds a person's data, such as an email, is a `Personal<T>` marked with the tag that names the person:

```rust
#[tag]
pub student: String,
#[personal(subject = "student")]
pub email: Personal<String>,
```

Lamport keeps it apart from the event, so you can erase the person's data later without changing the event. Mark such fields before you store the first events of a type. The [personal data guide](personal-data.md) shows how.

<a name="the-derive-beneath-the-attribute"></a>
### The derive beneath the attribute

`#[lamport::event]` is short for `#[derive(Debug, Clone, lamport::Event)]`. When an event shouldn't derive `Debug` or `Clone`, such as one with a field type that can't be cloned, derive `lamport::Event` alone. Every `#[tag]` and `#[lamport(..)]` attribute works the same:

```rust
#[derive(lamport::Event)]
pub struct CourseDefined {
    #[tag]
    pub course: String,
    pub capacity: u32,
}
```

The derived `Debug` shows the event's fields. Lamport never formats an event with it, so payloads stay out of Lamport's logs and errors; only the assertions of `lamport::testing` print an event when they fail.

`lamport::Event` is an ordinary trait: its `NAME`, `tags`, `encode`, and `decode` can be written by hand, for a payload stored in some other shape.

<a name="changing-events"></a>
## Changing events

Stored events never change, so an event type must keep reading the events stored before each change to it:

- **Renaming the type:** keep its stored name with `#[lamport(name = "...")]`, as in [Event names](#event-names).
- **Renaming a field:** keep its stored key with `#[lamport(rename = "...")]`. A tag on the field keeps that key too, unless `#[tag(key = "...")]` names another.
- **Adding a field:** make it an `Option`, which reads `None` from events stored without it, or mark it `#[lamport(default)]`, which reads `Default::default()`. Any other new field fails to decode older events. A `#[tag]` field can't be `default`, since older events have no such tag.
- **Removing a field:** older events still decode, since keys the struct doesn't have are ignored.
- **Changing a field's type:** every stored value must still deserialize into the new type.
- **Personal fields** have [rules of their own](personal-data.md#changing-personal-fields): one can't be added to a type that already has stored events.

This event was `CourseDefined { course, capacity }`, and still reads every `CourseDefined` stored before the change:

```rust
#[lamport::event]
#[lamport(name = "CourseDefined")]
pub struct CourseOpened {
    #[tag]
    pub course: String,
    #[lamport(rename = "capacity")]
    pub seats: u32,
    pub waitlist: Option<u32>,
    #[lamport(default)]
    pub archived: bool,
}
```

<a name="reading-events-back"></a>
## Reading events back

Commands receive stored events as `lamport::StoredEvent`, which carries the event's `position`, `name`, `tags`, and `payload`, and its record of [who did what](#who-did-what). To turn one back into your type, call `decode`:

```rust
if let Some(defined) = event.decode::<CourseDefined>()? {
    seats.capacity = Some(defined.capacity);
}
```

`decode` returns `None` for an event stored under another name, so a command that selects several kinds of event tries each in turn. It fails if the payload doesn't fit the type, such as after a field was added without `Option` or `#[lamport(default)]`.

Errors never quote an event's payload, which may hold personal data. A decoding error names the event, its position, and the field, but not what it holds: ``the event at position 7 does not decode: the field `capacity` of `CourseDefined` is missing``.

<a name="who-did-what"></a>
## Who did what

Lamport records who caused each event and what led to it. You don't write any of this yourself. A `StoredEvent` has it in `metadata` and `recorded_at`:

| Field | What it holds |
| --- | --- |
| `metadata.actor` | The id of the user who sent the request |
| `metadata.correlation` | The request's id, the `X-Request-Id` of its response |
| `metadata.causation` | The `command` that appended the event, and its `id` in the inbox if it was [durable](durable-commands.md) |
| `metadata.trace` | The OpenTelemetry span that appended the event, with [tracing](tracing.md) on |
| `recorded_at` | The time it was appended, by Laravel's clock |

The fields in `metadata` are `None` when there is nothing to record. The actor and the correlation come from the [`Record` middleware](installation.md#recording-who-sends-a-request), so they are `None` on a route without it and in a console command. A guest's request has a correlation and no actor.

This handler lists what happened to a course. It asks for a logged-in user, since the list names people:

```rust
use lamport::{ContextName, Criterion, Position, Store, Tag};
use laravel::prelude::*;
use laravel::time::Timestamp;
use serde_json::{Value, json};

use crate::models::User;

pub async fn history(
    Authenticated(_user): Authenticated<User>,
    Params(course): Params<String>,
) -> laravel::Result<Json<Vec<Value>>> {
    let store = laravel::container::resolve::<Store>().await?;
    let about_the_course = [Criterion { names: vec![], tags: vec![Tag::new("course", course)?] }];
    let read = store.read(&ContextName::default(), &about_the_course, Position::ZERO, None).await?;

    let mut history = Vec::new();
    for event in read.events {
        history.push(json!({
            "event": event.name.to_string(),
            "by": event.metadata.actor.map(|actor| actor.to_string()),
            "at": Timestamp::try_from(event.recorded_at)?.to_string(),
        }));
    }

    Ok(Json(history))
}
```

The record is for looking back, not for deciding. A command that decides on who is asking takes them [as a field](commands.md#deciding-on-whos-asking), and a fact your application needs, such as who approved an invoice, belongs in the event itself.

<a name="positions"></a>
## Positions

Every event appended to a [context](configuration.md#contexts) gets the next position in it, starting at zero, with no gaps. An append of several events gives them consecutive positions, and either all of them are stored or none.
