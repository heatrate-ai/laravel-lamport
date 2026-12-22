//! `lamport::execute`: running a command on the application's store, again while it conflicts.

use std::pin::pin;
use std::sync::atomic::{AtomicU32, Ordering};
use std::task::{Context, Poll, Waker};

use lamport::config::Lamport;
use lamport::http::Record;
use lamport::{
    Actor, Append, AppendId, Appended, Causation, CommandError, CommandName, ContextName, CorrelationId, Criterion,
    Decider, Error, Events, Executed, LamportServiceProvider, Limits, Metadata, Position, Store, StoredEvent,
};
use laravel::auth::Authenticatable;
use laravel::foundation::ApplicationBuilder;
use laravel::hash::PasswordHash;
use laravel::testing::prelude::*;

use crate::courses::{Refused, Seats, Subscribe, defined, subscribe, subscribed};

/// Returns an application keeping events in memory, with the context `billing` declared.
pub fn in_memory() -> Application {
    configure().create()
}

/// Returns the application with three reruns, which a test exhausts sooner than the default.
fn with_three_reruns() -> Application {
    configure().with_env("LAMPORT_CONFLICT_RETRIES", "3").create()
}

fn configure() -> ApplicationBuilder {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|providers| {
            providers.add(LamportServiceProvider);
        })
        .with_env("LAMPORT_STORE", "memory")
        .with_config(|config, env| {
            config.section_mut::<Lamport>().add_context(env, "billing");
        })
        .with_routing(|routing, _| {
            routing.api(|route| {
                route.post("/subscribe", subscribing).middleware(Record::<User>::new());
            });
        })
}

/// A user, by their id.
#[derive(Clone)]
pub struct User(pub u64);

impl Authenticatable for User {
    type Id = u64;

    fn auth_id(&self) -> u64 {
        self.0
    }

    fn auth_password(&self) -> Option<&PasswordHash> {
        None
    }

    fn remember_token(&self) -> Option<&str> {
        None
    }
}

/// Subscribes `s1` to the course.
async fn subscribing() -> laravel::Result<StatusCode> {
    lamport::execute(subscribe("s1")).await?;
    Ok(StatusCode::CREATED)
}

/// Appends `events` to `context` of the application's store, unconditionally.
async fn given(app: &Application, context: &str, events: Events) {
    let append = Append {
        events: events.into_new_events().unwrap(),
        ..Append::default()
    };
    let context = ContextName::new(context).unwrap();
    app.resolve::<Store>().await.append(&context, &append).await.unwrap();
}

/// Returns the head of `context` in the application's store.
async fn head(app: &Application, context: &str) -> u64 {
    let context = ContextName::new(context).unwrap();
    let read = app
        .resolve::<Store>()
        .await
        .read(&context, &[], Position::ZERO, None)
        .await;
    read.unwrap().head.value()
}

/// Returns the metadata of the last event of the context `lamport`.
async fn last_metadata(app: &Application) -> Metadata {
    let store = app.resolve::<Store>().await;
    let read = store.read(&ContextName::default(), &[], Position::ZERO, None).await;
    read.unwrap().events.pop().unwrap().metadata
}

/// The positions from `first` up to `next`.
fn positions(first: u64, next: u64) -> Appended {
    Appended {
        first: Position::new(first),
        next: Position::new(next),
    }
}

/// Runs `future`, which must not wait: the memory store appends at once.
fn at_once<F: Future>(future: F) -> F::Output {
    match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(output) => output,
        Poll::Pending => panic!("the memory store waited"),
    }
}

/// `Subscribe`, with another student subscribing between its read and its append, on its first
/// `times` runs.
struct Contended {
    subscribe: Subscribe,
    store: Store,
    times: AtomicU32,
}

impl Decider for Contended {
    const NAME: &'static str = "Contended";
    type State = Seats;
    type Rejection = Refused;

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        self.subscribe.criteria()
    }

    fn evolve(&self, state: Seats, event: &StoredEvent) -> lamport::Result<Seats> {
        self.subscribe.evolve(state, event)
    }

    fn decide(&self, state: &Seats) -> Result<Events, Refused> {
        let left = self.times.load(Ordering::SeqCst);
        if left > 0 {
            self.times.store(left - 1, Ordering::SeqCst);
            let append = Append {
                events: Events::one(&subscribed(&format!("other-{left}")))
                    .into_new_events()
                    .unwrap(),
                ..Append::default()
            };
            at_once(self.store.append(&ContextName::default(), &append)).unwrap();
        }
        self.subscribe.decide(state)
    }
}

async fn contended(app: &Application, times: u32) -> Contended {
    Contended {
        subscribe: subscribe("s1"),
        store: (*app.resolve::<Store>().await).clone(),
        times: AtomicU32::new(times),
    }
}

/// Decides nothing, whatever it reads.
struct Nothing;

impl Decider for Nothing {
    const NAME: &'static str = "Nothing";
    type State = ();
    type Rejection = Refused;

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        Ok(Vec::new())
    }

    fn evolve(&self, (): (), _: &StoredEvent) -> lamport::Result<()> {
        Ok(())
    }

    fn decide(&self, (): &()) -> Result<Events, Refused> {
        Ok(Events::none())
    }
}

#[laravel::test(app = in_memory)]
async fn a_command_appends_what_it_decides(app: Application) {
    given(&app, "lamport", Events::one(&defined("c1", 1))).await;

    let executed = lamport::execute(subscribe("s1")).await;

    assert_eq!(
        executed,
        Ok(Executed {
            appended: positions(1, 2),
            deduplicated: false,
        })
    );
    assert_eq!(head(&app, "lamport").await, 2);
}

#[laravel::test(app = in_memory)]
async fn a_rejection_appends_nothing(app: Application) {
    given(&app, "lamport", Events::one(&defined("c1", 1)).and(&subscribed("s1"))).await;

    let executed = lamport::execute(subscribe("s2")).await;

    assert_eq!(executed, Err(CommandError::Rejected(Refused::Full)));
    assert_eq!(head(&app, "lamport").await, 2);
}

#[laravel::test(app = in_memory)]
async fn a_command_runs_again_while_its_condition_fails(app: Application) {
    given(&app, "lamport", Events::one(&defined("c1", 3))).await;

    let executed = lamport::execute(contended(&app, 2).await).await;

    assert_eq!(
        executed,
        Ok(Executed {
            appended: positions(3, 4),
            deduplicated: false,
        })
    );
}

#[laravel::test(app = in_memory)]
async fn a_run_that_sees_the_concurrent_appends_decides_on_them(app: Application) {
    given(&app, "lamport", Events::one(&defined("c1", 1))).await;

    let executed = lamport::execute(contended(&app, 1).await).await;

    assert_eq!(executed, Err(CommandError::Rejected(Refused::Full)));
    assert_eq!(head(&app, "lamport").await, 2);
}

#[laravel::test(app = with_three_reruns)]
async fn a_command_that_keeps_conflicting_gives_up_after_its_retries(app: Application) {
    given(&app, "lamport", Events::one(&defined("c1", 10))).await;

    let executed = lamport::execute(contended(&app, 10).await).await;

    assert_eq!(executed, Err(CommandError::Conflict { attempts: 4 }));
    assert_eq!(head(&app, "lamport").await, 5, "the four other students, and not s1");
}

#[laravel::test(app = in_memory)]
async fn a_run_under_a_used_idempotency_key_is_answered_with_the_first_positions(app: Application) {
    given(&app, "lamport", Events::one(&defined("c1", 5))).await;
    let first = lamport::execute(subscribe("s1")).idempotency_key("k1").await.unwrap();

    let again = lamport::execute(subscribe("s1")).idempotency_key("k1").await;

    assert_eq!(
        again,
        Ok(Executed {
            appended: first.appended,
            deduplicated: true,
        })
    );
    assert_eq!(head(&app, "lamport").await, 2);
    assert_eq!(
        lamport::execute(subscribe("s1")).idempotency_key("k2").await,
        Ok(Executed {
            appended: positions(2, 3),
            deduplicated: false,
        }),
        "another key runs the command again"
    );
}

/// Makes `actor` the sender of what the test does next, as `Record` does for a request.
fn acting_as(actor: &str) {
    laravel::context::add_hidden("lamport.actor", actor.to_owned());
}

#[laravel::test(app = in_memory)]
async fn a_key_another_actor_used_runs_the_command(app: Application) {
    given(&app, "lamport", Events::one(&defined("c1", 5))).await;
    let anonymous = lamport::execute(subscribe("s1")).idempotency_key("k1").await;
    acting_as("7");
    let first = lamport::execute(subscribe("s2")).idempotency_key("k1").await;
    acting_as("8");
    let other = lamport::execute(subscribe("s3")).idempotency_key("k1").await;
    let again = lamport::execute(subscribe("s3")).idempotency_key("k1").await;

    let executed = |first, next, deduplicated| {
        Ok(Executed {
            appended: positions(first, next),
            deduplicated,
        })
    };
    assert_eq!(anonymous, executed(1, 2, false));
    assert_eq!(first, executed(2, 3, false));
    assert_eq!(other, executed(3, 4, false));
    assert_eq!(again, executed(3, 4, true));
}

#[laravel::test(app = in_memory)]
async fn an_event_records_the_user_the_request_and_the_command_that_appended_it(app: Application) {
    given(&app, "lamport", Events::one(&defined("c1", 5))).await;

    app.post("/api/subscribe")
        .acting_as(&User(7))
        .header("x-request-id", "req-1")
        .await
        .assert_status(201);

    assert_eq!(
        last_metadata(&app).await,
        Metadata {
            actor: Some(Actor::new("7").unwrap()),
            correlation: Some(CorrelationId::new("req-1").unwrap()),
            causation: Some(Causation {
                command: CommandName::new("Subscribe").unwrap(),
                id: None,
            }),
            trace: None,
        }
    );
}

#[laravel::test(app = in_memory)]
async fn an_event_appended_outside_a_request_records_only_its_command(app: Application) {
    given(&app, "lamport", Events::one(&defined("c1", 5))).await;

    lamport::execute(subscribe("s1")).await.unwrap();

    assert_eq!(
        last_metadata(&app).await,
        Metadata {
            causation: Some(Causation {
                command: CommandName::new("Subscribe").unwrap(),
                id: None,
            }),
            ..Metadata::default()
        }
    );
}

/// Decides nothing, under a name no event could record.
struct Unnamed;

impl Decider for Unnamed {
    const NAME: &'static str = "";
    type State = ();
    type Rejection = Refused;

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        Ok(Vec::new())
    }

    fn evolve(&self, (): (), _: &StoredEvent) -> lamport::Result<()> {
        Ok(())
    }

    fn decide(&self, (): &()) -> Result<Events, Refused> {
        Ok(Events::none())
    }
}

#[laravel::test(app = in_memory)]
async fn a_command_whose_name_breaks_the_rule_for_names_fails(_app: Application) {
    assert_eq!(
        lamport::execute(Unnamed).await,
        Err(CommandError::Failed(Error::Invalid(
            "a command name must not be empty".to_owned()
        )))
    );
}

#[laravel::test(app = in_memory)]
async fn a_command_deciding_nothing_appends_nothing_and_is_kept_under_its_key(app: Application) {
    given(&app, "lamport", Events::one(&defined("c1", 1))).await;

    let unkeyed = lamport::execute(Nothing).await;
    let keyed = lamport::execute(Nothing).idempotency_key("k1").await;
    given(&app, "lamport", Events::one(&subscribed("s1"))).await;
    let again = lamport::execute(Nothing).idempotency_key("k1").await;

    let nothing = positions(1, 1);
    assert_eq!(
        (unkeyed, keyed, again),
        (
            Ok(Executed {
                appended: nothing,
                deduplicated: false
            }),
            Ok(Executed {
                appended: nothing,
                deduplicated: false
            }),
            Ok(Executed {
                appended: nothing,
                deduplicated: true
            }),
        )
    );
    assert_eq!(head(&app, "lamport").await, 2);
}

#[laravel::test(app = in_memory)]
async fn a_command_runs_in_the_declared_context_it_names(app: Application) {
    given(&app, "billing", Events::one(&defined("c1", 1))).await;

    let executed = lamport::execute(subscribe("s1")).context("billing").await;

    assert_eq!(executed.map(|executed| executed.appended), Ok(positions(1, 2)));
    assert_eq!((head(&app, "billing").await, head(&app, "lamport").await), (2, 0));
    assert_eq!(
        lamport::execute(subscribe("s1")).context("shop").await,
        Err(CommandError::Failed(Error::Invalid(
            "the context `shop` is not declared".to_owned()
        )))
    );
}

/// `Subscribe` under the key `req-1`, with a run of the same request under that key appending
/// other events between its receipt check and its append, as a retry racing the original does.
struct Raced {
    subscribe: Subscribe,
    store: Store,
    racing: AtomicU32,
    /// Who the racing run is made by.
    by: Option<Actor>,
}

impl Decider for Raced {
    const NAME: &'static str = "Raced";
    type State = Seats;
    type Rejection = Refused;

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        self.subscribe.criteria()
    }

    fn evolve(&self, state: Seats, event: &StoredEvent) -> lamport::Result<Seats> {
        self.subscribe.evolve(state, event)
    }

    fn decide(&self, state: &Seats) -> Result<Events, Refused> {
        if self.racing.swap(0, Ordering::SeqCst) > 0 {
            let append = Append {
                events: Events::one(&subscribed("s1-at-another-time"))
                    .into_new_events()
                    .unwrap(),
                metadata: Metadata {
                    actor: self.by.clone(),
                    ..Metadata::default()
                },
                id: Some(AppendId::new("req-1").unwrap()),
                ..Append::default()
            };
            at_once(self.store.append(&ContextName::default(), &append)).unwrap();
        }
        self.subscribe.decide(state)
    }
}

/// Runs `Raced` under the key `req-1`, raced by a run of `by` under the same key.
async fn raced_by(app: &Application, by: Option<&str>) -> Result<Executed, CommandError<Refused>> {
    given(app, "lamport", Events::one(&defined("c1", 3))).await;
    let raced = Raced {
        subscribe: subscribe("s1"),
        store: (*app.resolve::<Store>().await).clone(),
        racing: AtomicU32::new(1),
        by: by.map(|actor| Actor::new(actor).unwrap()),
    };
    lamport::execute(raced).idempotency_key("req-1").await
}

#[laravel::test(app = in_memory)]
async fn a_run_racing_another_under_its_key_is_answered_with_the_other_runs_positions(app: Application) {
    acting_as("7");

    let executed = raced_by(&app, Some("7")).await;

    assert_eq!(
        executed,
        Ok(Executed {
            appended: positions(1, 2),
            deduplicated: true,
        })
    );
    assert_eq!(head(&app, "lamport").await, 2, "the racing run appended nothing");
}

#[laravel::test(app = in_memory)]
async fn a_run_racing_another_actors_under_one_key_appends_its_own_events(app: Application) {
    acting_as("7");

    let executed = raced_by(&app, Some("8")).await;

    assert_eq!(
        executed,
        Ok(Executed {
            appended: positions(2, 3),
            deduplicated: false,
        })
    );
    assert_eq!(head(&app, "lamport").await, 3);
}

#[laravel::test(app = in_memory)]
async fn a_tag_value_or_key_breaking_the_rule_for_names_is_invalid(app: Application) {
    given(&app, "lamport", Events::one(&defined("c1", 3))).await;

    let bell = lamport::execute(subscribe("s\u{7}1")).await;
    let empty_key = lamport::execute(subscribe("s1")).idempotency_key("").await;

    assert_eq!(
        bell,
        Err(CommandError::Invalid(Error::Invalid(
            "a tag value must not contain control characters".to_owned()
        )))
    );
    assert!(matches!(empty_key, Err(CommandError::Invalid(_))), "{empty_key:?}");
    assert_eq!(head(&app, "lamport").await, 1);
}

/// The client sent what made the event too large, so it is told, as of any other invalid input.
#[laravel::test(app = in_memory)]
async fn an_event_over_the_stores_limits_is_invalid(app: Application) {
    given(&app, "lamport", Events::one(&defined("c1", 3))).await;
    let store = (*app.resolve::<Store>().await).clone();
    app.swap(store.with_limits(Limits {
        max_tags: 1,
        ..Limits::default()
    }));

    let refused = lamport::execute(subscribe("s1")).await;
    let refused_under_a_key = lamport::execute(subscribe("s1")).idempotency_key("req-1").await;

    let invalid = Err(CommandError::Invalid(Error::Invalid(
        "the event `StudentSubscribed` has 2 tags, over the limit of 1".to_owned(),
    )));
    assert_eq!((&refused, &refused_under_a_key), (&invalid, &invalid));
    assert_eq!(head(&app, "lamport").await, 1);
}

#[test]
fn a_command_awaited_outside_an_application_fails() {
    let executed = at_once(std::future::IntoFuture::into_future(lamport::execute(subscribe("s1"))));

    assert!(
        matches!(&executed, Err(CommandError::Failed(Error::Unsupported(message))) if message.contains("application")),
        "{executed:?}"
    );
}

#[test]
fn a_rejection_or_invalid_input_is_a_422_a_conflict_a_409_and_a_failure_a_500() {
    let invalid = laravel::Error::from(CommandError::<Refused>::Invalid(Error::Invalid(
        "a tag value must not be empty".to_owned(),
    )));
    assert_eq!(
        (invalid.status(), invalid.to_string()),
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid input: a tag value must not be empty".to_owned()
        )
    );

    let rejected = laravel::Error::from(CommandError::Rejected(Refused::Full));
    let conflict = laravel::Error::from(CommandError::<Refused>::Conflict { attempts: 4 });
    let failed = laravel::Error::from(CommandError::<Refused>::Failed(Error::Storage(
        "SQLSTATE 08006".to_owned(),
    )));

    assert_eq!(
        (rejected.status(), rejected.to_string()),
        (StatusCode::UNPROCESSABLE_ENTITY, "the course is full".to_owned())
    );
    assert_eq!(
        (conflict.status(), conflict.to_string()),
        (
            StatusCode::CONFLICT,
            "the command conflicted with concurrent appends on each of its 4 runs".to_owned()
        )
    );
    assert_eq!(failed.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(failed.is::<Error>(), "a failure keeps the store's error");
}
