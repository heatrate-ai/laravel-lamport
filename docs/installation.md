# Installation

- [Introduction](#introduction)
- [Adding the package](#adding-the-package)
- [Registering the provider](#registering-the-provider)
- [Creating the tables](#creating-the-tables)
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

The package's library is named `lamport`, so you write `lamport::execute`, `lamport::Event`, and so on.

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

Lamport keeps its events in four tables: `lamport_events`, `lamport_tags`, `lamport_append_receipts`, and `lamport_head`. Two more, `lamport_commands` and `lamport_dead_letters`, hold durable commands, and `lamport_checkpoints` holds event processors' positions. Create them all with a migration that holds one line:

```rust
// database/migrations/2026_12_13_000000_create_lamport_tables.rs
lamport::migration!();
```

Then run your migrations:

```shell
laravel migrate
```

The migration creates the tables the configuration names, so if you rename a table or the default context, the migration follows. An application with more than one context adds a migration for each, as the [configuration guide](configuration.md#contexts) shows.

<a name="next-steps"></a>
## Next steps

- [Events](events.md): define the events your application records.
- [Commands](commands.md): decide on those events and append new ones.
- [Testing](testing.md): test commands and the handlers that run them.
- [Configuration](configuration.md): choose the store, and declare more contexts.
