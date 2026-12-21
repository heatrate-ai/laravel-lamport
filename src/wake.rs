//! Waking on commits, on PostgreSQL.
//!
//! Queue workers run processors and durable commands as soon as an append or a submission
//! commits, in the tick `lamport:wake`, and `lamport:work` works a submission at once, instead of
//! at their next poll.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use futures_util::future::select_all;
use lamport_core::Error;
use lamport_store::{Channel, Listener, Notification};

use crate::config::{ContextConfig, Lamport, StoreKind};

/// The name of the tick that waits for notifications in queue workers.
pub(crate) const TICK: &str = "lamport:wake";

/// The longest one run of the tick waits for a notification.
const LONGEST: Duration = Duration::from_secs(30);

/// How long the tick waits at a time between looks at whether the worker is stopping.
const SLICE: Duration = Duration::from_secs(1);

/// How long after a connection fails the tick opens another.
const REOPEN_AFTER: Duration = Duration::from_secs(5);

/// The tick's listening connections, kept from one run to the next.
#[derive(Clone, Debug, Default)]
pub(crate) struct Wakes(Arc<Mutex<Listening>>);

/// The connections, and when the last one failed.
#[derive(Debug, Default)]
struct Listening {
    listeners: Vec<Listener>,
    failed_at: Option<Instant>,
}

/// Waits up to 30 seconds for notifications, then runs the processors that read a woken context
/// and works a woken context's inbox.
///
/// Its first run opens a listening connection for each database the declared contexts use, and
/// catches up on every context, since what committed before it listened woke no one. After a
/// connection fails, the next run opens them again no sooner than five seconds later, and the
/// three-second ticks carry on meanwhile. A run ends within a second once the worker begins to
/// stop.
///
/// # Errors
///
/// Returns an error if Lamport's config is not set, a connection fails, or a woken processor or
/// inbox fails, after running the others.
pub(crate) async fn tick() -> laravel::Result<()> {
    let config = laravel::config()
        .get::<Lamport>()
        .cloned()
        .ok_or_else(|| Error::Invalid("Lamport's config is not set: install LamportServiceProvider".to_owned()))?;
    let wakes = laravel::container::resolve::<Wakes>().await?;
    // Runs never overlap, so the connections leave the lock for the run; a run cut off at
    // shutdown drops them.
    let mut listening = std::mem::take(&mut *wakes.0.lock().unwrap_or_else(PoisonError::into_inner));
    let ran = run(&config, &mut listening).await;
    *wakes.0.lock().unwrap_or_else(PoisonError::into_inner) = listening;
    ran
}

/// Runs the tick once with `listening`'s connections, opening them first if there are none.
///
/// # Errors
///
/// Returns an error if a connection fails, or a woken processor or inbox fails.
async fn run(config: &Lamport, listening: &mut Listening) -> laravel::Result<()> {
    if listening.listeners.is_empty() {
        if let Some(failed_at) = listening.failed_at
            && !paused_until(failed_at + REOPEN_AFTER).await
        {
            return Ok(());
        }
        match open(config.contexts.values(), &[Channel::Events, Channel::Commands]).await {
            Ok(listeners) => {
                *listening = Listening {
                    listeners,
                    failed_at: None,
                }
            }
            Err(error) => {
                listening.failed_at = Some(Instant::now());
                return Err(error.into());
            }
        }
        let every: BTreeSet<String> = config.contexts.keys().cloned().collect();
        return woken(&every, &every).await;
    }
    match wait(&mut listening.listeners).await {
        Ok(notifications) => {
            let (events, commands) = declared(config, notifications);
            woken(&events, &commands).await
        }
        Err(error) => {
            *listening = Listening {
                listeners: Vec::new(),
                failed_at: Some(Instant::now()),
            };
            Err(error.into())
        }
    }
}

/// Opens a connection that listens on `channels` for each database `contexts` use: each
/// connection, with the listen URL its contexts give.
///
/// # Errors
///
/// Returns the first connection's error.
async fn open<'a>(
    contexts: impl Iterator<Item = &'a ContextConfig>,
    channels: &[Channel],
) -> Result<Vec<Listener>, Error> {
    let databases: BTreeSet<(Option<&str>, Option<&str>)> = contexts
        .map(|context| (context.connection.as_deref(), context.listen_url.as_deref()))
        .collect();
    let mut listeners = Vec::with_capacity(databases.len());
    for (connection, listen_url) in databases {
        let mut listener = Listener::open(connection, listen_url).await?;
        for channel in channels {
            listener.listen(*channel).await?;
        }
        listeners.push(listener);
    }
    Ok(listeners)
}

/// Waits up to [`LONGEST`] for notifications on any of `listeners`, and returns them, or none
/// once the time is up or the worker begins to stop.
///
/// # Errors
///
/// Returns a connection's error.
async fn wait(listeners: &mut [Listener]) -> Result<Vec<Notification>, Error> {
    let deadline = Instant::now() + LONGEST;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || stopping() {
            return Ok(Vec::new());
        }
        let received = wait_any(listeners, left.min(SLICE)).await?;
        if !received.is_empty() {
            return Ok(received);
        }
    }
}

/// Waits up to `longest` for notifications on any of `listeners`, and returns the first that
/// arrive, or none.
///
/// # Errors
///
/// Returns a connection's error.
async fn wait_any(listeners: &mut [Listener], longest: Duration) -> Result<Vec<Notification>, Error> {
    let (received, _, _) = select_all(listeners.iter_mut().map(|listener| Box::pin(listener.wait(longest)))).await;
    received
}

/// What `lamport:work` listens to: submissions to its contexts, on PostgreSQL while
/// notifications are on.
#[derive(Debug)]
pub(crate) struct Submissions {
    contexts: BTreeSet<String>,
    listening: Listening,
}

impl Submissions {
    /// Listens for submissions to `contexts`, or returns `None` when nothing would notify them.
    pub(crate) fn to(contexts: &[String]) -> Option<Self> {
        let config = laravel::config();
        let config = config.get::<Lamport>()?;
        (config.store == StoreKind::Postgres && config.notify).then(|| Self {
            contexts: contexts.iter().cloned().collect(),
            listening: Listening::default(),
        })
    }

    /// Reads what has arrived without waiting, for `lamport:work` to call while it is busy: a
    /// connection that nobody reads holds back PostgreSQL's notification queue for every
    /// database on the server.
    ///
    /// # Errors
    ///
    /// Returns an error if a connection is lost.
    pub(crate) async fn read_arrived(&mut self) -> Result<(), Error> {
        for listener in &mut self.listening.listeners {
            if let Err(error) = listener.wait(Duration::ZERO).await {
                self.listening = Listening {
                    listeners: Vec::new(),
                    failed_at: Some(Instant::now()),
                };
                return Err(error);
            }
        }
        Ok(())
    }

    /// Waits up to `longest`, or less once a submission to one of the contexts commits.
    ///
    /// It opens the listening connections first if there are none, and then returns at once,
    /// since what was submitted before they listened woke no one. After a connection fails, it
    /// opens them again no sooner than five seconds later, and only waits meanwhile.
    ///
    /// # Errors
    ///
    /// Returns an error if a connection fails to open or is lost.
    pub(crate) async fn wait(&mut self, longest: Duration) -> Result<(), Error> {
        let deadline = Instant::now() + longest;
        if self.listening.listeners.is_empty() {
            if self
                .listening
                .failed_at
                .is_some_and(|failed_at| failed_at.elapsed() < REOPEN_AFTER)
            {
                laravel::task::sleep(longest).await;
                return Ok(());
            }
            let config = laravel::config();
            let config = config.get::<Lamport>().ok_or_else(|| {
                Error::Invalid("Lamport's config is not set: install LamportServiceProvider".to_owned())
            })?;
            let contexts = config
                .contexts
                .iter()
                .filter(|(name, _)| self.contexts.contains(*name))
                .map(|(_, context)| context);
            return match open(contexts, &[Channel::Commands]).await {
                Ok(listeners) => {
                    self.listening = Listening {
                        listeners,
                        failed_at: None,
                    };
                    Ok(())
                }
                Err(error) => {
                    self.listening.failed_at = Some(Instant::now());
                    Err(error)
                }
            };
        }
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            match wait_any(&mut self.listening.listeners, left).await {
                Ok(received) => {
                    if received
                        .iter()
                        .any(|notification| self.contexts.contains(&notification.payload))
                    {
                        return Ok(());
                    }
                }
                Err(error) => {
                    self.listening = Listening {
                        listeners: Vec::new(),
                        failed_at: Some(Instant::now()),
                    };
                    return Err(error);
                }
            }
        }
    }
}

/// Waits until `until`, and returns whether it got there before the worker began to stop.
async fn paused_until(until: Instant) -> bool {
    loop {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return true;
        }
        if stopping() {
            return false;
        }
        laravel::task::sleep(left.min(SLICE)).await;
    }
}

/// Returns whether the application has begun to shut down.
// ponytail: Laravel for Rust shows shutdown to a package only by refusing `task::background`, so
// the tick asks once a second, starting a task that does nothing, and a stopping worker waits up
// to a second for it. Await the framework's shutdown signal once it offers one.
fn stopping() -> bool {
    // Laravel gives each background task a span, which would be exported every second: with no
    // subscriber, the probe's span is never created.
    tracing::subscriber::with_default(tracing::subscriber::NoSubscriber::default(), || {
        laravel::task::background(async { Ok(()) }).is_err()
    })
}

/// Returns the declared contexts that `notifications` woke: those with new events, and those
/// with new durable commands.
fn declared(config: &Lamport, notifications: Vec<Notification>) -> (BTreeSet<String>, BTreeSet<String>) {
    let (mut events, mut commands) = (BTreeSet::new(), BTreeSet::new());
    for Notification { channel, payload } in notifications {
        if !config.contexts.contains_key(&payload) {
            continue;
        }
        match channel {
            Channel::Events => events.insert(payload),
            Channel::Commands => commands.insert(payload),
        };
    }
    (events, commands)
}

/// Runs the processors that read one of `events`, and works the inbox of each of `commands`.
///
/// # Errors
///
/// Returns an error that names the first processor to fail, or else the first inbox's error,
/// after running the others.
async fn woken(events: &BTreeSet<String>, commands: &BTreeSet<String>) -> laravel::Result<()> {
    let mut failed = None;
    if !events.is_empty()
        && let Err(error) = crate::process::process_reading(events)
            .await
            .map_err(laravel::Error::from)
            .and_then(crate::console::first_failure)
    {
        failed = Some(error);
    }
    for context in commands {
        if let Err(error) = crate::console::work_batch(context).await {
            failed.get_or_insert(error);
        }
    }
    failed.map_or(Ok(()), Err)
}
