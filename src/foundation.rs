//! The service provider that installs Lamport in an application.

use std::time::SystemTime;

use lamport_commands::{Commands, RegistersCommands};
use lamport_core::{Error, Result};
use lamport_processors::{Processors, RegistersProcessors};
use lamport_store::Store;
use laravel::config::{Config, Env};
use laravel::container::{Container, Registrar};
use laravel::foundation::{Host, ServiceProvider};
use laravel::time::ToSpan;

use crate::config::{Lamport, StoreKind};
use crate::console;

/// The name `schedule:list` shows for the daily pruning of append receipts.
const PRUNE_TASK: &str = "lamport:prune-receipts";

/// The name `schedule:list` shows for the daily pruning of finished durable commands.
const PRUNE_COMMANDS_TASK: &str = "lamport:prune-commands";

/// The name `schedule:list` shows for the daily pruning of snapshots.
const PRUNE_SNAPSHOTS_TASK: &str = "lamport:prune-snapshots";

/// The name `schedule:list` shows for the daily pruning of personal data no event refers to.
const PRUNE_PERSONAL_TASK: &str = "lamport:prune-personal";

/// How long personal data written on another connection waits for the append that refers to it.
const PERSONAL_WINDOW: std::time::Duration = std::time::Duration::from_hours(1);

/// Installs Lamport: its config section, the [`Store`], its console commands, and its background work.
///
/// The provider sets the [`Lamport`] section from the environment, registers one [`Store`] for
/// the application, chosen by [`Lamport::store`], binds the [`Commands`] registry, and schedules
/// [`prune_receipts`], [`prune_commands`], [`prune_snapshots`], and [`prune_personal`] daily. It adds
/// a global middleware that marks each HTTP request, so that a command or an erase in one fails
/// unless the route's [`Record`](crate::http::Record) or [`Anonymous`](crate::http::Anonymous) said
/// who's asking. It adds the console commands `lamport:work`, which works durable
/// commands until stopped, `lamport:dead-letters`, `lamport:retry`, `lamport:erase`, which
/// erases a subject's personal data, `lamport:replay`,
/// which builds an event processor's read model again, `lamport:processors`, which shows where
/// each one is, and `lamport:parked` and `lamport:retry-parked`, for the events a processor parked. On the `PostgreSQL`
/// store, every queue worker also works durable commands, in a tick named `lamport:work` that
/// runs every three seconds, and runs the event processors in a tick named `lamport:process`,
/// as often. A tick named `lamport:wake` runs them as soon as an append or a submission commits,
/// unless [`Lamport::notify`] is off. Boot fails if the config is not usable: a context or table name
/// that breaks its rule, a table claimed twice on one connection, a listen URL that is not
/// PostgreSQL's, a default context that is not declared, a durable command lease, maximum of attempts, or [limit](crate::Limits) of zero, or
/// the `postgres` store without the `database-postgres` feature. It also fails if two registered
/// commands share a name, or if a registered processor's name is used twice, breaks the rule for
/// names, or names a context that is not declared.
///
/// # Examples
///
/// ```
/// use lamport::LamportServiceProvider;
///
/// laravel::Application::configure().with_providers(|providers| {
///     providers.add(LamportServiceProvider);
/// });
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct LamportServiceProvider;

impl ServiceProvider for LamportServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.set(Lamport::from_env(env));
    }

    fn register(&self, app: &mut Registrar) {
        app.singleton(|app: Container| async move { Ok(build_store(app.config().section::<Lamport>())?) });
        // Every request is marked, so a command run in one knows it must have been told who's asking.
        app.middleware().append(crate::http::MarkRequest);
        app.schedule().call(prune_receipts).name(PRUNE_TASK).daily();
        app.schedule().call(prune_commands).name(PRUNE_COMMANDS_TASK).daily();
        app.schedule().call(prune_snapshots).name(PRUNE_SNAPSHOTS_TASK).daily();
        app.schedule().call(prune_personal).name(PRUNE_PERSONAL_TASK).daily();
        app.commands().discover(env!("CARGO_CRATE_NAME"));
        // A memory store's inbox lives in its own process, which queue workers are not.
        if app.config().section::<Lamport>().store == StoreKind::Postgres {
            app.ticks()
                .every(3.seconds(), console::tick)
                .name(console::TICK)
                .jitter(1.second())
                .when(Host::is_worker);
            app.ticks()
                .every(15.seconds(), console::measure_tick)
                .name(console::MEASURE_TICK)
                .jitter(1.second())
                .when(Host::is_worker);
            app.ticks()
                .every(3.seconds(), console::process_tick)
                .name(console::PROCESS_TICK)
                .jitter(1.second())
                .when(Host::is_worker);
            // Without notifications, nothing would wake it.
            #[cfg(feature = "database-postgres")]
            if app.config().section::<Lamport>().notify {
                app.singleton(|_: Container| async { Ok(crate::wake::Wakes::default()) });
                // Each run waits for notifications, so the next one starts at once.
                app.ticks()
                    .every(std::time::Duration::from_millis(1), crate::wake::tick)
                    .name(crate::wake::TICK)
                    .when(Host::is_worker);
            }
        }
        // Binds the registries even in an application that registers no commands or processors.
        app.lamport_commands();
        app.lamport_processors();
    }

    async fn boot(&self, app: &Container) -> laravel::Result<()> {
        // Building the store checks the config, so a config it refuses stops the boot.
        app.resolve::<Store>().await?;
        app.resolve::<Commands>().await?.__check()?;
        let config = app.config();
        let lamport = config.section::<Lamport>();
        app.resolve::<Processors>()
            .await?
            .__check(|context| lamport.contexts.contains_key(context))?;
        Ok(())
    }
}

/// Removes the append receipts older than the configured receipt window, from every context.
///
/// The provider schedules it daily. An append retried with the identifier of a pruned receipt
/// is made again.
///
/// # Errors
///
/// Returns an error if the store cannot be built or fails to prune.
///
/// # Panics
///
/// Panics outside an application context, or when the [`Lamport`] section is not set, as it is
/// once [`LamportServiceProvider`] is installed.
pub async fn prune_receipts() -> laravel::Result<()> {
    let window = laravel::config().section::<Lamport>().receipt_window;
    let store = laravel::container::resolve::<Store>().await?;
    let pruned = store.prune_receipts(window).await?;
    tracing::info!(pruned, "pruned append receipts");
    Ok(())
}

/// Removes the durable commands that finished before the configured receipt window, from every
/// context's inbox.
///
/// The provider schedules it daily. A request repeated under the idempotency key of a pruned
/// command is submitted again. Dead commands stay until they are retried.
///
/// # Errors
///
/// Returns an error if the store cannot be built or fails to prune.
///
/// # Panics
///
/// Panics outside an application context, or when the [`Lamport`] section is not set, as it is
/// once [`LamportServiceProvider`] is installed.
pub async fn prune_commands() -> laravel::Result<()> {
    let window = laravel::config().section::<Lamport>().receipt_window;
    let store = laravel::container::resolve::<Store>().await?;
    let pruned = store.prune_commands(window).await?;
    tracing::info!(pruned, "pruned durable commands");
    Ok(())
}

/// Removes the snapshots not written within the configured snapshot window, from every context.
///
/// The provider schedules it daily. A command whose snapshot was pruned folds every event once
/// more, and writes a new one.
///
/// # Errors
///
/// Returns an error if the store cannot be built or fails to prune.
///
/// # Panics
///
/// Panics outside an application context, or when the [`Lamport`] section is not set, as it is
/// once [`LamportServiceProvider`] is installed.
pub async fn prune_snapshots() -> laravel::Result<()> {
    let window = laravel::config().section::<Lamport>().snapshot_window;
    let store = laravel::container::resolve::<Store>().await?;
    let pruned = store.prune_snapshots(window).await?;
    tracing::info!(pruned, "pruned snapshots");
    Ok(())
}

/// Removes the personal data that no event refers to an hour after it was written, from every
/// context that keeps its personal data on a connection of its own.
///
/// The provider schedules it daily. Such data is written before its append, which can then fail;
/// what it leaves is never read, and this removes it.
///
/// # Errors
///
/// Returns an error if the store cannot be built or fails to prune.
///
/// # Panics
///
/// Panics outside an application context.
pub async fn prune_personal() -> laravel::Result<()> {
    let store = laravel::container::resolve::<Store>().await?;
    let pruned = store.prune_personal(PERSONAL_WINDOW).await?;
    tracing::info!(pruned, "pruned personal data no event refers to");
    Ok(())
}

/// Returns the time by Laravel's clock inside an application, travel included, and by the
/// system's outside one, for the memory store.
pub(crate) fn laravel_clock() -> SystemTime {
    if laravel::context::Context::current().is_none() {
        return SystemTime::now();
    }
    SystemTime::try_from(laravel::now().timestamp()).unwrap_or_else(|_| SystemTime::now())
}

/// Returns the store `config` chooses, with its limits, after checking the config.
///
/// # Errors
///
/// Returns [`Error::Invalid`] for a config the store refuses, as [`LamportServiceProvider`]
/// lists.
fn build_store(config: &Lamport) -> Result<Store> {
    // A zero lease fails every claim, and zero attempts makes every command dead unrun.
    if config.command_lease.is_zero() {
        return Err(Error::Invalid(
            "LAMPORT_COMMAND_LEASE must be at least one second".to_owned(),
        ));
    }
    if config.command_max_attempts == 0 {
        return Err(Error::Invalid(
            "LAMPORT_COMMAND_MAX_ATTEMPTS must be at least 1".to_owned(),
        ));
    }
    // A zero limit refuses every event, or every tagged one.
    if config.limits.max_payload_bytes == 0 {
        return Err(Error::Invalid(
            "LAMPORT_MAX_PAYLOAD_BYTES must be at least 1".to_owned(),
        ));
    }
    if config.limits.max_tags == 0 {
        return Err(Error::Invalid("LAMPORT_MAX_TAGS must be at least 1".to_owned()));
    }
    if config.snapshot_every == 0 {
        return Err(Error::Invalid("LAMPORT_SNAPSHOT_EVERY must be at least 1".to_owned()));
    }
    if !config.contexts.contains_key(&config.default_context) {
        return Err(Error::Invalid(format!(
            "the default context `{}` is not declared",
            config.default_context
        )));
    }
    Ok(engine(config)?
        .with_limits(config.limits)
        .with_notifications(config.notify)
        .with_snapshot_every(config.snapshot_every))
}

/// Returns a store on the engine `config` chooses, after checking every declared context.
///
/// # Errors
///
/// Returns [`Error::Invalid`] for a context or table name that breaks its rule, a table claimed
/// twice, or the `postgres` store without the `database-postgres` feature.
fn engine(config: &Lamport) -> Result<Store> {
    #[cfg(feature = "database-postgres")]
    {
        // The PostgreSQL store is built whatever the engine, so a config it refuses is caught
        // under the memory store too, before it reaches a deployment on PostgreSQL.
        let postgres = Store::postgres(postgres::contexts(config)?)?;
        Ok(match config.store {
            StoreKind::Memory => Store::memory().__with_clock(laravel_clock),
            StoreKind::Postgres => postgres,
        })
    }
    #[cfg(not(feature = "database-postgres"))]
    match config.store {
        StoreKind::Memory => Ok(Store::memory().__with_clock(laravel_clock)),
        StoreKind::Postgres => Err(Error::Invalid(
            "the `postgres` store needs the `database-postgres` feature of laravel-lamport".to_owned(),
        )),
    }
}

#[cfg(feature = "database-postgres")]
mod postgres {
    use lamport_core::{ContextName, Error, Result};
    use lamport_store::{ContextTables, TableName};

    use crate::config::{ContextConfig, Lamport};

    /// Returns each declared context with its tables, every name and listen URL checked.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`](lamport_core::Error::Invalid) for a context or table name
    /// that breaks its rule, or a listen URL that is not PostgreSQL's.
    pub(super) fn contexts(config: &Lamport) -> Result<Vec<(ContextName, ContextTables)>> {
        config
            .contexts
            .iter()
            .map(|(name, context)| {
                if let Some(url) = &context.listen_url {
                    lamport_store::check_listen_url(url).map_err(|error| {
                        Error::Invalid(format!("the listen URL of the context `{name}` is invalid: {error}"))
                    })?;
                }
                Ok((ContextName::new(name.as_str())?, tables(context)?))
            })
            .collect()
    }

    /// Returns the tables `context` names.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`](lamport_core::Error::Invalid) for a table name that breaks
    /// its rule.
    pub(super) fn tables(context: &ContextConfig) -> Result<ContextTables> {
        Ok(ContextTables {
            connection: context.connection.clone(),
            events: TableName::new(context.events_table.as_str())?,
            tags: TableName::new(context.tags_table.as_str())?,
            personal_tags: TableName::new(context.personal_tags_table.as_str())?,
            append_receipts: TableName::new(context.append_receipts_table.as_str())?,
            head: TableName::new(context.head_table.as_str())?,
            commands: TableName::new(context.commands_table.as_str())?,
            dead_letters: TableName::new(context.dead_letters_table.as_str())?,
            checkpoints: TableName::new(context.checkpoints_table.as_str())?,
            parked: TableName::new(context.parked_table.as_str())?,
            snapshots: TableName::new(context.snapshots_table.as_str())?,
            personal: TableName::new(context.personal_table.as_str())?,
            erasures: TableName::new(context.erasures_table.as_str())?,
            personal_connection: context.personal_connection.clone(),
        })
    }
}

/// Returns the tables [`migration!`](crate::migration) creates for `context`, or for the
/// default context: as the [`Lamport`] section names them, or under their default names in an
/// application without the section.
///
/// # Errors
///
/// Returns [`Error::Invalid`] for a context the section does not declare or configures on a
/// connection other than the default one, or a name that breaks its rule.
#[cfg(feature = "database-postgres")]
pub(crate) fn migration_tables(context: Option<&str>) -> Result<lamport_store::ContextTables> {
    let config = laravel::context::Context::current().and_then(|_| laravel::config().get::<Lamport>().cloned());
    let Some(config) = config else {
        let name = context.map(ContextName::new).transpose()?.unwrap_or_default();
        return lamport_store::ContextTables::new(&name);
    };
    let name = context.unwrap_or(&config.default_context);
    let declared = config
        .contexts
        .get(name)
        .ok_or_else(|| Error::Invalid(format!("the context `{name}` is not declared")))?;
    // ponytail: migrations run on the default connection unless `migrate --database` names
    // another, which a migration's transaction does not tell; compare with it when it does.
    let default = &laravel::config().database.default;
    if let Some(connection) = declared.connection.as_ref().filter(|connection| *connection != default) {
        return Err(Error::Invalid(format!(
            "the context `{name}` is on the connection `{connection}`, not the default connection \
             the migration runs on: create its tables on that connection with \
             `lamport::create_context_tables`"
        )));
    }
    postgres::tables(declared)
}

#[cfg(feature = "database-postgres")]
use lamport_core::ContextName;
