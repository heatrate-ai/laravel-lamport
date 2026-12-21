//! The model test: random operations on both engines must give the same answers.

mod slow {
    mod proptest {
        use lamport::{
            Actor, Append, AppendId, Appended, Causation, CommandId, CommandName, Condition, ContextName,
            ContextTables, CorrelationId, Criterion, EventName, Metadata, NewEvent, Payload, Position, Selection,
            Store, Tag, TraceParent,
        };
        use laravel::db;
        use laravel::testing::prelude::*;
        use proptest::prelude::*;
        use proptest::strategy::ValueTree;
        use proptest::test_runner::TestRunner;

        const NAMES: [&str; 3] = ["A", "B", "C"];
        const KEYS: [&str; 2] = ["k", "j"];
        const VALUES: [&str; 2] = ["1", "2"];
        /// Payloads that are equal as JSON values but written differently, so the engines must
        /// keep their text.
        const PAYLOADS: [&str; 7] = [
            "{}",
            r#"{"a":1}"#,
            r#"{ "a": 1 }"#,
            r#"{"a":1e0}"#,
            r#"{"b":[1,2],"a":"x"}"#,
            r#"{"a":"x","b":[1,2]}"#,
            r#"{"s":"\u0000"}"#,
        ];
        const IDS: [&str; 2] = ["i1", "i2"];
        const ACTORS: [&str; 2] = ["7", "8"];

        /// The flags of a trace parent.
        const TRACES: [&str; 2] = ["00", "01"];

        /// Metadata as indexes into `ACTORS`, `IDS`, and `TRACES`, with a causation of a name and an inbox id.
        type MetadataSpec = (
            Option<usize>,
            Option<usize>,
            Option<(usize, Option<i64>)>,
            Option<usize>,
        );
        /// A tag as indexes into `KEYS` and `VALUES`.
        type TagSpec = (usize, usize);
        /// A criterion as indexes into the alphabets.
        type CriterionSpec = (Vec<usize>, Vec<TagSpec>);
        /// An event: its name, its tags, its payload.
        type EventSpec = (usize, Vec<TagSpec>, usize);

        #[derive(Debug, Clone)]
        enum Op {
            Append {
                events: Vec<EventSpec>,
                /// How far before the head the marker is (`4` is one past the head), and the criteria.
                condition: Option<(u64, Vec<CriterionSpec>)>,
                metadata: MetadataSpec,
                id: Option<usize>,
            },
            Read {
                criteria: Vec<CriterionSpec>,
                from: u64,
                limit: Option<usize>,
            },
        }

        fn criterion() -> impl Strategy<Value = CriterionSpec> {
            (
                prop::collection::vec(0..3_usize, 0..3),
                prop::collection::vec((0..2_usize, 0..2_usize), 0..3),
            )
        }

        fn metadata() -> impl Strategy<Value = MetadataSpec> {
            (
                prop::option::of(0..2_usize),
                prop::option::of(0..2_usize),
                prop::option::of((0..3_usize, prop::option::of(1..3_i64))),
                prop::option::of(0..2_usize),
            )
        }

        fn op() -> impl Strategy<Value = Op> {
            prop_oneof![
                3 => (
                    prop::collection::vec((0..3_usize, prop::collection::vec((0..2_usize, 0..2_usize), 0..3), 0..7_usize), 0..4),
                    prop::option::of((0..5_u64, prop::collection::vec(criterion(), 0..3))),
                    metadata(),
                    prop::option::of(0..2_usize),
                )
                    .prop_map(|(events, condition, metadata, id)| Op::Append { events, condition, metadata, id }),
                2 => (prop::collection::vec(criterion(), 0..3), 0..8_u64, prop::option::of(0..4_usize))
                    .prop_map(|(criteria, from, limit)| Op::Read { criteria, from, limit }),
            ]
        }

        fn criteria(specs: &[CriterionSpec]) -> Vec<Criterion> {
            specs
                .iter()
                .map(|(names, tags)| Criterion {
                    names: names.iter().map(|&name| EventName::new(NAMES[name]).unwrap()).collect(),
                    tags: tags
                        .iter()
                        .map(|&(key, value)| Tag::new(KEYS[key], VALUES[value]).unwrap())
                        .collect(),
                })
                .collect()
        }

        fn append(
            op_events: &[EventSpec],
            condition: Option<Condition>,
            (actor, correlation, causation, trace): MetadataSpec,
            id: Option<usize>,
        ) -> Append {
            Append {
                events: op_events
                    .iter()
                    .map(|(name, tags, payload)| NewEvent {
                        name: EventName::new(NAMES[*name]).unwrap(),
                        tags: tags
                            .iter()
                            .map(|&(key, value)| Tag::new(KEYS[key], VALUES[value]).unwrap())
                            .collect(),
                        payload: Payload::from_json(PAYLOADS[*payload]).unwrap(),
                        personal: Vec::new(),
                        personal_tags: Vec::new(),
                    })
                    .collect(),
                condition,
                metadata: Metadata {
                    actor: actor.map(|actor| Actor::new(ACTORS[actor]).unwrap()),
                    correlation: correlation.map(|id| CorrelationId::new(IDS[id]).unwrap()),
                    causation: causation.map(|(name, id)| Causation {
                        command: CommandName::new(NAMES[name]).unwrap(),
                        id: id.map(CommandId::new),
                    }),
                    trace: trace.map(|flags| {
                        let flags = TRACES[flags];
                        TraceParent::new(format!("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-{flags}"))
                            .unwrap()
                    }),
                },
                id: id.map(|id| AppendId::new(IDS[id]).unwrap()),
            }
        }

        /// A selection's head and events, with each payload's text, and without their times.
        type Comparable = (Position, Vec<(Position, String, Vec<Tag>, String, Metadata)>);

        fn comparable(selection: lamport::Result<Selection>) -> lamport::Result<Comparable> {
            selection.map(|selection| {
                let events = selection
                    .events
                    .into_iter()
                    .map(|event| {
                        let payload = event.payload.as_json().to_owned();
                        (
                            event.position,
                            event.name.as_str().to_owned(),
                            event.tags,
                            payload,
                            event.metadata,
                        )
                    })
                    .collect();
                (selection.head, events)
            })
        }

        /// Runs `ops` on both stores and returns the first answer on which they differ.
        async fn first_difference(
            ops: &[Op],
            memory: &Store,
            postgres: &Store,
            context: &ContextName,
        ) -> Option<String> {
            for (index, op) in ops.iter().enumerate() {
                match op {
                    Op::Append {
                        events,
                        condition,
                        metadata,
                        id,
                    } => {
                        let head = memory
                            .read(context, &[], Position::ZERO, Some(0))
                            .await
                            .unwrap()
                            .head
                            .value();
                        let condition = condition.as_ref().map(|(back, specs)| Condition {
                            marker: Position::new(if *back == 4 {
                                head + 1
                            } else {
                                head.saturating_sub(*back)
                            }),
                            criteria: criteria(specs),
                        });
                        let append = append(events, condition, *metadata, *id);
                        let (left, right): (lamport::Result<Appended>, _) = (
                            memory.append(context, &append).await,
                            postgres.append(context, &append).await,
                        );
                        if left != right {
                            return Some(format!("op {index} ({op:?}): memory {left:?}, postgres {right:?}"));
                        }
                    }
                    Op::Read {
                        criteria: specs,
                        from,
                        limit,
                    } => {
                        let criteria = criteria(specs);
                        let from = Position::new(*from);
                        let left = comparable(memory.read(context, &criteria, from, *limit).await);
                        let right = comparable(postgres.read(context, &criteria, from, *limit).await);
                        if left != right {
                            return Some(format!("op {index} ({op:?}): memory {left:?}, postgres {right:?}"));
                        }
                    }
                }
            }
            None
        }

        #[laravel::test(app = crate::support::create)]
        async fn both_engines_answer_random_operations_alike(_app: Application) {
            let mut runner = TestRunner::default();
            let strategy = prop::collection::vec(op(), 1..25);
            for case in 0..48 {
                let ops = strategy.new_tree(&mut runner).unwrap().current();
                let context = ContextName::new(format!("model_{case}")).unwrap();
                let tables = ContextTables::new(&context).unwrap();
                db::transaction(async |tx| lamport::create_context_tables(tx, &tables).await)
                    .await
                    .unwrap();
                let postgres = Store::postgres([(context.clone(), tables)]).unwrap();

                if let Some(difference) = first_difference(&ops, &Store::memory(), &postgres, &context).await {
                    panic!("case {case} differs at {difference}\nall operations: {ops:#?}");
                }
            }
        }
    }
}
