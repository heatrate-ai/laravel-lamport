//! Lamport's console commands and the ticks in queue workers.
//!
//! For durable commands: `lamport:work`, its tick, and the dead letters' commands
//! `lamport:dead-letters` and `lamport:retry`. For event processors: their tick, `lamport:replay`,
//! and the parked events' commands `lamport:parked` and `lamport:retry-parked`. For personal data:
//! `lamport:erase`.
#![expect(
    clippy::missing_errors_doc,
    reason = "a command's doc comment is its `--help` text, which an `# Errors` section doesn't belong in"
)]

use std::time::{Duration, Instant, SystemTime};

use lamport_commands::Worked;
use lamport_core::{Attempted, CommandId, CommandStatus, DeadLetter, Error, ParkedFailure};
use lamport_processors::{Processed, Progress, Replayed};
use laravel::console::{Console, command};
use laravel::task;
use laravel::time::Timestamp;
use tracing::Instrument as _;

use crate::config::{Lamport, StoreKind};
use crate::execute::{Running, running};

/// The name of the tick that works the inbox in queue workers.
pub(crate) const TICK: &str = "lamport:work";

/// The name of the tick that runs the event processors in queue workers.
pub(crate) const PROCESS_TICK: &str = "lamport:process";

/// The name of the tick that records each context's inbox depth in queue workers.
pub(crate) const MEASURE_TICK: &str = "lamport:measure";

/// How often the inbox depth is counted, by the tick and by `lamport:work`: each count is a
/// query.
pub(crate) const MEASURE_EVERY: Duration = Duration::from_secs(15);

/// The most commands a tick works in one context, so a tick ends even while commands keep
/// arriving.
// ponytail: a tick works at most this many commands per context, each interval; a larger
// backlog drains over later ticks, or faster with `lamport:work` processes.
const TICK_BATCH: usize = 100;

/// Work durable commands from the inbox until stopped.
#[command("lamport:work", long_running)]
async fn work(
    /// Work only this declared context; repeat it for several. Every declared context by default.
    #[arg(long = "context", value_name = "CONTEXT")]
    contexts: Vec<String>,
    /// The seconds to wait when no command is available, at least 1. On PostgreSQL, a submission
    /// to one of the contexts ends the wait.
    #[arg(long, value_name = "SECONDS", default_value_t = 3)]
    sleep: u64,
    /// Stop once no command is available, instead of waiting.
    #[arg(long)]
    stop_when_empty: bool,
    console: &mut Console,
) -> laravel::Result<()> {
    // Without a wait, an idle worker would query the inbox without pause.
    if sleep == 0 {
        return Err(Error::Invalid("--sleep must be at least 1 second".to_owned()).into());
    }
    let shutdown = console.trap_shutdown()?;
    let contexts = if contexts.is_empty() {
        declared()?
    } else {
        // An undeclared context fails here, before any command runs.
        for context in &contexts {
            running(Some(context.clone())).await?;
        }
        contexts
    };
    #[cfg(feature = "database-postgres")]
    let mut submissions = crate::wake::Submissions::to(&contexts);
    let mut measured: Option<Instant> = None;
    loop {
        if measured.is_none_or(|at| at.elapsed() >= MEASURE_EVERY) {
            measured = Some(Instant::now());
            for context in &contexts {
                if let Err(error) = measure(context).await {
                    console.error(format!("{context}: counting the inbox failed: {error}"));
                }
            }
        }
        let mut idle = true;
        let mut failures = Vec::new();
        // One command from each context in turn, so a busy context doesn't starve the others,
        // and a failing one doesn't stop them.
        for context in &contexts {
            match crate::work().context(context.as_str()).await {
                Ok(Some(worked)) => {
                    idle = false;
                    console.line(format!("{context} {}", describe(&worked)));
                }
                Ok(None) => {}
                Err(error) => {
                    console.error(format!("{context}: {error}"));
                    failures.push(error);
                }
            }
            if shutdown.is_requested() {
                return Ok(());
            }
        }
        if failures.len() == contexts.len() || (idle && stop_when_empty) {
            return failures.into_iter().next().map_or(Ok(()), |error| Err(error.into()));
        }
        #[cfg(feature = "database-postgres")]
        if !idle
            && let Some(submissions) = submissions.as_mut()
            && let Err(error) = submissions.read_arrived().await
        {
            console.error(format!(
                "listening for submissions failed, so polling meanwhile: {error}"
            ));
        }
        if idle {
            let pause = Duration::from_secs(sleep);
            #[cfg(feature = "database-postgres")]
            if let Some(submissions) = submissions.as_mut() {
                task::select! {
                    waited = submissions.wait(pause) => if let Err(error) = waited {
                        console.error(format!("listening for submissions failed, so polling meanwhile: {error}"));
                    },
                    () = shutdown.wait() => return Ok(()),
                }
                continue;
            }
            task::select! {
                () = task::sleep(pause) => {}
                () = shutdown.wait() => return Ok(()),
            }
        }
    }
}

/// List the dead durable commands of a context.
#[command("lamport:dead-letters")]
async fn dead_letters(
    /// The declared context; the default context if not given.
    #[arg(long)]
    context: Option<String>,
    console: &mut Console,
) -> laravel::Result<()> {
    let Running { context, store, .. } = running(context).await?;
    let letters = store.dead_letters(&context).await?;
    if letters.is_empty() {
        console.info(format!("The context `{context}` has no dead letters."));
        return Ok(());
    }
    console.table(
        ["Command", "Name", "Attempts", "Failed at", "Error"],
        letters.iter().map(row),
    );
    Ok(())
}

/// Run a dead durable command again, with all its attempts.
#[command("lamport:retry")]
async fn retry(
    /// The dead command's id, as `lamport:dead-letters` lists it.
    id: i64,
    /// The declared context; the default context if not given.
    #[arg(long)]
    context: Option<String>,
    console: &mut Console,
) -> laravel::Result<u8> {
    let Running { context, store, .. } = running(context).await?;
    if store.retry(&context, CommandId::new(id)).await? {
        console.success(format!("The command {id} will run again."));
        Ok(0)
    } else {
        console.error(format!("The context `{context}` has no dead command {id}."));
        Ok(1)
    }
}

/// Erase a subject's personal data in every declared context, such as `lamport:erase student 42`.
///
/// The events stay, with their tags; the subject's personal fields read as erased from then on.
/// Only data kept under exactly this key and value is erased, so run it for each key that names the
/// person. A durable command with the data that has not finished settles as dead instead. Each
/// context that held some of the data loses its snapshots and gets a `PersonalDataErased` event, so
/// processors can delete their copies. Running it again erases only data written
/// since. It refuses the memory store, which keeps its events in the process that appended them.
#[command("lamport:erase")]
async fn erase(
    /// The key of the subject's tag, such as `student`.
    key: String,
    /// The subject's identifier, the value of its tag.
    value: String,
    console: &mut Console,
) -> laravel::Result<()> {
    if on_memory() {
        return Err(laravel::Error::msg(
            "`lamport:erase` needs the PostgreSQL store: the memory store keeps its events in the \
             process that appended them, so call `lamport::erase` there",
        ));
    }
    let subject = lamport_core::Tag::new(key, value)?;
    let shown = format!("`{}={}`", subject.key, subject.value);
    match crate::erase(subject).await? {
        0 => console.line(format!("{shown} has no personal data left to erase.")),
        1 => console.success(format!("Erased the personal data of {shown} in 1 event or command.")),
        erased => console.success(format!(
            "Erased the personal data of {shown} in {erased} events and commands."
        )),
    }
    Ok(())
}

/// Empty an event processor's read model and build it again from the first event.
///
/// It refuses the memory store: this process's memory store holds none of the events another
/// process appended, so a replay here would only empty the read model.
#[command("lamport:replay")]
async fn replay(
    /// The processor's name.
    processor: String,
    console: &mut Console,
) -> laravel::Result<u8> {
    if on_memory() {
        return Err(laravel::Error::msg(
            "`lamport:replay` needs the PostgreSQL store: the memory store keeps its events in the \
             process that appended them, so call `lamport::replay` there",
        ));
    }
    let replayed = crate::replay(&processor).await?;
    let progress = match replayed {
        Replayed::NotRewound { error, .. } => {
            console.error(format!(
                "Replaying `{processor}` failed: its reset failed, so nothing changed: {error}"
            ));
            return Ok(1);
        }
        Replayed::Rewound(processed) => processed.progress,
    };
    match progress {
        Progress::Advanced {
            to, applied, parked, ..
        } => {
            let events = if applied == 1 { "event" } else { "events" };
            let parked = if parked == 0 {
                String::new()
            } else {
                format!(" and {parked} parked")
            };
            console.success(format!(
                "Replayed `{processor}`: {applied} {events} applied{parked}, up to position {to}."
            ));
            Ok(0)
        }
        Progress::Busy => {
            console.info(format!(
                "Rewound `{processor}`; a queue worker is building its read model again."
            ));
            Ok(0)
        }
        Progress::Failed { error } => {
            console.error(format!(
                "Rebuilding `{processor}` failed: {error}. Its read model was emptied and holds the \
                 events applied before the failure; queue workers go on from there."
            ));
            Ok(1)
        }
    }
}

/// List the events that event processors parked because applying them failed.
///
/// Each comes with its position, name, attempts, next try, how many events wait for it, and its
/// last error; never its payload.
#[command("lamport:parked")]
async fn parked(
    /// The processor's name; every registered processor if not given.
    processor: Option<String>,
    console: &mut Console,
) -> laravel::Result<()> {
    let parked = crate::parked(processor.as_deref()).await?;
    let rows: Vec<[String; 7]> = parked
        .iter()
        .flat_map(|parked| {
            parked
                .failures
                .iter()
                .map(|failure| parked_row(&parked.processor, failure))
        })
        .collect();
    if rows.is_empty() {
        console.info(processor.map_or_else(
            || "No event processor has parked events.".to_owned(),
            |processor| format!("The processor `{processor}` has no parked events."),
        ));
        return Ok(());
    }
    console.table(
        [
            "Processor",
            "Position",
            "Event",
            "Attempts",
            "Next try",
            "Waiting",
            "Error",
        ],
        rows,
    );
    Ok(())
}

/// Show where each event processor is: its checkpoint, how far behind, and what it parked.
///
/// It refuses the memory store: this process's memory store holds none of what the processors in
/// another process did.
#[command("lamport:processors")]
async fn processors(
    /// The processor's name; every registered processor if not given.
    processor: Option<String>,
    console: &mut Console,
) -> laravel::Result<()> {
    if on_memory() {
        return Err(laravel::Error::msg(
            "`lamport:processors` needs the PostgreSQL store: the memory store keeps what processors \
             did in the process that runs them, so call `lamport::processors` there",
        ));
    }
    let found = crate::processors(processor.as_deref()).await?;
    if found.is_empty() {
        console.info("No event processor is registered.");
        return Ok(());
    }
    let rows: Vec<[String; 8]> = found
        .iter()
        .map(|state| {
            let status = &state.status;
            [
                state.processor.to_string(),
                state.context.to_string(),
                status.position.to_string(),
                status.head.to_string(),
                status.behind().to_string(),
                state
                    .park_by
                    .as_ref()
                    .map_or_else(|| "-".to_owned(), ToString::to_string),
                status.failed.to_string(),
                status.waiting.to_string(),
            ]
        })
        .collect();
    console.table(
        [
            "Processor",
            "Context",
            "Position",
            "Head",
            "Behind",
            "Parks by",
            "Failed",
            "Waiting",
        ],
        rows,
    );
    Ok(())
}

/// Returns whether the application runs on the memory store, which keeps everything in the
/// process that wrote it, so a console command's own process sees none of it.
fn on_memory() -> bool {
    laravel::config()
        .get::<Lamport>()
        .is_some_and(|config| config.store == StoreKind::Memory)
}

/// Try again at once every event an event processor parked because applying it failed.
///
/// The processor's next run tries them first; one that fails again waits as long as its attempts
/// say.
#[command("lamport:retry-parked")]
async fn retry_parked(
    /// The processor's name.
    processor: String,
    console: &mut Console,
) -> laravel::Result<()> {
    let due = crate::retry_parked(&processor).await?;
    if due == 0 {
        console.info(format!("The processor `{processor}` has no failed events."));
    } else {
        let events = if due == 1 { "event" } else { "events" };
        console.success(format!(
            "{due} failed {events} of `{processor}` will be tried again at its next run."
        ));
    }
    Ok(())
}

/// Works the inbox of every declared context, in a queue worker's tick.
///
/// A context whose inbox fails is logged and left for the next tick, and the others are worked.
///
/// # Errors
///
/// Returns an error if Lamport's config is not set, and the first context's error, after
/// working the others, if the store fails.
pub(crate) async fn tick() -> laravel::Result<()> {
    let mut failed = None;
    for context in declared()? {
        if let Err(error) = work_batch(&context).await {
            failed.get_or_insert(error);
        }
    }
    failed.map_or(Ok(()), Err)
}

/// Works up to a tick's batch of the durable commands available in `context`.
///
/// # Errors
///
/// Returns the error, which it logs, if `context` is not declared or the store fails.
pub(crate) async fn work_batch(context: &str) -> laravel::Result<()> {
    for _ in 0..TICK_BATCH {
        match crate::work().context(context).await {
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(error) => {
                tracing::error!(context = %context, error = %error, "working a context's durable commands failed");
                return Err(error.into());
            }
        }
    }
    Ok(())
}

/// Records the inbox depth of every declared context, and how many events each registered
/// processor parked, in a queue worker's tick.
///
/// A context or processor whose count fails is logged, and the others are counted.
///
/// # Errors
///
/// Returns an error if Lamport's config is not set, and the first context's error, after
/// counting the others.
pub(crate) async fn measure_tick() -> laravel::Result<()> {
    let mut failed = None;
    for context in declared()? {
        if let Err(error) = measure(&context).await {
            tracing::error!(context = %context, error = %error, "counting a context's inbox failed");
            failed.get_or_insert(error);
        }
    }
    if let Err(error) = crate::process::measure()
        .instrument(lamport_store::trace::untraced())
        .await
    {
        failed.get_or_insert(error.into());
    }
    failed.map_or(Ok(()), Err)
}

/// Counts the inbox of `context`, which records its depth, in no trace.
///
/// # Errors
///
/// Returns an error if `context` is not declared or the store fails.
async fn measure(context: &str) -> laravel::Result<()> {
    let Running { context, store, .. } = running(Some(context.to_owned())).await?;
    store
        .inbox_depth(&context)
        .instrument(lamport_store::trace::untraced())
        .await?;
    Ok(())
}

/// Runs every registered event processor, in a queue worker's tick.
///
/// A processor that fails is logged by the runner and tried again on the next tick; the others
/// run meanwhile.
///
/// # Errors
///
/// Returns an error if Lamport's config is not set, and one that names the first processor to
/// fail, after running the others.
pub(crate) async fn process_tick() -> laravel::Result<()> {
    first_failure(crate::process().await?)
}

/// Returns an error that names the first processor that failed, if one did.
///
/// # Errors
///
/// Returns that error.
pub(crate) fn first_failure(processed: Vec<Processed>) -> laravel::Result<()> {
    let failed = processed.into_iter().find_map(|processed| match processed.progress {
        // Laravel exports this text with the tick's span, and the processor's error can quote
        // an event; the runner has logged it.
        Progress::Failed { .. } => Some(format!("the processor `{}` failed", processed.processor)),
        Progress::Advanced { .. } | Progress::Busy => None,
    });
    match failed {
        Some(error) => Err(laravel::Error::msg(error)),
        None => Ok(()),
    }
}

/// Returns the names of the contexts Lamport's config declares.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if the config is not set.
fn declared() -> Result<Vec<String>, Error> {
    laravel::config()
        .get::<Lamport>()
        .map(|config| config.contexts.keys().cloned().collect())
        .ok_or_else(|| Error::Invalid("Lamport's config is not set: install LamportServiceProvider".to_owned()))
}

/// Describes how an attempt left its command, for `lamport:work`'s output.
fn describe(worked: &Worked) -> String {
    let ended = match (&worked.outcome, worked.settled) {
        (_, None) => "its lease ran out, so the worker that claimed it again decides".to_owned(),
        (Attempted::Failed(error), Some(CommandStatus::Rejected)) => format!("rejected: {error}"),
        (Attempted::Failed(error), Some(CommandStatus::Pending)) => format!("failed, to run again: {error}"),
        (Attempted::Failed(error), Some(CommandStatus::Dead)) => format!("dead: {error}"),
        (_, Some(status)) => status.to_string(),
    };
    format!("#{} {}, attempt {}: {ended}", worked.id, worked.name, worked.attempts)
}

/// Returns a parked event's cells, its next try in UTC to the second.
fn parked_row(processor: &lamport_core::ProcessorName, failure: &ParkedFailure) -> [String; 7] {
    [
        processor.to_string(),
        failure.position.to_string(),
        failure.name.to_string(),
        failure.attempts.to_string(),
        utc(failure.retry_at),
        failure.waiting.to_string(),
        failure.error.clone(),
    ]
}

/// Returns `time` in UTC to the second, or `?` if it is out of range.
fn utc(time: SystemTime) -> String {
    Timestamp::try_from(time).map_or_else(
        |_| "?".to_owned(),
        |time| time.strftime("%Y-%m-%d %H:%M:%S").to_string(),
    )
}

/// Returns a dead letter's cells, its failure time in UTC to the second.
fn row(letter: &DeadLetter) -> [String; 5] {
    let failed_at = utc(letter.failed_at);
    [
        letter.command.to_string(),
        letter.name.to_string(),
        letter.attempts.to_string(),
        failed_at,
        letter.error.clone(),
    ]
}
