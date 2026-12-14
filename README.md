# Lamport for Laravel

Event sourcing with dynamic consistency boundaries (DCB) for [Laravel for Rust](https://laravel.com/rust).

Lamport stores tagged events with gap-free positions. Commands read the events their criteria
select, decide what happens next, and append new events only if nothing matching those criteria
was appended in the meantime. Durable commands run from an inbox in the database, and event
processors keep read models up to date with checkpoints. The store runs in memory or on
PostgreSQL.

Lamport is in early development and not yet published.

## Documentation

- [Installation](docs/installation.md)
- [Events](docs/events.md)
- [Commands](docs/commands.md)
- [Durable commands](docs/durable-commands.md)
- [Event processors](docs/processors.md)
- [Testing](docs/testing.md)
- [Configuration](docs/configuration.md)

## License

Lamport for Laravel is open-sourced software licensed under the [MIT license](LICENSE.md).
