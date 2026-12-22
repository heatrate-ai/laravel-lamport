# Lamport development roadmap

## Future priorities

General priorities:

* **Keep a light hold on Laravel for Rust**.
  The framework is still moving fast. Lamport takes the identity the application hands it and
  leaves authentication to the framework.

* **Changing stored events**.
  Changing the shape and the tags of events already stored.

Publishing to crates.io waits until Laravel for Rust settles down.

## Past priorities

Milestone 7: ready to release *✅ Done*

* **Tables that can change**.
  A change to Lamport's tables will arrive as a migration to add, and a store whose tables are
  missing or behind names the migration it needs.

* **An inbox that empties**.
  Finished durable commands leave the inbox after a week, with their personal data.

* **No command without a sender**.
  A request runs a command only on a route that says who's asking, even when the answer is
  nobody.

* **Fewer conflicts in a rush**.
  A command that lost a race waits a moment before it runs again. Two hundred students after
  ten seats each get a seat or hear that the course is full.

* **Measured at ten million events**.
  Appends and reads keep their speed, a long history is folded a page at a time, and the
  figures are in the repository.

* **Guides where coding agents read them**.
  The crate carries its guides, one of them on running it in production, so an agent reads
  those of the version it installed.

Milestone 6: personal data *✅ Done*

* **Erasing personal data**.
  Personal fields are kept apart from the events, so erasing a person deletes their data and
  leaves every event as it was.

* **Personal tags**.
  An email registers once, and can register again after its owner is erased.

Milestone 5: snapshots *✅ Done*

* **Snapshots**.
  A command keeps a snapshot of its state beside the events, and folds only the events since.

Milestone 4: waking on appends *✅ Done*

* **Waking on appends**.
  On PostgreSQL, an append wakes the processors that read its context, and a submission its
  inbox, within milliseconds instead of at the next three-second poll.

Milestone 3: processing at scale *✅ Done*

* **Parked events**.
  A failing event is set aside with the later events that share its tag, and the rest keep
  flowing.

* **A status command**.
  `lamport:processors` shows where each processor is, how far behind, and what's parked.

Milestone 2: who did what *✅ Done*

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
