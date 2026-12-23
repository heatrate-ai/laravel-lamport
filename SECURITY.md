# Security policy

## Supported versions

The newest minor version of Lamport for Laravel gets security fixes. Until 1.0, older minor versions get none, so upgrade to get a fix.

## Reporting a vulnerability

Don't open a public issue for a vulnerability. Report it in private through GitHub: on the repository's **Security** tab, choose **Report a vulnerability**, or [open the form](https://github.com/heatrate-ai/laravel-lamport/security/advisories/new).

Say in the report:

- the versions of `laravel-lamport` and `laravel-rust`, and whether the store is PostgreSQL or memory,
- what someone can do that they shouldn't, and what they need for it, such as an account or a route without a guard,
- the steps, a request, or a test that shows it.

Leave real personal data and secrets out of the report.

You get an answer within a week. A confirmed vulnerability is fixed in a patch release of the newest minor version, and the advisory is published with it and credits you, unless you'd rather it didn't.

## What counts

Anything that breaks what the guides promise. For example:

- a command that runs, or an erase that goes through, for a request [without a record of who sent it](docs/installation.md#recording-who-sends-a-request), or as someone else,
- one sender's idempotency key answering another sender,
- personal data, an event's payload, or a command's fields in a log line, an error, a trace, or a metric,
- personal data that an erase leaves readable,
- input that reaches a statement without being bound, or that gets past the [input limits](docs/configuration.md#input-limits),
- an append that skips its condition, or events that a processor applies out of order or not at all.

## What doesn't

- **Laravel for Rust.** Report a vulnerability in the framework to Laravel.
- **The workbench.** It exists for the package's tests and is never published. Its guard takes a name as a token.
- **What the guides leave to your application:** who may run a command, encryption at rest, and [what erasing doesn't reach](docs/personal-data.md#what-erasing-doesnt-reach).
