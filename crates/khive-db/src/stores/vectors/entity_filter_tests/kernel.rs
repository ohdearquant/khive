use std::sync::{Arc, Mutex};

use khive_storage::{VectorSearchHit, VectorSearchRequest};
use serde_json::{json, Map, Value};
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::Layer;

use super::support::*;

#[derive(Default)]
struct Fields(Map<String, Value>);
impl Visit for Fields {
    fn record_u64(&mut self, field: &Field, value: u64) {
        self.0.insert(field.name().into(), json!(value));
    }
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().into(), json!(value));
    }
    fn record_debug(&mut self, _field: &Field, _value: &dyn std::fmt::Debug) {}
}
struct Capture(Arc<Mutex<Vec<Value>>>);
impl<S: Subscriber> Layer<S> for Capture {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        if matches!(
            event.metadata().target(),
            "khive_db::stores::vectors::entity_filter" | "khive_db::stores::vectors::tie_widening"
        ) {
            let mut fields = Fields::default();
            event.record(&mut fields);
            fields
                .0
                .insert("target".into(), json!(event.metadata().target()));
            self.0.lock().unwrap().push(Value::Object(fields.0));
        }
    }
}

fn run(
    f: &Fixture,
    request: VectorSearchRequest,
    host_limit: Option<i32>,
) -> (Vec<VectorSearchHit>, Vec<Value>) {
    let store = f.unbound().bind_entity_source();
    let captured = Arc::new(Mutex::new(Vec::new()));
    let _subscriber = tracing::subscriber::set_default(
        tracing_subscriber::registry().with(Capture(Arc::clone(&captured))),
    );
    let query = store.prepare_search(request).unwrap();
    let hits = f
        .backend
        .pool()
        .writer()
        .unwrap()
        .autocommit_sqlite(|conn| {
            let previous = host_limit.map(|limit| {
                conn.set_limit(rusqlite::limits::Limit::SQLITE_LIMIT_VARIABLE_NUMBER, limit)
                    .unwrap()
            });
            let tx = rusqlite::Transaction::new_unchecked(
                conn,
                rusqlite::TransactionBehavior::Deferred,
            )?;
            let result = query(&tx);
            tx.commit()?;
            if let Some(previous) = previous {
                conn.set_limit(
                    rusqlite::limits::Limit::SQLITE_LIMIT_VARIABLE_NUMBER,
                    previous,
                )
                .unwrap();
            }
            result
        })
        .unwrap();
    let events = captured.lock().unwrap().clone();
    (hits, events)
}

fn trace<'a>(events: &'a [Value], target: &str) -> &'a Value {
    let matching: Vec<_> = events
        .iter()
        .filter(|event| event["target"] == target)
        .collect();
    assert_eq!(matching.len(), 1, "exactly one trace per executed kernel");
    matching[0]
}

#[test]
fn native_initial_widened_and_both_scalar_paths_use_the_same_eligible_population() {
    for (case, top_k, attempts, fallback) in [
        ("initial", 1, 1, "none"),
        ("widened", 2, 2, "none"),
        ("tie_overflow", 1, 12, "tie_exhausted_limit"),
        ("direct_scalar", 4096, 0, "direct_over_limit"),
    ] {
        for reverse in [false, true] {
            let f = Fixture::new();
            let mut rows = vec![Row::new(1, "project", None, [1.0, 0.0, 0.0])];
            let expected = match case {
                "initial" => {
                    rows.push(Row::new(100, "concept", None, [0.0, 1.0, 0.0]));
                    rows.push(Row::new(101, "concept", None, [-1.0, 0.0, 0.0]));
                    vec![100]
                }
                "widened" => {
                    rows.extend(
                        (100..103).map(|id| Row::new(id, "concept", None, [1.0, 0.0, 0.0])),
                    );
                    rows.push(Row::new(103, "concept", None, [0.0, 1.0, 0.0]));
                    vec![100, 101]
                }
                _ => {
                    rows.extend(
                        (100..4200).map(|id| Row::new(id, "concept", None, [1.0, 0.0, 0.0])),
                    );
                    if top_k == 1 {
                        vec![100]
                    } else {
                        (100..4196).collect()
                    }
                }
            };
            if reverse {
                rows.reverse();
            }
            f.seed(&rows);
            let (hits, events) = run(&f, request(top_k, Some(kind(&["concept"]))), Some(16));
            assert_eq!(ids(&hits), expected, "{case}, reverse={reverse}");
            for (index, hit) in hits.iter().enumerate() {
                assert_eq!(hit.rank, index as u32 + 1);
                assert_eq!(
                    hit.score,
                    khive_score::DeterministicScore::from_f64(if case == "initial" {
                        0.0
                    } else {
                        1.0
                    })
                );
            }
            let actual = trace(&events, "khive_db::stores::vectors::entity_filter");
            assert_eq!(actual["knn_attempts"], attempts);
            assert_eq!(actual["scalar_fallback"], fallback);
            assert_eq!(actual["physical_vectors"], rows.len());
            assert_eq!(actual["eligible_entities"], rows.len() - 1);
            assert_eq!(actual["eligible_vectors"], rows.len() - 1);
            assert_eq!(actual["dimensions"], 3);
            assert_eq!(actual["outcome"], "completed");
            // The no-filter control still traverses the same selected branch,
            // but its closer/tie-preceding outsider must enter the result.
            let (unfiltered, events) = run(&f, request(top_k, None), Some(16));
            assert_eq!(unfiltered[0].subject_id.as_u128(), 1);
            let actual = trace(&events, "khive_db::stores::vectors::tie_widening");
            assert_eq!(actual["knn_attempts"], attempts);
            assert_eq!(actual["scalar_fallback"], fallback);
        }
    }
}

#[test]
fn eligible_ids_above_host_parameter_limit_do_not_require_one_placeholder_each() {
    let f = Fixture::new();
    let mut rows: Vec<_> = (100..900)
        .map(|id| Row::new(id, "concept", None, [0.0, 1.0, 0.0]))
        .collect();
    rows[0].embedding = Some([1.0, 0.0, 0.0]);
    let mut absent = Row::new(999, "concept", None, [1.0, 0.0, 0.0]);
    absent.embedding = None;
    rows.push(absent);
    rows.push(Row::new(1, "project", None, [1.0, 0.0, 0.0]));
    f.seed(&rows);
    let (hits, events) = run(
        &f,
        request(1, Some(kind(&["concept", "concept"]))),
        Some(16),
    );
    assert_eq!(ids(&hits), [100]);
    let actual = trace(&events, "khive_db::stores::vectors::entity_filter");
    assert_eq!(actual["eligible_entities"], 801);
    assert_eq!(actual["eligible_vectors"], 800);
    assert_eq!(actual["physical_vectors"], 801);
    assert_eq!(actual["knn_attempts"], 1);
    assert_eq!(actual["scalar_fallback"], "none");
}

#[test]
fn shadow_map_presence_equals_a_scan_of_the_virtual_table() {
    let f = Fixture::new();
    let mut rows: Vec<_> = (100..140)
        .map(|id| Row::new(id, "concept", None, [0.0, 1.0, 0.0]))
        .collect();
    let mut absent = Row::new(150, "concept", None, [1.0, 0.0, 0.0]);
    absent.embedding = None;
    rows.push(absent);
    rows.push(Row::new(151, "concept", None, [1.0, 0.0, 0.0]));
    let mut orphan = Row::new(152, "concept", None, [1.0, 0.0, 0.0]);
    orphan.orphan = true;
    rows.push(orphan);
    let mut foreign = Row::new(153, "concept", None, [1.0, 0.0, 0.0]);
    foreign.vector_namespace = "other";
    rows.push(foreign);
    let mut deleted = Row::new(154, "concept", None, [1.0, 0.0, 0.0]);
    deleted.deleted = true;
    rows.push(deleted);
    rows.push(Row::new(1, "project", None, [1.0, 0.0, 0.0]));
    f.seed(&rows);
    // A vector removed through the store's delete must leave both readings.
    let removed = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(f.store.delete(uuid::Uuid::from_u128(151)))
        .unwrap();
    assert!(removed);

    let store = f.unbound().bind_entity_source();
    let filter = super::super::entity_filter::EntityFilter::prepare(
        &store,
        &request(1, Some(kind(&["concept"]))),
        &khive_storage::VectorMetadataFilter::default(),
    )
    .unwrap()
    .expect("a kind selector makes the filter active");
    let (population, scanned) = f
        .backend
        .pool()
        .writer()
        .unwrap()
        .autocommit_sqlite(|conn| {
            let population = filter.population(conn, "vec_entity_filter")?;
            // The presence stage as it read before the shadow map: a scan of the
            // virtual table joined to the same eligible rows.
            let scanned: (i64, i64, i64, String) = conn.query_row(
                "WITH eligible AS MATERIALIZED (SELECT id FROM entities WHERE namespace = 'local' \
                   AND deleted_at IS NULL AND kind = 'concept'), \
                 present AS MATERIALIZED (SELECT subject_id FROM vec_entity_filter), \
                 matched AS MATERIALIZED (SELECT eligible.id FROM eligible \
                   JOIN present ON present.subject_id = eligible.id ORDER BY eligible.id) \
                 SELECT (SELECT COUNT(*) FROM present), (SELECT COUNT(*) FROM eligible), \
                   (SELECT COUNT(*) FROM matched), (SELECT json_group_array(id) FROM matched)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )?;
            Ok((population, scanned))
        })
        .unwrap();

    // Present and eligible: 100..140 and the vector filed under another
    // namespace. Not listed: 150 (no vector), 151 (vector deleted), 152 (no
    // entity), 154 (entity deleted), 1 (other kind).
    let expected: Vec<String> = (100..140)
        .chain([153])
        .map(|id| uuid::Uuid::from_u128(id).to_string())
        .collect();
    let listed: Vec<String> = serde_json::from_str(&population.ids_json).unwrap();
    assert_eq!(listed, expected);
    assert_eq!(population.ids_json, scanned.3);
    assert_eq!(population.physical_vectors, 44);
    assert_eq!(population.physical_vectors as i64, scanned.0);
    assert_eq!(population.eligible_entities, 43);
    assert_eq!(population.eligible_entities as i64, scanned.1);
    assert_eq!(population.eligible_vectors, 41);
    assert_eq!(population.eligible_vectors as i64, scanned.2);

    // The listed IDs are accepted by the native IN restriction.
    let (hits, _) = run(&f, request(1, Some(kind(&["concept"]))), Some(16));
    assert_eq!(hits.len(), 1);
    assert!((100..140).contains(&hits[0].subject_id.as_u128()));
}

#[test]
#[ignore = "owner-run A7 population/cost measurement; no elapsed threshold"]
fn measure_one_hundred_thousand_eligible_native_ids() {
    let f = Fixture::new();
    let mut rows: Vec<_> = (100..100_100)
        .map(|id| Row::new(id, "concept", None, [0.0, 1.0, 0.0]))
        .collect();
    rows[0].embedding = Some([1.0, 0.0, 0.0]);
    rows.push(Row::new(1, "project", None, [1.0, 0.0, 0.0]));
    f.seed(&rows);
    let (hits, events) = run(&f, request(1, Some(kind(&["concept"]))), Some(16));
    assert_eq!(ids(&hits), [100]);
    let actual = trace(&events, "khive_db::stores::vectors::entity_filter");
    assert_eq!(actual["physical_vectors"], 100_001);
    assert_eq!(actual["eligible_entities"], 100_000);
    assert_eq!(actual["eligible_vectors"], 100_000);
    assert_eq!(actual["dimensions"], 3);
    assert_eq!(actual["knn_attempts"], 1);
    assert_eq!(actual["scalar_fallback"], "none");
    for key in ["eligibility_micros", "search_micros", "total_micros"] {
        assert!(actual[key].as_u64().is_some());
    }
    eprintln!("A7_COST {}", serde_json::to_string(actual).unwrap());
}
