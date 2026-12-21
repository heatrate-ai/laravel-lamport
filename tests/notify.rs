//! Appends and submissions notify the queue workers that wait for them, when they commit.

mod slow {
    use std::time::Duration;

    use lamport::{
        Append, AppendId, CommandName, Condition, ContextName, ContextTables, Error, NewCommand, Payload, Position,
        Store,
    };
    use lamport_store::{Channel, Listener, Notification};
    use laravel::db;
    use laravel::testing::prelude::*;

    use crate::support::committed::{COMMITTED, committed_database, drop_tables};
    use crate::support::{event, tagged};

    /// How long a test waits for a notification it expects.
    const WAIT: Duration = Duration::from_secs(10);

    /// Two contexts on the database that commits, and a store over both: one a test acts on, and
    /// one whose notification comes last, after every other the test sends.
    struct Contexts {
        store: Store,
        acted: ContextName,
        last: ContextName,
        tables: [ContextTables; 2],
    }

    impl Contexts {
        /// Creates the tables of two contexts named after `name` and this process. Tests share
        /// the database, and its notifications, so the contexts, which are the payloads of their
        /// notifications, are each test's own.
        async fn new(app: &Application, name: &str) -> Self {
            committed_database(app).await;
            let context = |suffix: &str| ContextName::new(format!("{name}_{suffix}_{}", std::process::id())).unwrap();
            let (acted, last) = (context("acted"), context("last"));
            let tables = [&acted, &last].map(|context| ContextTables {
                connection: Some(COMMITTED.to_owned()),
                ..ContextTables::new(context).unwrap()
            });
            for tables in &tables {
                drop_tables(tables).await;
                db::connection(COMMITTED)
                    .unwrap()
                    .transaction(async |tx| lamport::create_context_tables(tx, tables).await)
                    .await
                    .unwrap();
            }
            let store =
                Store::postgres([(acted.clone(), tables[0].clone()), (last.clone(), tables[1].clone())]).unwrap();
            Self {
                store,
                acted,
                last,
                tables,
            }
        }

        /// Waits until the notification of the context [`last`](Self::last) arrives, and returns
        /// every notification of the two contexts up to it. What a test sent before reaches the
        /// listener before it.
        async fn received(&self, listener: &mut Listener) -> Vec<Notification> {
            let deadline = tokio::time::Instant::now() + WAIT;
            let mut found: Vec<Notification> = Vec::new();
            while !found
                .iter()
                .any(|notification| notification.payload == self.last.as_str())
            {
                let left = deadline.saturating_duration_since(tokio::time::Instant::now());
                assert!(!left.is_zero(), "the last notification never arrived, after {found:?}");
                found.extend(listener.wait(left).await.unwrap().into_iter().filter(|notification| {
                    [self.acted.as_str(), self.last.as_str()].contains(&notification.payload.as_str())
                }));
            }
            found
        }

        async fn drop(&self) {
            for tables in &self.tables {
                drop_tables(tables).await;
            }
        }
    }

    /// Opens a listener on `channel` of the database that commits.
    async fn listening(channel: Channel) -> Listener {
        let mut listener = Listener::open(Some(COMMITTED), None).await.unwrap();
        listener.listen(channel).await.unwrap();
        listener
    }

    fn appended(context: &ContextName) -> Notification {
        Notification {
            channel: Channel::Events,
            payload: context.as_str().to_owned(),
        }
    }

    fn submitted(context: &ContextName) -> Notification {
        Notification {
            channel: Channel::Commands,
            payload: context.as_str().to_owned(),
        }
    }

    fn append(tag: &str) -> Append {
        Append {
            events: vec![event("Noted", &[("note", tag)])],
            ..Append::default()
        }
    }

    fn command(key: &str) -> NewCommand {
        NewCommand {
            actor: None,
            key: AppendId::new(key).unwrap(),
            name: CommandName::new("Note").unwrap(),
            payload: Payload::from_json("{}").unwrap(),
            correlation: None,
            personal: Vec::new(),
            log_context: serde_json::Map::new(),
            trace: None,
        }
    }

    #[laravel::test(app = crate::support::committing)]
    async fn an_append_notifies_its_context_when_it_commits(app: Application) {
        let contexts = Contexts::new(&app, "notify_append").await;
        let Contexts { store, acted, last, .. } = &contexts;
        let mut listener = listening(Channel::Events).await;

        store.append(acted, &append("first")).await.unwrap();
        store.append(last, &append("last")).await.unwrap();

        assert_eq!(
            contexts.received(&mut listener).await,
            [appended(acted), appended(last)]
        );
        contexts.drop().await;
    }

    #[laravel::test(app = crate::support::committing)]
    async fn an_append_that_writes_nothing_or_rolls_back_notifies_nothing(app: Application) {
        let contexts = Contexts::new(&app, "notify_quiet").await;
        let Contexts { store, acted, last, .. } = &contexts;
        let mut listener = listening(Channel::Events).await;

        let once = Append {
            id: Some(AppendId::new("once").unwrap()),
            ..append("once")
        };
        store.append(acted, &once).await.unwrap();
        // A repeat answers from its receipt, and a failed condition writes nothing.
        store.append(acted, &once).await.unwrap();
        let conflicting = Append {
            condition: Some(Condition {
                marker: Position::ZERO,
                criteria: vec![tagged(&[("note", "once")])],
            }),
            ..append("conflicting")
        };
        assert_eq!(store.append(acted, &conflicting).await, Err(Error::ConditionFailed));
        // An append in a transaction that rolls back is rolled back with it.
        let rolled_back = db::connection(COMMITTED)
            .unwrap()
            .transaction(async |_tx| {
                store.append(acted, &append("rolled back")).await?;
                Err::<(), _>(laravel::Error::msg("roll back"))
            })
            .await;
        assert!(rolled_back.is_err());
        store.append(last, &append("last")).await.unwrap();

        assert_eq!(
            contexts.received(&mut listener).await,
            [appended(acted), appended(last)]
        );
        assert_eq!(
            store.read(acted, &[], Position::ZERO, None).await.unwrap().head,
            Position::new(1)
        );
        contexts.drop().await;
    }

    #[laravel::test(app = crate::support::committing)]
    async fn a_submission_notifies_its_context_and_a_repeat_never(app: Application) {
        let contexts = Contexts::new(&app, "notify_submit").await;
        let Contexts { store, acted, last, .. } = &contexts;
        let mut listener = listening(Channel::Commands).await;

        store.submit(acted, &command("first")).await.unwrap();
        store.submit(last, &command("last")).await.unwrap();
        let first = contexts.received(&mut listener).await;
        // A wait keeps one of each, so the repeat is looked for in a wait of its own.
        assert!(store.submit(acted, &command("first")).await.unwrap().deduplicated);
        store.submit(last, &command("last again")).await.unwrap();

        assert_eq!(first, [submitted(acted), submitted(last)]);
        assert_eq!(contexts.received(&mut listener).await, [submitted(last)]);
        contexts.drop().await;
    }

    #[laravel::test(app = crate::support::committing)]
    async fn a_store_with_notifications_off_sends_none(app: Application) {
        let contexts = Contexts::new(&app, "notify_off").await;
        let Contexts { store, acted, last, .. } = &contexts;
        let mut events = listening(Channel::Events).await;
        let mut commands = listening(Channel::Commands).await;

        let quiet = store.clone().with_notifications(false);
        assert!(!quiet.notifies());
        quiet.append(acted, &append("quiet")).await.unwrap();
        quiet.submit(acted, &command("quiet")).await.unwrap();
        store.append(last, &append("loud")).await.unwrap();
        store.submit(last, &command("loud")).await.unwrap();

        assert_eq!(contexts.received(&mut events).await, [appended(last)]);
        assert_eq!(contexts.received(&mut commands).await, [submitted(last)]);
        contexts.drop().await;
    }
}
