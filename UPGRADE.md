# Upgrade guide

Each section of this guide covers one minor version of Lamport for Laravel and lists the changes to make to your application when you upgrade to it.

Until 1.0, a new minor version, such as 0.2, may change the package's public API or its tables. Cargo treats it as incompatible, so an application that requires `laravel-lamport = "0.1"` stays on the newest 0.1 release until you change that requirement. Patch releases, such as 0.1.1, never require changes to your application.

To upgrade, change the `laravel-lamport` version in your application's `Cargo.toml`, then work through the section for the new version. Each change says how likely it is to affect your application.

0.1 is the first release, so there is nothing to upgrade yet.
