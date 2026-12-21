# Changelog

What changes for users in each version of Lamport for Laravel. 

## Unreleased

- First version: event sourcing with durable commands, snapshots, and event processors that set a
  failing event aside, in memory or on PostgreSQL 18 or newer.
- Events record who caused them and the request they came from, and input has size limits.
- Personal data is kept apart from the events, and can be erased.
- On PostgreSQL, workers wake as soon as an event is appended or a command submitted.
