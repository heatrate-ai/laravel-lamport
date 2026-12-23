# Installation

- [Introduction](#introduction)
- [Adding the package](#adding-the-package)
- [Registering the provider](#registering-the-provider)
- [Creating the tables](#creating-the-tables)
- [Recording who sends a request](#recording-who-sends-a-request)
- [Guides for coding agents](#guides-for-coding-agents)
- [Next steps](#next-steps)

<a name="introduction"></a>
## Introduction

Lamport for Laravel is an event sourcing library built on dynamic consistency boundaries (DCB). Your application records what happened as tagged events. A command reads the events its criteria select, decides what happens next, and appends new events only if nothing those criteria select was appended in the meantime. There are no aggregates: the criteria are the consistency boundary.

Events are kept in `PostgreSQL` 18 or newer, or in memory for tests and development.

<a name="adding-the-package"></a>
## Adding the package

Add the package to your application's `Cargo.toml`, with the `database-postgres` feature to keep events in `PostgreSQL`. Enable the `testing` feature in `[dev-dependencies]` only, for the [test helpers](testing.md):

```toml
[dependencies]
laravel-lamport = { version = "0.1", features = ["database-postgres"] }

[dev-dependencies]
laravel-lamport = { version = "0.1", features = ["database-postgres", "testing"] }
```

Two more features are off unless you name them:

| Feature | Adds |
| --- | --- |
| `personal-tags` | Commands that select events by [personal data](personal-data.md#unique-personal-values), such as an email registered once |
| `opentelemetry` | [Traces](tracing.md) of commands and event processors |

The package's library is named `lamport`, so you write `lamport::execute`, `lamport::Event`, and so on.

This version needs Laravel for Rust 0.5, as `laravel-rust = "0.5"` in your `Cargo.toml`. With another version, Cargo builds a second Laravel for the package, and the build fails with errors that name two versions of the crate `laravel`.

<a name="registering-the-provider"></a>
## Registering the provider

Register `LamportServiceProvider` in `src/app.rs`, and register your [commands](commands.md#registering-commands) with it:

```rust
use lamport::{LamportServiceProvider, RegistersCommands};
use laravel::Application;

use crate::commands::{DefineCourse, Subscribe};

Application::configure()
    .with_providers(|providers| {
        providers.add(LamportServiceProvider);
    })
    .with_services(|app| {
        app.lamport_commands().add::<DefineCourse>().add::<Subscribe>();
    })
```

The provider reads Lamport's [configuration](configuration.md), registers the event store as a service, and schedules the daily pruning of append receipts. When the application boots, it checks the configuration and refuses to start if a table name is invalid, two contexts claim one table, or two commands share a name.

<a name="creating-the-tables"></a>
## Creating the tables

Lamport keeps its events in four tables: `lamport_events`, `lamport_tags`, `lamport_append_receipts`, and `lamport_head`. Two more, `lamport_commands` and `lamport_dead_letters`, hold durable commands, `lamport_checkpoints` holds event processors' positions, `lamport_parked` the events they have set aside, and `lamport_snapshots` commands' snapshots. The last three, `lamport_personal`, `lamport_personal_tags`, and `lamport_erasures`, keep [personal data](personal-data.md) apart from the events. Create them all with a migration that holds one line:

```rust
// database/migrations/2026_12_13_000000_create_lamport_tables.rs
lamport::migration!();
```

Then run your migrations:

```shell
laravel migrate
```

The migration creates the tables the configuration names, so if you rename a table or the default context, the migration follows. An application with more than one context adds a migration for each, as the [configuration guide](configuration.md#contexts) shows.

<a name="recording-who-sends-a-request"></a>
## Recording who sends a request

Lamport keeps each user's [idempotency keys](commands.md#idempotency-keys) apart and records who caused each event, so a request that runs or submits a command has to say who sent it. Add the `Record` middleware to your routes with your user type, after the middleware that authenticates them. In `src/routes/api.rs`:

```rust
use lamport::http::Record;
use laravel::auth::Authenticate;
use laravel::prelude::*;

use crate::http::guards::ApiTokens;
use crate::models::User;

pub fn routes(route: &mut Router) {
    route
        .middleware((Authenticate::via::<ApiTokens>(), Record::<User>::new()))
        .group(|route| {
            route.post("/courses/{course}/subscriptions", subscribe);
        });
}
```

`Record` doesn't authenticate anyone. It asks your guard for the user and keeps their id for the rest of the request and for the jobs the request dispatches. `lamport::actor()` returns that id. The events of the request [record it](events.md#who-did-what), with the request's id.

A request to a route with none of Lamport's middleware runs no command and erases nobody's data. `lamport::execute`, `lamport::submit`, and `lamport::erase` fail before they read anything, the request answers `500`, and the error names the middleware to add. A logged-in user is never taken for a guest because a route was left out.

Keep `Record` after `Authenticate` in the list. If it comes first, it looks for the user before your guard has found them, and the request fails with `500`. A request in which the guard found no user fails the same way, since on a route for users that means the guard didn't run.

Two forms let a request through with nobody to record. On a route guests may use beside users, call `.or_anonymous()`, after a guard that lets guests pass. On a route with no guard, use `Anonymous`:

```rust
use lamport::http::{Anonymous, Record};

route.post("/courses", define).middleware((
    Authenticate::via::<ApiTokens>().optional(),
    Record::<User>::new().or_anonymous(),
));

route.post("/sign-ups", sign_up).middleware(Anonymous);
```

With `.or_anonymous()`, the order is yours to keep: the middleware can't check it. Before the guard, on a route with a session, such as one in the `web` group, `Record` finds no user yet, and a logged-in user looks like a guest to it. The request goes through as anonymous, with no error: the user's events record no actor, and they share their idempotency keys with every guest. On a route without a session, the request fails with `500`.

In an anonymous request `lamport::actor()` returns `None`, and its events record no actor. Anonymous requests [share their idempotency keys](commands.md#idempotency-keys).

Only requests are asked. A console command and a scheduled task run commands as before, with no actor. A worker's attempt records the user who submitted its command. A queued job counts as the request that dispatched it: it records that request's user, and it runs no command and erases nothing if the request's route had none of the middleware.

Lamport keeps the id as text, without the type of the user. If your application has two user types, give them ids that can't be equal, such as ULIDs. An id that is empty, longer than 255 bytes, or holds a control character fails the request with `500`.

In a test, a request sent with `acting_as(&user)` is recorded as that user's.

<a name="guides-for-coding-agents"></a>
## Guides for coding agents

The crate carries these guides, so a coding agent can read the ones for the version your application has installed, where memory or a web search may hold another version's. Add this to your application's `AGENTS.md`:

```markdown
## Lamport for Laravel

Event sourcing in this application uses the `laravel-lamport` crate, whose library is `lamport`.
Before you write code that uses it, read its guides for the installed version. This prints their
folder:

    cargo metadata --format-version 1 | node -e 'const fs = require("fs"), path = require("path"); const lamport = JSON.parse(fs.readFileSync(0)).packages.find((p) => p.name === "laravel-lamport"); console.log(path.join(path.dirname(lamport.manifest_path), "docs"));'

Start with `installation.md` there, then read the guide for what you are working on. `UPGRADE.md`,
beside that folder, lists what each new version asks of this application.
```

The command needs Node.js, which a Laravel application's own agent skills use too.

<a name="next-steps"></a>
## Next steps

- [Events](events.md): define the events your application records.
- [Commands](commands.md): decide on those events and append new ones.
- [Personal data](personal-data.md): keep it apart from the events, so you can erase it.
- [Testing](testing.md): test commands and the handlers that run them.
- [Tracing](tracing.md): see commands in your traces, and the trace each event came from.
- [Configuration](configuration.md): choose the store, and declare more contexts.
- [Operations](operations.md): run it in production.
