# Events

- [Introduction](#introduction)
- [Defining events](#defining-events)
    - [Event names](#event-names)
    - [Tags](#tags)
- [Reading events back](#reading-events-back)
- [Positions](#positions)

<a name="introduction"></a>
## Introduction

An event records something that happened: a course was defined, a student subscribed. Events are never changed or removed once stored. Everything your application knows comes from them, and [commands](commands.md) decide what happens next by reading them.

Each event is stored with a name, a set of tags, and a JSON payload. The name says what kind of event it is, and the tags say what it concerns. Commands select the events they need by name and tag.

<a name="defining-events"></a>
## Defining events

An event is a struct that derives `lamport::Event`, along with serde's `Serialize` and `Deserialize`. Keep them in `src/events/`:

```rust
use serde::{Deserialize, Serialize};

/// A course was defined with a number of seats.
#[derive(Debug, Clone, Serialize, Deserialize, lamport::Event)]
pub struct CourseDefined {
    #[tag]
    pub course: String,
    pub capacity: u32,
}

/// A student took a seat in a course.
#[derive(Debug, Clone, Serialize, Deserialize, lamport::Event)]
pub struct StudentSubscribed {
    #[tag]
    pub course: String,
    #[tag]
    pub student: String,
}
```

The payload is the struct as serde writes it to JSON. An event must be a struct with named fields: the derive refuses enums, unions, and tuple structs at compile time.

<a name="event-names"></a>
### Event names

An event is stored under its type's name, so `CourseDefined` is stored as `CourseDefined`. Stored events are found by that name, so if you rename the type, keep the stored name with `#[lamport(name = "...")]`:

```rust
#[derive(Serialize, Deserialize, lamport::Event)]
#[lamport(name = "CourseDefined")]
pub struct CourseOpened {
    #[tag]
    pub course: String,
    pub capacity: u32,
}
```

The name is available as the constant `CourseOpened::NAME`.

<a name="tags"></a>
### Tags

Each field marked `#[tag]` becomes a tag. The tag's key is the field's name, and its value is the field's `Display` output, so any field that implements `Display` may be a tag. To give the tag another key, write `#[tag(key = "...")]`:

```rust
#[derive(Serialize, Deserialize, lamport::Event)]
pub struct StudentSubscribed {
    #[tag]
    pub course: String,
    #[tag(key = "student")]
    pub student_id: u64,
}
```

Tag what a command may need to find the event by, usually the identifiers of the things it concerns. A tag isn't a copy of the field for queries: the payload still holds every field.

Names, tag keys, and tag values are never empty, hold at most 255 bytes, and contain no control characters. The derive checks names and keys when it compiles. A tag value is checked when a command appends the event, and a value that breaks the rule fails the command.

<a name="reading-events-back"></a>
## Reading events back

Commands receive stored events as `lamport::StoredEvent`, which carries the event's `position`, `name`, `tags`, and `payload`. To turn one back into your type, call `decode`:

```rust
if let Some(defined) = event.decode::<CourseDefined>()? {
    seats.capacity = Some(defined.capacity);
}
```

`decode` returns `None` for an event stored under another name, so a command that selects several kinds of event tries each in turn. It fails if the payload doesn't fit the type, such as after a field was removed from a struct whose stored events still need it. Make a new field an `Option`, or mark it `#[lamport(default)]`, so that events stored before it still decode; `#[lamport(rename = "...")]` keeps a renamed field reading its stored key.

Errors never quote an event's payload, which may hold personal data: a decoding error names the event and its position and says where the payload went wrong, but not what it holds.

<a name="positions"></a>
## Positions

Every event appended to a [context](configuration.md#contexts) gets the next position in it, starting at zero, with no gaps. An append of several events gives them consecutive positions, and either all of them are stored or none.
