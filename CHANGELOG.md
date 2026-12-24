# Changelog

What changes for users in each version of Lamport for Laravel.

## 0.1.0 - 2026-12-24

- First version: event sourcing with durable commands, snapshots, and event processors that set a
  failing event aside, in memory or on PostgreSQL 18 or newer.
- Events record who caused them and the request they came from, and input has size limits.
- Personal data is kept apart from the events, and can be erased.
- On PostgreSQL, workers wake as soon as an event is appended or a command submitted.
- A request runs a command only on a route that records who's asking, and finished durable
  commands leave the inbox after the receipt window.
- The crate carries its guides, one of them on running it in production. It needs Laravel for
  Rust 0.5.
