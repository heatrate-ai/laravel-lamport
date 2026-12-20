//! The runner: each registered processor applies its new events in batches until caught up.
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::unreachable,
    clippy::indexing_slicing
)]

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::pin;
use std::task::Poll;

use lamport_core::{Batch, ContextName, Error, Parked, Position, ProcessorName, Result, StoredEvent, TagKey};
use lamport_store::{Store, trace};
use tracing::{Instrument as _, Span};

use crate::Processors;
use crate::registry::Erased;

/// The most selected events a batch applies in one transaction.
const BATCH: usize = 100;

/// The most batches one processor applies in one run, so a run ends while events keep coming.
// ponytail: a run applies at most BATCH * MAX_BATCHES events a processor; a larger backlog
// catches up over later runs.
const MAX_BATCHES: usize = 100;

/// How one run of an event processor went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Processed {
    /// The processor's name.
    pub processor: ProcessorName,
    /// What the run did.
    pub progress: Progress,
}

/// What a run of an event processor did: applied events, found it busy, or failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    /// The processor applied `applied` events and parked `parked`, and its checkpoint moved from
    /// `from` to `to`.
    Advanced {
        /// The checkpoint before the run: the first event not yet applied.
        from: Position,
        /// The checkpoint after it.
        to: Position,
        /// How many selected events were applied.
        applied: usize,
        /// How many selected events were parked: those that failed, and those waiting behind a
        /// parked one. Always zero without [`PARK_BY`](crate::Processor::PARK_BY).
        parked: usize,
    },
    /// Another worker holds the processor's checkpoint, so this run applied nothing.
    Busy,
    /// The run failed with `error`: the failing batch rolled back, and the checkpoint stayed
    /// where the batches before it left it. A panic in the processor is such a failure. A processor
    /// that parks fails only at an event it can't park, and keeps what it applied before it.
    Failed {
        /// What failed, as text.
        error: String,
    },
}

/// How a replay went: its reset failed and nothing changed, or the read model was emptied and
/// rebuilt as far as its [`Processed`] says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Replayed {
    /// The processor's `reset` failed, so its read model and checkpoint are as they were.
    NotRewound {
        /// The processor's name.
        processor: ProcessorName,
        /// What failed, as text.
        error: String,
    },
    /// The read model was emptied and the checkpoint set back to the first event. The rebuild
    /// went as the [`Processed`] says: caught up, taken over by another worker, or stopped at
    /// a failing event, with the read model holding the events before it.
    Rewound(Processed),
}

/// Runs every processor in `processors` on `store` until it is caught up, each on its own.
///
/// A processor without a context reads `default`. Each applies the events its criteria select
/// after its checkpoint, in batches of 100, each batch in one transaction with its checkpoint,
/// at most 100 batches a run. A processor that fails or panics, or whose checkpoint another
/// worker holds, does not stop the others; its [`Processed`] says so.
///
/// A processor that names a tag to [`PARK_BY`](crate::Processor::PARK_BY) parks an event it fails to
/// apply and goes on. Each such failure is logged.
pub async fn process(store: &Store, processors: &Processors, default: &ContextName) -> Vec<Processed> {
    process_reading(store, processors, default, |_| true).await
}

/// Runs the processors in `processors` that read a context `reads` accepts, as [`process`] runs
/// them all.
///
/// `reads` gets the name of the context each processor reads: its own, or `default`. Queue
/// workers run the processors of the contexts an append woke this way.
pub async fn process_reading(
    store: &Store,
    processors: &Processors,
    default: &ContextName,
    reads: impl Fn(&str) -> bool,
) -> Vec<Processed> {
    let mut processed = Vec::new();
    for (name, context, processor) in processors.entries() {
        if !reads(context.unwrap_or(default.as_str())) {
            continue;
        }
        let progress = match run(store, name, context, default, processor).await {
            Ok(ran) => ran.progress(),
            Err(error) => Progress::Failed {
                error: error.to_string(),
            },
        };
        if let Progress::Failed { error } = &progress {
            // In no span: Laravel can export a log line with the span it is in, and the error can
            // quote an event.
            tracing::error!(parent: None, processor = name, error = %error, "an event processor failed");
        }
        match ProcessorName::new(name) {
            Ok(processor) => processed.push(Processed { processor, progress }),
            // Boot refuses such a name, so only a registry that skipped the check gets here.
            Err(error) => tracing::error!(processor = name, error = %error, "an event processor has an invalid name"),
        }
    }
    processed
}

/// Empties the read model of the processor named `name` and builds it again from the first
/// event, in `store`.
///
/// The processor's [`reset`](crate::Processor::reset) and the rewind of its checkpoint to the
/// first event commit together, after any batch a worker is applying; a failed reset changes
/// nothing ([`Replayed::NotRewound`]). The processor then runs until it is caught up, however
/// many batches that takes ([`Replayed::Rewound`]). A processor without a context reads
/// `default`.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if no processor is named `name`, and an error if the store fails
/// to rewind.
pub async fn replay(store: &Store, processors: &Processors, default: &ContextName, name: &str) -> Result<Replayed> {
    let Some((context, processor)) = processors.find(name) else {
        return Err(Error::Invalid(format!("no processor is named `{name}`")));
    };
    let name = ProcessorName::new(name)?;
    let context_name = context.map(ContextName::new).transpose()?;
    let context_name = context_name.as_ref().unwrap_or(default);
    if let Err(error) = store
        .rewind(context_name, &name, async || {
            caught(async { processor.reset().await }, laravel::Error::msg).await
        })
        .await?
    {
        return Ok(Replayed::NotRewound {
            processor: name,
            error: error.to_string(),
        });
    }
    Ok(Replayed::Rewound(
        catch_up(store, processors, default, name.as_str()).await?,
    ))
}

/// Runs the processor named `name` in `store` until it is caught up, however many batches that
/// takes.
///
/// A processor without a context reads `default`. It stops early if another worker holds the
/// processor's checkpoint, or a batch fails; its [`Processed`] says so.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if no processor is named `name`, and an error if the processor's
/// criteria break a rule or the store fails.
pub async fn catch_up(store: &Store, processors: &Processors, default: &ContextName, name: &str) -> Result<Processed> {
    let Some((context, processor)) = processors.find(name) else {
        return Err(Error::Invalid(format!("no processor is named `{name}`")));
    };
    let mut total: Option<Advanced> = None;
    let progress = loop {
        let ran = run(store, name, context, default, processor).await?;
        if let Some(advanced) = ran.advanced {
            total = Some(advanced.after(total));
        }
        match ran.stopped {
            Stopped::AtCap => {}
            Stopped::CaughtUp => {
                break total.map_or(Progress::Busy, Advanced::progress);
            }
            // Another worker goes on from where this one stopped, so this one did not catch up.
            Stopped::Busy => break Progress::Busy,
            Stopped::Failed(error) => break Progress::Failed { error },
        }
    };
    Ok(Processed {
        processor: ProcessorName::new(name)?,
        progress,
    })
}

/// Why a run of one processor stopped.
enum Stopped {
    /// Its last batch was not full: it applied every event there was.
    CaughtUp,
    /// It applied [`MAX_BATCHES`] full batches, and more events may be waiting.
    AtCap,
    /// Another worker held its checkpoint.
    Busy,
    /// A batch failed with this error, as text, and rolled back.
    Failed(String),
}

/// What the batches of a run did: the checkpoint they moved from and to, with how many events they
/// applied and parked.
#[derive(Clone, Copy)]
struct Advanced {
    from: Position,
    to: Position,
    applied: usize,
    parked: usize,
}

impl Advanced {
    /// Returns these batches together with those `before` them.
    fn after(self, before: Option<Self>) -> Self {
        before.map_or(self, |before| Self {
            from: before.from,
            to: self.to,
            applied: before.applied.saturating_add(self.applied),
            parked: before.parked.saturating_add(self.parked),
        })
    }

    const fn progress(self) -> Progress {
        Progress::Advanced {
            from: self.from,
            to: self.to,
            applied: self.applied,
            parked: self.parked,
        }
    }
}

/// What a run of one processor did: what its batches did, if any committed, and why it stopped.
struct Ran {
    advanced: Option<Advanced>,
    stopped: Stopped,
}

impl Ran {
    /// Returns the run as one [`Progress`]: a failure, else what it applied, else busy.
    fn progress(self) -> Progress {
        match (self.stopped, self.advanced) {
            (Stopped::Failed(error), _) => Progress::Failed { error },
            (_, Some(advanced)) => advanced.progress(),
            (_, None) => Progress::Busy,
        }
    }
}

/// Runs `call`, one of a processor's own methods, and returns a panic in it as an `error`.
///
/// A worker catches a panic too, but only around the whole tick, where it would stop every
/// processor after this one, each time. Caught here, the store treats the call as one that
/// failed, and on `PostgreSQL` rolls back what it wrote.
///
/// # Errors
///
/// Returns the error of `call`, or `error` with the panic's message.
async fn caught<T, E>(call: impl Future<Output = Result<T, E>>, error: impl FnOnce(String) -> E) -> Result<T, E> {
    let mut call = pin!(call);
    let ended = std::future::poll_fn(|cx| {
        catch_unwind(AssertUnwindSafe(|| call.as_mut().poll(cx))).map_or_else(
            |panic| Poll::Ready(Err(panicked(panic.as_ref()))),
            |polled| polled.map(Ok),
        )
    })
    .await;
    ended.unwrap_or_else(|panicked| Err(error(panicked)))
}

/// Says that the processor panicked, with the panic's message if it is text.
fn panicked(panic: &(dyn Any + Send)) -> String {
    panic
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| panic.downcast_ref::<&str>().copied())
        .map_or_else(|| "it panicked".to_owned(), |message| format!("it panicked: {message}"))
}

/// Applies `events` to the read model of `processor`, in the current span, which fails with them.
///
/// # Errors
///
/// Returns the first error of the processor, or its panic as one.
async fn apply(processor: &dyn Erased, events: &[&StoredEvent]) -> laravel::Result<()> {
    for event in events {
        if let Err(error) = caught(async { processor.apply(event).await }, laravel::Error::msg).await {
            // The error is the application's, and its message can quote the event.
            Span::current()
                .record("otel.status_code", "error")
                .record("error.type", "_OTHER");
            return Err(error);
        }
    }
    Ok(())
}

/// Returns the span of a batch of `events` events, beneath `parent`, named after the processor.
fn span(parent: &Span, context: &ContextName, processor: &ProcessorName, events: usize) -> Span {
    tracing::info_span!(
        parent: parent.id(),
        "lamport.apply",
        context = %context,
        events,
        otel.name = %processor,
        otel.status_code = tracing::field::Empty,
        error.type = tracing::field::Empty,
        sentry.name = %processor,
    )
}

/// Logs each of the events `processor` `parked` because applying it failed, and each parked one it
/// `retried` that failed again; those waiting behind them only follow from it.
///
/// In no span, since Laravel can export a log line with the span it is in, and the error can quote
/// the event.
fn log(processor: &ProcessorName, parked: &[Parked], retried: &[Parked]) {
    for event in parked {
        if let Some(error) = &event.error {
            tracing::error!(
                parent: None,
                processor = %processor,
                position = %event.position,
                error = %error,
                "an event processor failed to apply an event and parked it"
            );
        }
    }
    for event in retried {
        tracing::error!(
            parent: None,
            processor = %processor,
            position = %event.position,
            attempts = event.attempts,
            error = %event.error.as_deref().unwrap_or_default(),
            "an event processor failed again to apply a parked event"
        );
    }
}

/// Runs one processor until it is caught up, or for at most [`MAX_BATCHES`] batches.
///
/// A batch's events are applied in a span of their own. How the runner looks for them, and how it
/// keeps the checkpoint, isn't traced, so a run with nothing to apply exports nothing.
///
/// # Errors
///
/// Returns an error if the processor's name, context, or criteria break a rule, or the store
/// fails.
async fn run(
    store: &Store,
    name: &str,
    context: Option<&str>,
    default: &ContextName,
    processor: &dyn Erased,
) -> Result<Ran> {
    let name = ProcessorName::new(name)?;
    let context = context.map(ContextName::new).transpose()?;
    let context = context.as_ref().unwrap_or(default);
    let criteria = caught(async { processor.criteria() }, Error::Internal).await?;
    let park_by = processor.park_by().map(TagKey::new).transpose()?;
    let caller = Span::current();
    let mut advanced: Option<Advanced> = None;
    let mut stopped = Stopped::AtCap;
    for _ in 0..MAX_BATCHES {
        let batch = store
            .process(context, &name, &criteria, BATCH, park_by.as_ref(), async |events| {
                if events.is_empty() {
                    return Ok(());
                }
                apply(processor, events)
                    .instrument(span(&caller, context, &name, events.len()))
                    .await
            })
            .instrument(trace::untraced())
            .await?;
        match batch {
            Batch::Busy => {
                stopped = Stopped::Busy;
                break;
            }
            Batch::Failed(error) => {
                stopped = Stopped::Failed(error.to_string());
                break;
            }
            Batch::Stopped {
                to,
                parked,
                retried,
                error,
                ..
            } => {
                log(&name, &parked, &retried);
                stopped = Stopped::Failed(error.map_or_else(
                    || {
                        let key = park_by.as_ref().map_or("", TagKey::as_str);
                        format!("the event at position {to} has no `{key}` tag, so it waits until nothing is parked")
                    },
                    |error| error.to_string(),
                ));
                break;
            }
            Batch::Applied {
                from,
                to,
                applied,
                parked,
                retried,
                head,
            } => {
                log(&name, &parked, &retried);
                let batch = Advanced {
                    from,
                    to,
                    applied,
                    parked: parked.len(),
                };
                advanced = Some(batch.after(advanced));
                // A batch whose retries took its room reads no new events, so it reaches the head
                // only if there are none.
                let settled = batch.applied.saturating_add(batch.parked).saturating_add(retried.len());
                if settled < BATCH && to == head {
                    stopped = Stopped::CaughtUp;
                    break;
                }
            }
        }
    }
    Ok(Ran { advanced, stopped })
}
