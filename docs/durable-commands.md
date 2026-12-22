# Durable Commands

- [Introduction](#introduction)
- [Writing durable commands](#writing-durable-commands)
    - [Changing a waiting command](#changing-a-waiting-command)
- [Submitting commands](#submitting-commands)
    - [Submitting to another context](#submitting-to-another-context)
    - [Errors](#errors)
- [Running workers](#running-workers)
    - [Queue workers](#queue-workers)
    - [The `lamport:work` command](#the-lamport-work-command)
    - [Working from code](#working-from-code)
- [How a command runs](#how-a-command-runs)
    - [What a worker carries over](#what-a-worker-carries-over)
- [Failed commands](#failed-commands)
- [Finished commands](#finished-commands)
- [Dead letters](#dead-letters)
- [The memory store](#the-memory-store)
- [Testing](#testing)

<a name="introduction"></a>
## Introduction

[`lamport::execute`](commands.md#running-commands) runs a command while the request waits. Sometimes the request should only be accepted, and the command run later: when clients retry over a flaky network, when a burst of requests should not wait on each other, or when the answer can follow by other means. A durable command is accepted into an inbox in the database, answered with `202 Accepted`, and run by a worker afterwards.

Lamport runs each durable command exactly once, even when a worker stops partway through. A command that keeps failing goes to the dead letters, where you can inspect it and run it again.

<a name="writing-durable-commands"></a>
## Writing durable commands

A durable command is an ordinary [command](commands.md#writing-commands) marked `#[lamport::command]`. The attribute derives `lamport::Command`, which writes the command's fields to the inbox as JSON, one key per field, and reads them back when a worker runs it. Each field's type needs serde's `Serialize` and `Deserialize`:

```rust
#[lamport::command]
pub struct Subscribe {
    pub course: String,
    pub student: String,
}
```

A field that holds personal data is marked as such, as [in an event](personal-data.md#durable-commands), so it can be erased while the command waits.

The attribute also derives `Debug` and `Clone`. To leave those out, derive `lamport::Command` alone with `#[derive(lamport::Command)]`.

Register it with `add_command` instead of `add`. A durable command can still be run at once with `lamport::execute`:

```rust
use lamport::RegistersCommands;

Application::configure()
    .with_services(|app| {
        app.lamport_commands().add::<DefineCourse>().add_command::<Subscribe>();
    })
```

Registering a command without `lamport::Command` this way is a compile error that says to add the derive.

<a name="changing-a-waiting-command"></a>
### Changing a waiting command

The worker finds a command by its `NAME` and decodes its fields, perhaps after a release changed the type, so keep the `NAME` while commands may be waiting in the inbox. Fields change as an [event's](events.md#changing-events) do:

- **Renaming a field:** keep its stored key with `#[lamport(rename = "...")]`.
- **Adding a field:** make it an `Option`, which reads `None` from commands submitted without it, or mark it `#[lamport(default)]`, which reads `Default::default()`.
- **Removing a field:** waiting commands still decode, since keys the struct doesn't have are ignored.

```rust
#[lamport::command]
pub struct Subscribe {
    pub course: String,
    #[lamport(rename = "student")]
    pub student_id: String,
    #[lamport(default)]
    pub notify: bool,
}
```

A command whose fields no longer decode fails each attempt, with an error that names the field but never its value, and ends in the [dead letters](#dead-letters).

<a name="submitting-commands"></a>
## Submitting commands

Submit a command with `lamport::submit`, under an idempotency key that names the request, such as the value of an `Idempotency-Key` header. This handler subscribes the logged-in user. It submits the subscription when the client sends a key, and runs it at once when it doesn't:

```rust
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

`submit` returns a `Submitted`, with the command's `id` in the inbox, its `status`, and whether the submission was `deduplicated`. The inbox keeps one command for each key a user sends: the first submission stores it as `pending`; a repeat under the same key, such as a client's retry, stores nothing and is answered with the first command's id and its status now: `pending`, `done`, `rejected`, or `dead`. So a client can poll by repeating its request.

Another user who sends the same key submits a command of their own, on routes with the [`Record` middleware](installation.md#recording-who-sends-a-request). Guests share their keys, so have their clients make up a [random key](commands.md#idempotency-keys) for each request.

The command type must be registered with `add_command`, so that a worker can run what is submitted.

<a name="submitting-to-another-context"></a>
### Submitting to another context

A command is submitted to the default context's inbox. Each [declared context](configuration.md#declaring-contexts) has an inbox of its own; name it to submit there:

```rust
lamport::submit(ChargeInvoice { invoice }, key).context("billing").await?;
```

<a name="errors"></a>
### Errors

`submit` fails with a `lamport::SubmitError`:

| Variant | Meaning | HTTP status |
| --- | --- | --- |
| `Invalid(error)` | The key broke the [rule for names](events.md#tags), the command's payload or its [logged context values](#what-a-worker-carries-over) are over the [input limit](configuration.md#input-limits), or the same user submitted the key before for another command: another name or other field values | `422` |
| `Failed(error)` | The store failed, the command didn't encode or isn't registered with `add_command`, the context isn't declared, or the submission was awaited outside the application | `500` |

A `SubmitError` converts into `laravel::Error` with that status, so `?` in a handler answers the client, as in `{"message": "invalid input: the idempotency key req-1 was submitted before for another command"}`.

<a name="running-workers"></a>
## Running workers

A worker claims the command that has waited longest, runs it, and records how it ended. Any number of workers may share an inbox: each command is claimed by one worker at a time.

<a name="queue-workers"></a>
### Queue workers

On the PostgreSQL store, every queue worker (`queue:work`) of your application also works durable commands, so an application that runs one needs nothing more. When a submission commits, the workers [wake](configuration.md#waking-workers) and work its context's inbox. Every three seconds, each worker also works up to 100 commands from each declared context. A context whose database fails is logged and tried again on the next tick, and the other contexts are worked meanwhile.

<a name="the-lamport-work-command"></a>
### The `lamport:work` command

For more throughput, or an application without queue workers, run `lamport:work` under a process manager, as you would `queue:work`:

```shell
laravel lamport:work
```

It takes one command from each declared context in turn, so a busy context doesn't hold up the others, and prints a line for each, such as `lamport #12 Subscribe, attempt 1: done`. When no command is available, it waits until a command is submitted to one of its contexts, or a few seconds pass, and looks again. It accepts these options:

| Option | Effect |
| --- | --- |
| `--context billing` | Works only that context; repeat it for several. Every declared context by default |
| `--sleep 1` | Waits at most that many seconds, at least one, when no command is available. Three by default. On PostgreSQL, a submission ends the wait |
| `--stop-when-empty` | Exits once no command is available, instead of waiting |

On Ctrl+C or `SIGTERM`, the worker finishes the command it is running and exits. A command that fails doesn't stop the worker. If a context's database fails, the worker prints the error and goes on with the other contexts; once every context it works has failed in one round, it exits with status `1`, for the process manager to start it again. With `--stop-when-empty`, it also exits with status `1` when a context failed in its last round.

<a name="working-from-code"></a>
### Working from code

`lamport::work` claims and runs one command, and returns how it went, or `None` when no command is available:

```rust
while let Some(worked) = lamport::work().await? {
    tracing::info!(command = %worked.id, status = ?worked.settled, "worked a durable command");
}
```

A `Worked` holds the command's `id`, `name`, and `attempts`, the `outcome` of the attempt, and `settled`, where the attempt left the command: `Done`, `Rejected`, `Pending` to run again later, or `Dead`. Name another context with `lamport::work().context("billing")`.

<a name="how-a-command-runs"></a>
## How a command runs

A worker claims a command under a lease of `LAMPORT_COMMAND_LEASE` seconds, 60 by default, and counts the attempt. While the lease holds, other workers skip the command.

The worker runs the command as `lamport::execute` would, and marks it done in the same transaction that appends its events. So either both happen or neither does. If the worker stops partway through, because its process is killed or it panics, the transaction rolls back and nothing the attempt did is kept. The command waits until its lease runs out, and the next worker runs it again. Its events are appended once.

Keep the lease longer than a command takes to run. If a lease runs out while its worker is still running the command, another worker may claim it again; the first worker's attempt then rolls back, and the second one's stands.

A command only decides which events to append, so running it again is safe. Work outside the store, such as sending an email, doesn't belong in a command: an attempt that rolls back can't take it back.

<a name="what-a-worker-carries-over"></a>
### What a worker carries over

A worker runs a command on behalf of the request that submitted it. The inbox keeps these with the command, and each attempt has them again:

- **The user**, so `lamport::actor()` returns who submitted the command, and its events are [recorded](events.md#who-did-what) as theirs.
- **The request's id**, which its events record as their correlation.
- **The values in Laravel's [context](https://laravel.com/rust/docs/context)** that your log lines carry, so the attempt's log lines carry them too. They have an [input limit](configuration.md#input-limits).
- **The request's trace**, with [tracing](tracing.md#durable-commands) on, which each attempt continues.

The events also record the command's id in the inbox. When a client repeats a submission under the same key, the command keeps what the first request gave it.

Hidden context values aren't carried over. A command that needs one takes it as a field.

> [!WARNING]
> The context values are stored in the commands table as JSON and stay there with the command, until it is [pruned](#finished-commands). Put secrets in hidden context values instead, which are neither logged nor kept in the inbox.

<a name="failed-commands"></a>
## Failed commands

How an attempt that fails leaves the command depends on why it failed:

- **A rejection**, when `decide` refuses, marks the command `rejected`. It doesn't run again, since it would decide the same.
- **Any other failure**, such as a conflict on every rerun, a database error, or fields that no longer decode, leaves it `pending`. It runs again after a wait of `LAMPORT_COMMAND_BACKOFF` seconds, 10 by default, which doubles after each failed attempt: 10, 20, 40, and so on.
- **A failure on the last attempt**, the `LAMPORT_COMMAND_MAX_ATTEMPTS`th, five by default, marks the command `dead` and writes its [dead letter](#dead-letters).

A worker can't tell a passing failure from a lasting one, so every failure but a rejection is retried. With the defaults, a command that keeps failing reaches the dead letters about two and a half minutes after its first attempt.

A command whose last attempt ended with its lease, because its worker stopped, is made dead without running again when it is next claimed. So is one whose personal data was [erased](personal-data.md#durable-commands) while it waited or ran.

A rejected command keeps its row in the inbox until it is [pruned](#finished-commands), and a dead one until you retry it. Meanwhile its key stays taken: a repeat of its request answers with its status and doesn't submit it again.

<a name="finished-commands"></a>
## Finished commands

A command has finished once it is `done` or `rejected`. Its row stays in the inbox, so a repeat of its request is still answered. The provider schedules `lamport:prune-commands` daily, which removes, from every context, the commands that finished more than `LAMPORT_RECEIPT_WINDOW` days ago, 7 by default. So a finished command is kept for at least the window, and at most a day longer. Once it is gone, a repeat under its key submits the command again, so keep the window longer than any client retries a request.

A pruned command's [personal data](personal-data.md#durable-commands) goes with it. The events it appended stay, and still record its id. A `pending` command stays until it runs, and a `dead` one until you [retry](#dead-letters) it, however old they are.

The task runs with Laravel's scheduler, so run the scheduler as the scheduling guide of Laravel for Rust describes. From code, `Store::prune_commands(window)` removes the commands and returns how many.

<a name="dead-letters"></a>
## Dead letters

To see the commands that died in a context, run `lamport:dead-letters`:

```shell
laravel lamport:dead-letters
laravel lamport:dead-letters --context billing
```

It lists each dead command's id, name, attempts, the time of its last failure, and its last error. It never shows a command's fields, which may hold personal data.

Once you have fixed the cause, run a dead command again with `lamport:retry`:

```shell
laravel lamport:retry 42
laravel lamport:retry 42 --context billing
```

The command becomes `pending` again, with all its attempts, and its dead letter is removed. If it fails again, it goes through its attempts and gets a new dead letter. `lamport:retry` exits with status `1` for a command that isn't dead.

From code, `Store::dead_letters(&context)` returns the dead letters, and `Store::retry(&context, id)` retries one.

<a name="the-memory-store"></a>
## The memory store

The memory store (`LAMPORT_STORE=memory`) keeps an inbox too, with the same rules: one command per key, leases, the waits after failures, and dead letters, all by Laravel's clock. Its inbox lives in the process, so only `lamport::work` in the same process sees it: queue workers don't work it, and `lamport:work` in another process has an inbox of its own. What it holds is lost when the process exits, and it [prunes](#finished-commands) nothing before then.

The memory store has no transactions. An attempt whose lease ran out while it ran keeps the events it appended, and the worker that claims the command again runs it again, so keep the lease longer than a command runs.

<a name="testing"></a>
## Testing

The store fake has an inbox, so a route that submits a durable command works in a test without a database. Check what was submitted with `assert_submitted_with_key`, run the commands with `work()`, and check what they appended. See [testing durable commands](testing.md#durable-commands).
