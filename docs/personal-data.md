# Personal Data

- [Introduction](#introduction)
- [Marking personal data](#marking-personal-data)
    - [Choosing a subject](#choosing-a-subject)
    - [Changing an event's personal fields](#changing-personal-fields)
- [Reading personal data](#reading-personal-data)
- [Erasing a person](#erasing-a-person)
    - [Read models](#read-models)
    - [What erasing doesn't reach](#what-erasing-doesnt-reach)
- [Durable commands](#durable-commands)
- [Unique personal values](#unique-personal-values)
- [Where personal data is kept](#where-personal-data-is-kept)
    - [A database of its own](#a-database-of-its-own)
- [Testing](#testing)

<a name="introduction"></a>
## Introduction

Events are never changed once stored, but a person can ask you to erase their data. Lamport handles both by keeping personal data out of the events. You mark the fields that hold it, and Lamport keeps their values in a table apart from the event. Reading the event puts them back. Erasing the person deletes them, and the event stays, with its position, its tags, and its other fields.

The values are deleted, not encrypted, so there are no keys to manage.

<a name="marking-personal-data"></a>
## Marking personal data

Give the field the type `Personal<T>`, and name the person it belongs to with `#[personal(subject = "...")]`:

```rust
use lamport::Personal;

#[lamport::event]
pub struct StudentSubscribed {
    #[tag]
    pub course: String,
    #[tag]
    pub student: String,
    #[personal(subject = "student")]
    pub email: Personal<String>,
}
```

The subject is the key of one of the event's tags. This email belongs to the student in the `student` tag, so erasing `student=42` deletes it. An event may have several subjects, such as a message's sender and recipient, each with fields of their own.

A plain value converts into a personal one:

```rust
Events::one(&StudentSubscribed {
    course: self.course.clone(),
    student: self.student.clone(),
    email: self.email.clone().into(),
})
```

`T` is any type a [field](events.md#field-types) may have. For a value a person may leave out, use `Personal<Option<String>>`. The derived `Debug` shows `Known(..)` in place of the value. Personal data counts toward the [payload limit](configuration.md#input-limits).

<a name="choosing-a-subject"></a>
### Choosing a subject

Tags are kept with the event and are never erased, so a subject's value must be an identifier, such as a user's id, and never an email or a name. An ordinary tag can't be personal data: marking a field both `#[tag]` and `#[personal]` is a compile error. To find events by a personal value, see [unique personal values](#unique-personal-values).

Give a person the same tag key in every event and command. Erasing matches the key as well as the value, so erasing `student=42` leaves the data kept under `student_id=42`. Where one person needs several keys, such as `sender` and `recipient`, [erase each of them](#erasing-a-person).

<a name="changing-personal-fields"></a>
### Changing an event's personal fields

Decide which fields are personal before you store events of a type:

- **Adding a personal field** to a type that already has stored events makes the older ones fail to decode. A personal value that is missing without having been erased counts as lost. Record the new value in an event type of its own instead.
- **Marking an existing field as personal** protects only the events appended from then on. Older events keep the value in their payload. They still decode, but erasing the person doesn't reach them.

<a name="reading-personal-data"></a>
## Reading personal data

`decode` gives you `Personal::Known` with the value, or `Personal::Erased` once the person was erased. Your code says what it does without the value. `known` borrows it as an `Option`, and `into_known` takes it:

```rust
if let Some(subscribed) = event.decode::<StudentSubscribed>()? {
    let email = subscribed.email.known().map_or("(erased)", String::as_str);
}
```

This holds wherever events are read: in commands, in event processors, and through `Store::read`.

If a value is gone though its person was never erased, such as after restoring only some of the tables, `decode` fails and names the field. Lost data never passes for erased data.

<a name="erasing-a-person"></a>
## Erasing a person

Call `lamport::erase` with the person's tag:

```rust
let erased = lamport::erase(Tag::new("student", user.id.to_string())?).await?;
```

In a request, call it on a route that [records who's asking](installation.md#recording-who-sends-a-request), as for a command. The `PersonalDataErased` event then records who erased the person. On a route with none of Lamport's middleware, the call fails and erases nothing.

On the PostgreSQL store, you may also run the `lamport:erase` command with the tag's key and value:

```shell
laravel lamport:erase student 42
```

This reaches the data whose subject is exactly that tag. If your events name the person under several keys, erase each one:

```rust
for key in ["sender", "recipient"] {
    lamport::erase(Tag::new(key, user.id.to_string())?).await?;
}
```

In every [context](configuration.md#contexts) that holds some of the person's data, erasing:

- deletes the values, and records that and when they were erased,
- deletes all of the context's [snapshots](snapshots.md), since a command's state may hold a copy, and
- appends a `lamport::PersonalDataErased` event, tagged with the person.

The function returns how many events and waiting durable commands lost data. Erasing the same person again does nothing, unless there is new data: a person who comes back later has new events, whose values are kept until they are erased in turn.

An append that commits while an erase runs is either erased too or comes after the `PersonalDataErased` event, and a command that read the data before the erase can't write it into a new snapshot.

The next run of each snapshotted command folds its events from the first one, so on a context with long histories, expect slower commands right after an erase.

<a name="read-models"></a>
### Read models

A read model that copied a personal value has to delete it. Have its [processor](processors.md) select `PersonalDataErased` too:

```rust
use lamport::{Criterion, Event, EventName, PersonalDataErased, Processor, StoredEvent};
use laravel::db::{self, col, values};

impl Processor for StudentEmails {
    const NAME: &'static str = "StudentEmails";

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        Ok(vec![Criterion {
            names: vec![
                EventName::new(StudentSubscribed::NAME)?,
                EventName::new(PersonalDataErased::NAME)?,
            ],
            tags: Vec::new(),
        }])
    }

    async fn apply(&self, event: &StoredEvent) -> laravel::Result<()> {
        if let Some(subscribed) = event.decode::<StudentSubscribed>()? {
            if let Some(email) = subscribed.email.into_known() {
                db::table("student_emails")
                    .insert(values! { student: subscribed.student, email: email })
                    .await?;
            }
        }
        if let Some(erased) = event.decode::<PersonalDataErased>()? {
            if erased.subject.key.as_str() == "student" {
                db::table("student_emails")
                    .filter(col("student").eq(erased.subject.value.as_str()))
                    .delete()
                    .await?;
            }
        }
        Ok(())
    }

    async fn reset(&self) -> laravel::Result<()> {
        db::table("student_emails").delete().await?;
        Ok(())
    }
}
```

A [replay](processors.md#replaying-a-read-model) reads the older events as erased, so it doesn't bring the values back. `PersonalDataErased` has only the person's tag. A processor that [parks](processors.md#parked-events) by another tag, such as `course`, therefore stops at it while anything is parked.

<a name="what-erasing-doesnt-reach"></a>
### What erasing doesn't reach

Lamport erases what it keeps apart. These are yours to look after:

- **Ordinary fields and tags.** They stay in the event, which is why they should hold identifiers.
- **The [record of who did what](events.md#who-did-what).** An event keeps its actor's id.
- **Logged context values** kept with a [durable command](durable-commands.md#what-a-worker-carries-over).
- **Your own tables**, other than through `PersonalDataErased`, and anything you sent elsewhere.
- **Backups.** A backup taken before the erase still holds the data until it expires, so erase again after restoring one. A [database of its own](#a-database-of-its-own) lets personal data have shorter-lived backups.

<a name="durable-commands"></a>
## Durable commands

A [durable command](durable-commands.md) waits in the inbox with its fields, so mark its personal ones too. A command has no tags: its subject names another of its fields.

```rust
#[lamport::command]
pub struct Subscribe {
    pub course: String,
    pub student: String,
    #[personal(subject = "student")]
    pub email: Personal<String>,
}
```

The subject's key is the name of that other field, and it must be the [tag key](#choosing-a-subject) your events use for the person, or erasing them leaves the command's data behind. If the field has another name, give it the tag's key with `rename`:

```rust
#[lamport(rename = "student")]
pub student_id: String,
#[personal(subject = "student")]
pub email: Personal<String>,
```

The command's field and the event's have the same type, so `decide` passes it on with `self.email.clone()`.

If the person is erased while the command waits, it can't run as it was submitted. The next worker marks it `dead` without running it, and its [dead letter](durable-commands.md#dead-letters) says why. Retrying it gives the same result.

If the person is erased while a worker runs the command, the attempt rolls back, and the command is marked `dead` in the same way. The memory store has no transactions, so there the command finishes, and what it appended is erased.

<a name="unique-personal-values"></a>
## Unique personal values

Some rules are about a personal value itself, such as "an email address registers once". Commands select events by tag, and an ordinary tag can't be erased. A personal tag can. Turn on the `personal-tags` feature:

```toml
[dependencies]
laravel-lamport = { version = "0.1", features = ["database-postgres", "personal-tags"] }
```

Then mark the field `#[tag(personal, subject = "...")]` in place of `#[personal]`:

```rust
#[lamport::event]
pub struct StudentRegistered {
    #[tag]
    pub student: String,
    #[tag(personal, subject = "student")]
    pub email: Personal<String>,
}
```

A command names the value in its criteria with `Tag::personal`:

```rust
use lamport::{Criterion, Decider, Event, EventName, Events, StoredEvent, Tag};

pub struct RegisterStudent {
    pub student: String,
    pub email: String,
}

impl Decider for RegisterStudent {
    const NAME: &'static str = "RegisterStudent";
    /// Whether the address is taken.
    type State = bool;
    type Rejection = String;

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        Ok(vec![Criterion {
            names: vec![EventName::new(StudentRegistered::NAME)?],
            tags: vec![Tag::personal("email", &self.email)?],
        }])
    }

    fn evolve(&self, _taken: bool, _event: &StoredEvent) -> lamport::Result<bool> {
        Ok(true)
    }

    fn decide(&self, taken: &bool) -> Result<Events, String> {
        if *taken {
            return Err("the email is already registered".to_owned());
        }
        Ok(Events::one(&StudentRegistered {
            student: self.student.clone(),
            email: self.email.clone().into(),
        }))
    }
}
```

The rule holds as firmly as one on an ordinary tag. When two students register one address at the same moment, one succeeds, and the other runs again and is refused. Erasing the first student deletes the tag too, so the address can be registered again.

Lamport compares values exactly, so bring them to one form before the command runs, such as an email in lowercase. `Tag::new("email", ...)` never finds a personal tag. Once erased, an event stops counting toward any rule on that value.

Personal tags need the personal data in the context's own database, since the check and the append share a transaction. In a context with [a database of its own](#a-database-of-its-own) for personal data, appending an event with a personal tag fails, and so does a command that names one. Other contexts aren't affected.

<a name="where-personal-data-is-kept"></a>
## Where personal data is kept

The context's [migration](configuration.md#migrating-a-context) creates three tables beside its events:

| Table | Holds |
| --- | --- |
| `<context>_personal` | The values, with the person each belongs to |
| `<context>_personal_tags` | The values of personal tags |
| `<context>_erasures` | Who was erased, by tag, and when |

The values are written in the same transaction as their event and read in the same query. An event without personal fields writes nothing there. If you query the events table yourself, you won't find personal data in its payloads.

The values are stored as they are, so encryption at rest is up to your database.

The memory store keeps personal data in the application's process, and erases it there. `lamport:erase` refuses to run on it, since a console command is another process: call `lamport::erase` instead.

<a name="a-database-of-its-own"></a>
### A database of its own

Backups are the usual reason to keep personal data in another PostgreSQL database: events may need backups for years, and personal data only for weeks. Name a [connection](https://laravel.com/rust/docs/database#defining-more-connections) of your application:

```ini
LAMPORT_PERSONAL_CONNECTION=personal
```

A declared context has its own variable, such as `LAMPORT_BILLING_PERSONAL_CONNECTION`. Lamport's migration then leaves out the personal and erasures tables, so create them on that connection with a migration of your own:

```rust
// database/migrations/2026_12_21_000000_create_personal_tables.rs
use lamport::{ContextName, ContextTables};
use laravel::db::{self, Transaction};

pub async fn migrate(_tx: &mut Transaction<'_>) -> laravel::Result<()> {
    let tables = ContextTables::new(&ContextName::default())?;

    db::connection("personal")?
        .transaction(async |tx| lamport::create_personal_tables(tx, &tables).await)
        .await
}
```

`ContextTables::new` gives the default table names. If you renamed the tables, set its `personal` and `erasures` fields.

Choose this before you store personal data: changing the connection later doesn't move what is already there. It also has costs:

- An append with personal data takes one more round trip, and a read of such events one more query.
- Two databases share no transaction. The values are written first, so an append that then fails leaves some that no event refers to. The provider schedules `lamport:prune-personal` daily, which deletes those over an hour old. It also deletes the values of durable commands that were [pruned](durable-commands.md#finished-commands) from the inbox.
- [Personal tags](#unique-personal-values) don't work in that context.
- Snapshots stay beside the events. Keep identifiers, not personal values, in a state you snapshot.

<a name="testing"></a>
## Testing

The [test helpers](testing.md) treat personal fields like any others. To test what your application does after an erase, erase in the test. Here, an erased student keeps their seat:

```rust
let lamport = fake(&app);
let student = user.id.to_string();
lamport.given(Events::one(&StudentSubscribed {
    course: "rust-101".into(),
    student: student.clone(),
    email: "ada@example.com".to_owned().into(),
}));

lamport::erase(Tag::new("student", student)?).await?;

app.post("/api/courses/rust-101/subscriptions")
    .acting_as(&user)
    .await
    .assert_status(422);
```
