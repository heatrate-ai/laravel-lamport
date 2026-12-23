//! What the span of a command says of its snapshot: whether it was used, and how many events the
//! run folded.

use lamport::{
    Append, CommandName, ContextName, Criterion, Decider, Events, NewSnapshot, Position, Snapshots, Store, StoredEvent,
};
use laravel::testing::prelude::*;
use opentelemetry::Value;
use serde::{Deserialize, Serialize};

use crate::support::{event, tagged};
use crate::traces::{attribute, exported, in_memory, named};

/// How many events of the course a command saw.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Tally {
    seen: u32,
}

/// Counts the events of the course `c1` and decides nothing; snapshotted after 2 events when
/// `SNAPSHOTS` is set.
struct Count<const SNAPSHOTS: bool>;

impl<const SNAPSHOTS: bool> Decider for Count<SNAPSHOTS> {
    const NAME: &'static str = "Count";
    type State = Tally;
    type Rejection = std::convert::Infallible;

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        Ok(vec![tagged(&[("course", "c1")])])
    }

    fn evolve(&self, state: Tally, _: &StoredEvent) -> lamport::Result<Tally> {
        Ok(Tally { seen: state.seen + 1 })
    }

    fn decide(&self, _: &Tally) -> Result<Events, Self::Rejection> {
        Ok(Events::none())
    }

    fn snapshots() -> Option<Snapshots<Tally>> {
        SNAPSHOTS.then(|| Snapshots::version(1).after(2))
    }
}

/// Appends `n` events of the course `c1`.
async fn seated(app: &Application, n: usize) {
    let append = Append {
        events: (0..n).map(|_| event("Seated", &[("course", "c1")])).collect(),
        ..Append::default()
    };
    let store = app.resolve::<Store>().await;
    store.append(&ContextName::default(), &append).await.unwrap();
}

/// What the spans of the commands run so far say: their `snapshot` and `folded` attributes.
fn recorded() -> Vec<(Option<String>, Option<String>)> {
    let spans = exported();
    let text = |span, key| attribute(span, key).map(|value: Value| value.as_str().into_owned());
    let executed = named(&spans, "lamport.execute");
    executed
        .iter()
        .map(|span| (text(span, "snapshot"), text(span, "folded")))
        .collect()
}

/// A `snapshot` of `snapshot` and a `folded` of `folded`, as a span exports them.
fn of(snapshot: &str, folded: u32) -> (Option<String>, Option<String>) {
    (Some(snapshot.to_owned()), Some(folded.to_string()))
}

#[laravel::test(app = in_memory)]
async fn a_command_without_snapshots_says_so_and_how_many_events_it_folded(app: Application) {
    let _logs = app.init_logging().expect("the logger installs");
    seated(&app, 3).await;

    lamport::execute(Count::<false>).await.unwrap();

    assert_eq!(recorded(), [of("none", 3)]);
}

#[laravel::test(app = in_memory)]
async fn a_run_without_a_snapshot_misses_and_the_next_one_hits(app: Application) {
    let _logs = app.init_logging().expect("the logger installs");
    seated(&app, 3).await;

    lamport::execute(Count::<true>).await.unwrap();
    seated(&app, 1).await;
    lamport::execute(Count::<true>).await.unwrap();

    assert_eq!(recorded(), [of("miss", 3), of("hit", 1)]);
}

#[laravel::test(app = in_memory)]
async fn a_snapshot_that_no_longer_decodes_shows_as_ignored(app: Application) {
    let _logs = app.init_logging().expect("the logger installs");
    seated(&app, 3).await;
    let context = ContextName::default();
    let criteria = Count::<true>.criteria().unwrap();
    let snapshot = NewSnapshot {
        key: Snapshots::<Tally>::version(1).key(&context, "Count", &criteria),
        command: CommandName::new("Count").unwrap(),
        version: 1,
        criteria,
        head: Position::new(3),
        state: r#"{"seen":"many"}"#.to_owned(),
    };
    app.resolve::<Store>()
        .await
        .write_snapshot(&context, &snapshot)
        .await
        .unwrap();

    lamport::execute(Count::<true>).await.unwrap();

    assert_eq!(recorded(), [of("ignored", 3)]);
}

/// Where each read of the store started, in the order the reads ended.
fn reads() -> Vec<Option<String>> {
    let spans = exported();
    let from = |span| attribute(span, "from").map(|value: Value| value.as_str().into_owned());
    named(&spans, "lamport.read").into_iter().map(from).collect()
}

#[laravel::test(app = in_memory)]
async fn a_fold_longer_than_a_page_reads_its_events_a_page_at_a_time(app: Application) {
    let _logs = app.init_logging().expect("the logger installs");
    seated(&app, 2_500).await;

    lamport::execute(Count::<false>).await.unwrap();

    assert_eq!(recorded(), [of("none", 2_500)]);
    let from = |position: &str| Some(position.to_owned());
    assert_eq!(reads(), [from("0"), from("1000"), from("2000")]);
}

#[laravel::test(app = in_memory)]
async fn a_fold_from_a_snapshot_reads_the_events_since_a_page_at_a_time(app: Application) {
    let _logs = app.init_logging().expect("the logger installs");
    seated(&app, 3).await;
    lamport::execute(Count::<true>).await.unwrap();
    seated(&app, 1_200).await;

    lamport::execute(Count::<true>).await.unwrap();

    assert_eq!(recorded(), [of("miss", 3), of("hit", 1_200)]);
    assert_eq!(
        reads(),
        [Some("1003".to_owned())],
        "the snapshot's read brings the first page"
    );
}
