//! `measure`: what a context's size costs its appends, reads, and folds.

use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use lamport::config::Lamport;
use lamport::{
    Append, Condition, ContextName, Criterion, Decider, Event, EventName, Events, Metadata, NewEvent, Position, Store,
    StoredEvent, Tag,
};
use laravel::console::{Console, command};

use crate::workbench::events::CourseDefined;

/// Time appends, reads, and a fold in the default context, loaded with `load`.
///
/// Run it on a small context and on a large one, and compare. Each append defines a course of
/// its own, on condition that nobody defined it since the context was read, and stays. Each read
/// is of one loaded course's events, as a command that folds them makes it.
#[command("measure")]
pub async fn measure(
    /// How many conditional appends to time.
    #[arg(long, default_value_t = 2000)]
    appends: u32,
    /// How many reads of a course to time.
    #[arg(long, default_value_t = 2000)]
    reads: u32,
    /// How many courses `load` left, from `load-0` on: the reads go through them in turn.
    #[arg(long, default_value_t = 100, value_parser = laravel::console::clap::value_parser!(u32).range(1..))]
    courses: u32,
    /// A course to fold with a command that keeps no snapshots, such as `load-big`.
    #[arg(long)]
    fold: Option<String>,
    console: &mut Console,
) -> laravel::Result<u8> {
    let store = laravel::container::resolve::<Store>().await?;
    let context = ContextName::new(&laravel::config().section::<Lamport>().default_context)?;
    let mut rows = Vec::new();

    if appends > 0 {
        let times = time_appends(&store, &context, appends).await?;
        rows.push(row("A conditional append".to_owned(), times));
    }
    if reads > 0 {
        let (events, times) = match time_reads(&store, &context, reads, courses).await? {
            Ok(read) => read,
            Err(course) => {
                console.error(format!(
                    "The course `{course}` holds no events. Pass in `--courses` how many `load` left."
                ));
                return Ok(1);
            }
        };
        rows.push(row(format!("A read of a course of {events} events"), times));
    }
    if !rows.is_empty() {
        console.table(
            ["Measured", "Runs", "Median, µs", "99th percentile, µs", "Mean, µs"],
            rows,
        );
    }

    if let Some(course) = fold {
        let folded = Arc::new(AtomicU64::new(0));
        let started = Instant::now();
        lamport::execute(Count {
            course: course.clone(),
            folded: Arc::clone(&folded),
        })
        .await?;
        console.info(format!(
            "Folded the {} events of `{course}` in {} ms.",
            folded.load(Ordering::Relaxed),
            started.elapsed().as_millis()
        ));
    }
    Ok(0)
}

/// Selects the definition of `course`.
fn definition_of(course: &str) -> lamport::Result<Vec<Criterion>> {
    Ok(vec![Criterion {
        names: vec![EventName::new(CourseDefined::NAME)?],
        tags: vec![Tag::new("course", course)?],
    }])
}

/// Times `runs` appends, each of a course's definition on condition that it has none yet.
///
/// The read that gives an append its marker is not timed.
async fn time_appends(store: &Store, context: &ContextName, runs: u32) -> laravel::Result<Vec<Duration>> {
    // Courses of this run's own, so that a run can follow another.
    let run = laravel::now().timestamp().as_microsecond();
    let mut times = Vec::new();
    for number in 0..runs {
        let course = format!("measure-{run}-{number}");
        let criteria = definition_of(&course)?;
        let marker = store.read(context, &criteria, Position::ZERO, None).await?.head;
        let append = Append {
            events: vec![NewEvent::from_event(&CourseDefined { course, capacity: 1 })?],
            condition: Some(Condition { marker, criteria }),
            metadata: Metadata::default(),
            id: None,
        };
        let started = Instant::now();
        store.append(context, &append).await?;
        times.push(started.elapsed());
    }
    Ok(times)
}

/// Times `runs` reads, each of every event of one of the `courses` that `load` left, in turn.
///
/// Returns how many events the last course held, with the times, or the name of a course that
/// held none.
async fn time_reads(
    store: &Store,
    context: &ContextName,
    runs: u32,
    courses: u32,
) -> laravel::Result<Result<(usize, Vec<Duration>), String>> {
    let mut times = Vec::new();
    let mut events = 0;
    for run in 0..runs {
        let course = format!("load-{}", run % courses);
        let criteria = [Criterion {
            names: Vec::new(),
            tags: vec![Tag::new("course", &course)?],
        }];
        let started = Instant::now();
        let read = store.read(context, &criteria, Position::ZERO, None).await?;
        times.push(started.elapsed());
        if read.events.is_empty() {
            return Ok(Err(course));
        }
        events = read.events.len();
    }
    Ok(Ok((events, times)))
}

/// Returns a row of the table: the runs, the median, the 99th percentile, and the mean.
fn row(measured: String, mut times: Vec<Duration>) -> [String; 5] {
    times.sort_unstable();
    let at = |hundredths: usize| {
        let index = (times.len() * hundredths / 100).min(times.len().saturating_sub(1));
        times.get(index).map_or(0, Duration::as_micros)
    };
    let mean = times.iter().map(Duration::as_micros).sum::<u128>() / (times.len() as u128).max(1);
    [
        measured,
        times.len().to_string(),
        at(50).to_string(),
        at(99).to_string(),
        mean.to_string(),
    ]
}

/// Counts a course's events. It keeps no snapshots, so each run reads and folds them all.
struct Count {
    course: String,
    /// How many events the run folded, for the caller to read after it.
    folded: Arc<AtomicU64>,
}

impl Decider for Count {
    const NAME: &'static str = "Count";
    type State = ();
    type Rejection = Infallible;

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        Ok(vec![Criterion {
            names: Vec::new(),
            tags: vec![Tag::new("course", &self.course)?],
        }])
    }

    fn evolve(&self, (): (), _event: &StoredEvent) -> lamport::Result<()> {
        self.folded.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn decide(&self, (): &()) -> Result<Events, Infallible> {
        Ok(Events::none())
    }
}
