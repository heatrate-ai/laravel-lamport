# Upgrade guide

Each minor version of Lamport for Laravel has a section in this guide, which lists the changes to make to your application when you upgrade to it.

Until 1.0, a new minor version, such as 0.2, may change the package's public API or its tables. Cargo treats it as incompatible, so an application that requires `laravel-lamport = "0.1"` stays on the newest 0.1 release until you change that requirement. Patch releases, such as 0.1.1, never require changes to your application.

To upgrade, change the `laravel-lamport` version in your application's `Cargo.toml`, then work through the section for the new version. Each change says how likely it is to affect your application.

## Table changes

A version that changes Lamport's tables says so at the top of its section, and gives the migration to add to your application for each context: one line for a context on the default connection, and a function to call for a context on another connection or for personal data in a database of its own. Patch releases never change a table.

Three things hold for every such migration:

- **Run it before you deploy the new version.** The version you are leaving keeps working on the upgraded tables, so migrate while it still runs.
- **It changes nothing on tables that are already at its version.** The migration that creates a context's tables always creates the newest ones, so a new database runs all your migrations in order, as an old one does.
- **It gives up when it can't lock a table**, so that appends don't queue behind it. Run the migrations again when it does.

The [operations guide](docs/operations.md#tables) has more on running one, and shows the error the new version answers with when its migration hasn't run.

## 0.1

0.1 is the first release, so there is nothing to upgrade yet.
