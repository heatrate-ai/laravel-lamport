//! Erasing a person while something else writes: on a database that commits, each on a connection
//! of its own, held at the point where the two meet.

mod slow {
    use lamport::{
        Append, CommandName, ContextName, ContextTables, Error, Metadata, NewEvent, NewSnapshot, PersonalDataErased,
        Position, Snapshots, Store, StoredEvent, Tag,
    };
    use laravel::config::database::{ConnectionConfig, Endpoint};
    use laravel::db::{self, AssertSqlSafe, DatabaseManager};
    use laravel::testing::prelude::*;
    use tokio::task::JoinHandle;

    use crate::personal_data::{StudentRegistered, registered};
    use crate::support::committed::{COMMITTED, committed_database, drop_tables, until_waiting_for_a_lock};
    use crate::support::{database_url, tagged};

    /// The connection of personal data kept apart: the server's `postgres` database.
    const PERSONAL: &str = "personal";

    /// A store with one context, of this test process alone, and that context's tables.
    struct Races {
        store: Store,
        context: ContextName,
        tables: ContextTables,
    }

    /// An erase that has not begun, from [`Races::erase_of_ada`].
    struct Erase {
        begin: tokio::sync::oneshot::Sender<()>,
        task: JoinHandle<lamport::Result<u64>>,
    }

    impl Races {
        /// Creates the tables, afresh, on the database that commits, with the personal data on
        /// `personal` if it is given.
        async fn new(app: &Application, personal: Option<&str>) -> Self {
            committed_database(app).await;
            let manager = app.resolve::<DatabaseManager>().await;
            manager.add_connection(PERSONAL, ConnectionConfig::new(database_url("postgres")));
            let context = ContextName::new(format!("erasing_{}", std::process::id())).unwrap();
            let tables = ContextTables {
                connection: Some(COMMITTED.to_owned()),
                personal_connection: personal.map(str::to_owned),
                ..ContextTables::new(&context).unwrap()
            };
            let races = Self {
                store: Store::postgres([(context.clone(), tables.clone())]).unwrap(),
                context,
                tables,
            };
            races.drop().await;
            db::connection(COMMITTED)
                .unwrap()
                .transaction(async |tx| lamport::create_context_tables(tx, &races.tables).await)
                .await
                .unwrap();
            if let Some(personal) = personal {
                db::connection(personal)
                    .unwrap()
                    .transaction(async |tx| lamport::create_personal_tables(tx, &races.tables).await)
                    .await
                    .unwrap();
            }
            races
        }

        async fn drop(&self) {
            drop_tables(&self.tables).await;
            if let Some(personal) = &self.tables.personal_connection {
                db::connection(personal)
                    .unwrap()
                    .transaction(async |tx| lamport::drop_personal_tables(tx, &self.tables).await)
                    .await
                    .unwrap();
            }
        }

        async fn register(&self, student: &str) -> lamport::Result<()> {
            let append = Append {
                events: vec![NewEvent::from_event(&registered(student, &format!("{student}@example.com"))).unwrap()],
                ..Append::default()
            };
            self.store.append(&self.context, &append).await.map(|_| ())
        }

        /// An erase of Ada in a task of its own, spawned outside any transaction, which begins when
        /// told to.
        fn erase_of_ada(&self) -> Erase {
            let store = self.store.clone();
            let (begin, told) = tokio::sync::oneshot::channel();
            let task = laravel::task::spawn(async move {
                told.await.unwrap();
                store.erase(&ada(), &Metadata::default()).await
            });
            Erase { begin, task }
        }

        /// Begins `erase`, and returns once it waits for a lock or has ended.
        async fn begin(&self, erase: Erase) -> JoinHandle<lamport::Result<u64>> {
            let Erase { begin, task: erasing } = erase;
            begin.send(()).unwrap();
            until_waiting_for_a_lock(self.context.as_str(), || erasing.is_finished()).await;
            erasing
        }

        fn snapshot(&self, head: u64) -> NewSnapshot {
            let criteria = vec![tagged(&[("course", "c1")])];
            NewSnapshot {
                key: Snapshots::<u32>::version(1).key(&self.context, "Enroll", &criteria),
                command: CommandName::new("Enroll").unwrap(),
                version: 1,
                criteria,
                head: Position::new(head),
                state: r#""ada@example.com""#.to_owned(),
            }
        }

        async fn kept_snapshot(&self) -> Option<String> {
            let snapshot = self.snapshot(0);
            self.store
                .read_from_snapshot(&self.context, &snapshot.criteria, &snapshot.key, None)
                .await
                .unwrap()
                .snapshot
                .map(|snapshot| snapshot.state)
        }

        async fn events(&self) -> Vec<StoredEvent> {
            self.store
                .read(&self.context, &[], Position::ZERO, None)
                .await
                .unwrap()
                .events
        }

        /// What each event is: whose email it still has, or `erased`, or an erasure.
        async fn told(&self) -> Vec<String> {
            self.events()
                .await
                .iter()
                .map(|event| {
                    if event.decode::<PersonalDataErased>().unwrap().is_some() {
                        return "erasure".to_owned();
                    }
                    let registered = event.decode::<StudentRegistered>().unwrap().unwrap();
                    registered.email.into_known().unwrap_or_else(|| "erased".to_owned())
                })
                .collect()
        }
    }

    fn ada() -> Tag {
        Tag::new("student", "ada").unwrap()
    }

    /// The error of a transaction that never rolls back on purpose.
    fn storage(error: Error) -> laravel::Error {
        laravel::Error::from(error)
    }

    #[laravel::test(app = crate::support::committing)]
    async fn an_append_that_commits_during_an_erase_is_erased_too(app: Application) {
        let races = Races::new(&app, None).await;
        races.register("ada").await.unwrap();

        let erase = races.erase_of_ada();
        let erasing = db::connection(COMMITTED)
            .unwrap()
            .transaction(async |_tx| {
                races.register("ada").await.map_err(storage)?;
                Ok(races.begin(erase).await)
            })
            .await
            .unwrap();
        let erased = erasing.await.unwrap();

        assert_eq!(races.told().await, ["erased", "erased", "erasure"]);
        assert_eq!(erased, Ok(2));
        races.drop().await;
    }

    #[laravel::test(app = crate::support::committing)]
    async fn an_attempt_that_appended_can_replace_its_snapshot_during_an_erase(app: Application) {
        let races = Races::new(&app, None).await;
        races.register("ada").await.unwrap();
        races
            .store
            .write_snapshot(&races.context, &races.snapshot(1))
            .await
            .unwrap();

        let erase = races.erase_of_ada();
        let (erasing, written) = db::connection(COMMITTED)
            .unwrap()
            .transaction(async |_tx| {
                races.register("bob").await.map_err(storage)?;
                let erasing = races.begin(erase).await;
                let written = races.store.write_snapshot(&races.context, &races.snapshot(1)).await;
                Ok((erasing, written))
            })
            .await
            .unwrap();
        let erased = erasing.await.unwrap();

        assert_eq!((erased, written), (Ok(1), Ok(())));
        assert_eq!(races.kept_snapshot().await, None);
        races.drop().await;
    }

    #[laravel::test(app = crate::support::committing)]
    async fn a_snapshot_that_commits_during_an_erase_is_deleted_too(app: Application) {
        let races = Races::new(&app, None).await;
        races.register("ada").await.unwrap();

        let erase = races.erase_of_ada();
        let erasing = db::connection(COMMITTED)
            .unwrap()
            .transaction(async |_tx| {
                races
                    .store
                    .write_snapshot(&races.context, &races.snapshot(1))
                    .await
                    .map_err(storage)?;
                Ok(races.begin(erase).await)
            })
            .await
            .unwrap();
        erasing.await.unwrap().unwrap();

        assert_eq!(races.kept_snapshot().await, None);
        races.drop().await;
    }

    #[laravel::test(app = crate::support::committing)]
    async fn on_another_connection_data_written_during_an_erase_is_erased_too(app: Application) {
        let races = Races::new(&app, Some(PERSONAL)).await;
        races.register("ada").await.unwrap();

        let erase = races.erase_of_ada();
        let erasing = db::connection(COMMITTED)
            .unwrap()
            .transaction(async |_tx| {
                // Bob's append holds the head, where the erase waits after it cleared Ada's data.
                races.register("bob").await.map_err(storage)?;
                let erasing = races.begin(erase).await;
                races.register("ada").await.map_err(storage)?;
                Ok(erasing)
            })
            .await
            .unwrap();
        let erased = erasing.await.unwrap();

        assert_eq!(
            races.told().await,
            ["erased", "bob@example.com", "erased", "erasure", "erasure"]
        );
        assert_eq!(erased, Ok(2));
        races.drop().await;
    }

    #[laravel::test(app = crate::support::committing)]
    async fn on_another_connection_a_newer_erasure_is_never_marked_without_its_event(app: Application) {
        let races = Races::new(&app, Some(PERSONAL)).await;
        races.register("ada").await.unwrap();

        let erase = races.erase_of_ada();
        let erasing = db::connection(COMMITTED)
            .unwrap()
            .transaction(async |_tx| {
                races.register("bob").await.map_err(storage)?;
                let erasing = races.begin(erase).await;
                // As another erase leaves the row, stopped before it appended its event.
                db::connection(PERSONAL)?
                    .query(AssertSqlSafe(format!(
                        r#"UPDATE "{}" SET erased_at = erased_at + interval '1 second', announced_at = NULL"#,
                        races.tables.erasures
                    )))
                    .statement()
                    .await?;
                Ok(erasing)
            })
            .await
            .unwrap();
        erasing.await.unwrap().unwrap();

        assert_eq!(races.told().await, ["erased", "bob@example.com", "erasure", "erasure"]);
        races.drop().await;
    }

    /// A database whose reads go to another, which never has the personal data's tables.
    const REPLICATED: &str = "replicated";

    /// An application that connects as one in production does: a refreshed test database has no
    /// replicas.
    fn connecting() -> Application {
        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_env("DATABASE_URL", database_url("postgres"))
            .create()
    }

    #[laravel::test(app = connecting)]
    async fn personal_data_is_never_read_from_a_replica(app: Application) {
        app.resolve::<DatabaseManager>().await.add_connection(
            REPLICATED,
            ConnectionConfig::new(database_url("postgres")).read(Endpoint::new(database_url("lamport_commit"))),
        );
        let races = Races::new(&app, Some(REPLICATED)).await;
        races.register("ada").await.unwrap();

        // As a worker reads it: what wrote last keeps reading from the writer.
        let read = app
            .scope(async || races.store.read(&races.context, &[], Position::ZERO, None).await)
            .await;

        let emails = read.map(|read| {
            let decoded = read.events.iter().map(StoredEvent::decode::<StudentRegistered>);
            decoded.collect::<Vec<_>>()
        });
        assert_eq!(emails, Ok(vec![Ok(Some(registered("ada", "ada@example.com")))]));
        races.drop().await;
    }
}
