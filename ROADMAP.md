# Lamport development roadmap

## Future priorities

Milestone 2: who did what *🎯 Next*

Right now an event says what happened, but not who did it, and a good library API needs both.

* **Who's asking**.
  One route middleware hands Lamport the user that the application's authentication already
  found. A command that decides on who's asking takes them as a field, like anything else it
  decides on.

* **Scoped idempotency keys**.
  A key belongs to whoever sent it.

* **Event metadata**.
  Every event carries who caused it, the request it came from, what led to it, and when it was
  recorded, even when a worker ran the command later. With OpenTelemetry on, it carries its trace
  too.

* **Input limits**.
  A cap on payload size and on the number of tags per event.

Milestone 3: processing at scale *📋 Planned*

Processors work, but one bad event stops a processor until someone fixes the cause, and each
processor runs one batch at a time.

* **Parked events**.
  A failing event is set aside with the later events that share its tag, and the rest keep
  flowing.

* **Waking on appends**.
  Processors woken with `pg_notify` when something is appended, instead of polling.

* **A status command**.
  `lamport:processors` shows where each processor is, how far behind, and what's parked.

General priorities:

* **Keep a light hold on Laravel for Rust**.
  The framework is still moving fast. Lamport takes the identity the application hands it and
  leaves authentication to the framework.

* **Changing stored events**.
  Changing the shape and the tags of events already stored.

* **Snapshots**.
  For state that's slow to rebuild from its events.

* **Erasing personal data**.
  Removing personal data from events that are otherwise never changed.

* **Append-only tables**.
  Database roles, so the application itself can't change or delete events.

Publishing to crates.io waits until Laravel for Rust settles down.

## Past priorities

Milestone 1: the event store *✅ Done*

* **Events**.
  Tagged events kept in order, in memory or on PostgreSQL.

* **Commands**.
  Commands decide against just the events they need, and run again when another request got
  there first.

* **Durable commands**.
  An inbox, so a request can be accepted now and carried out once, later.

* **Event processors**.
  Read models kept up to date, and rebuilt from the first event when their shape changes.
