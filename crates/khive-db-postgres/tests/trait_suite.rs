//! Shared storage-trait behaviour suite executed against both SQLite and Postgres.
//!
//! All test cases under `tests/suite/` interact only with boxed `EntityStore`,
//! `NoteStore`, `GraphStore`, and `EventStore` trait objects.
//!
//! - `sqlite_trait_suite` runs every case against a fresh in-memory SQLite
//!   `StorageBackend`; every case must pass.
//! - `postgres_trait_suite` runs the exact same list against `PostgresStores`,
//!   each case in its own fresh schema (created and dropped per case). A method
//!   that refuses by name with `StorageError::Unsupported` causes that case to
//!   report `unserved` and appear in the end-of-run summary without failing the
//!   test. Any served method that returns wrong results or an unexpected error
//!   fails the test.
//! - When `KHIVE_TEST_POSTGRES_REQUIRED=1` is set without a non-empty
//!   `KHIVE_TEST_POSTGRES_URL`, the Postgres half fails instead of skipping.

#![cfg(feature = "postgres")]

#[path = "suite/mod.rs"]
mod suite;

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use khive_db::StorageBackend;
use khive_db_postgres::{OpenMode, PostgresStore, PostgresStores};
use khive_storage::{
    EntityStore, EventStore, GraphStore, NoteStore, PostgresUrl, StorageCapability, StorageError,
};

use suite::{all_cases, classify_result, CaseKind, CaseOutcome, SeedData, SuiteCase, SuiteReport};

fn live_url_from(
    url_var: Option<&str>,
    required_var: Option<&str>,
) -> Result<Option<PostgresUrl>, String> {
    match url_var {
        Some(text) if !text.is_empty() => PostgresUrl::parse(text).map(Some).map_err(|error| {
            format!("KHIVE_TEST_POSTGRES_URL is not a valid Postgres URL: {error}")
        }),
        _ => {
            if required_var == Some("1") {
                Err(
                    "KHIVE_TEST_POSTGRES_REQUIRED=1 is set and KHIVE_TEST_POSTGRES_URL is not"
                        .to_owned(),
                )
            } else {
                Ok(None)
            }
        }
    }
}

fn live_url() -> Option<PostgresUrl> {
    let url = std::env::var("KHIVE_TEST_POSTGRES_URL").ok();
    let required = std::env::var("KHIVE_TEST_POSTGRES_REQUIRED").ok();
    match live_url_from(url.as_deref(), required.as_deref()) {
        Ok(parsed) => parsed,
        Err(message) => panic!("{message}"),
    }
}

/// A schema name unique to this process and call.
fn fresh_schema(label: &str) -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.subsec_nanos())
        .unwrap_or(0);
    format!(
        "khive_suite_{label}_{}_{nanos}_{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

async fn drop_schema_named(store: &mut PostgresStore, schema: &str) {
    let statement = format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE");
    let transaction = store
        .write_transaction("test_cleanup")
        .await
        .expect("cleanup transaction");
    transaction
        .batch_execute(&statement)
        .await
        .expect("drop schema");
    transaction.commit().await.expect("commit drop schema");
}

/// Shared SQL seeding identical entity, key, alias, note, edge, and event rows
/// into either SQLite (`prefix = ""`) or a quoted Postgres schema
/// (`prefix = "\"schema\"."`).
fn seed_sql(prefix: &str, seed: &SeedData) -> String {
    format!(
        r#"
INSERT INTO {prefix}entities
  (id, namespace, kind, entity_type, name, description, properties, tags, created_at, updated_at)
VALUES
  ('{e_alpha}', 'local', 'concept', 'term', 'Alpha', 'first seeded concept', '{{"tier":"gold"}}', '["core","seed"]', 1000, 1500),
  ('{e_beta}', 'local', 'concept', 'term', 'Beta', NULL, '{{"tier":"silver"}}', '["core"]', 2000, 2000),
  ('{e_gamma}', 'local', 'document', 'spec', 'Gamma', NULL, NULL, '[]', 2000, 2000),
  ('{e_other}', 'other', 'concept', NULL, 'OtherNs', NULL, NULL, '[]', 3000, 3000),
  ('{e_del}', 'local', 'concept', NULL, 'Deleted', NULL, NULL, '[]', 500, 500);

INSERT INTO {prefix}entity_keys (namespace, kind, key, entity_id, created_at)
VALUES
  ('local', 'concept', 'key-alpha', '{e_alpha}', 1000),
  ('local', 'concept', 'key-released-only', '{e_del}', 500),
  ('local', 'concept', 'key-reclaimed', '{e_del}', 500);

UPDATE {prefix}entities SET deleted_at = 5000, version = 2 WHERE id = '{e_del}';

INSERT INTO {prefix}entity_keys (namespace, kind, key, entity_id, created_at)
VALUES ('local', 'concept', 'key-reclaimed', '{e_beta}', 6000);

INSERT INTO {prefix}entity_aliases (namespace, entity_id, alias, origin, created_at)
VALUES
  ('local', '{e_alpha}', 'alpha-short', 'caller', 1001),
  ('local', '{e_alpha}', 'AlphaAlt', 'rename', 1002),
  ('local', '{e_alpha}', 'shared-alias', 'merge', 1003),
  ('local', '{e_beta}', 'shared-alias', 'caller', 2001);

INSERT INTO {prefix}notes
  (id, namespace, kind, status, name, content, salience, decay_factor, expires_at, properties, created_at, updated_at, key)
VALUES
  ('{n_alpha}', 'local', 'observation', 'active', 'Seed Alpha', 'seeded alpha note', 0.8, 0.1, NULL, '{{"priority":1}}', 1000, 1000, 'seed/alpha'),
  ('{n_beta}', 'local', 'observation', 'active', 'Seed Beta', 'seeded beta note', NULL, NULL, NULL, '{{"priority":2}}', 2000, 2000, NULL),
  ('{n_gamma}', 'local', 'decision', 'active', 'Seed Gamma', 'seeded gamma note', NULL, NULL, NULL, '{{"priority":3}}', 2000, 2000, 'seed/gamma'),
  ('{n_other}', 'other', 'observation', 'active', NULL, 'other ns note', NULL, NULL, NULL, NULL, 3000, 3000, NULL),
  ('{n_del}', 'local', 'observation', 'active', NULL, 'deleted note', NULL, NULL, NULL, NULL, 500, 500, NULL);

UPDATE {prefix}notes SET deleted_at = 5000 WHERE id = '{n_del}';

INSERT INTO {prefix}graph_edges
  (namespace, id, source_id, target_id, relation, weight, created_at, updated_at, metadata)
VALUES
  ('local', '{g_ab}', '{na}', '{nb}', 'extends', 0.9, 1000, 1000, '{{"seed":true}}'),
  ('local', '{g_ac}', '{na}', '{nc}', 'supports', 0.5, 2000, 2000, NULL),
  ('local', '{g_da}', '{nd}', '{na}', 'extends', 0.8, 3000, 3000, NULL),
  ('local', '{g_be}', '{nb}', '{ne}', 'extends', 0.7, 4000, 4000, NULL),
  ('local', '{g_del}', '{nc}', '{nd}', 'depends_on', 0.6, 500, 500, NULL);

UPDATE {prefix}graph_edges SET deleted_at = 5000 WHERE id = '{g_del}';

INSERT INTO {prefix}events
  (id, namespace, verb, substrate, actor, kind, outcome, payload, payload_schema_version, duration_us, target_id, session_id, created_at)
VALUES
  ('{ev1}', 'local', 'create', 'entity', 'actor:alpha', 'entity_created', 'success', '{{"step":1}}', 1, 100, '{ev_tgt}', '{ev_sess}', 1000),
  ('{ev2}', 'local', 'search', 'note', 'actor:beta', 'search_executed', 'success', '{{"step":2}}', 1, 200, NULL, '{ev_sess}', 2000),
  ('{ev3}', 'local', 'update', 'entity', 'actor:alpha', 'entity_updated', 'success', '{{"step":3}}', 1, 300, '{ev_tgt}', NULL, 2000),
  ('{ev_other}', 'other', 'create', 'entity', 'actor:alpha', 'entity_created', 'success', '{{}}', 1, 50, NULL, NULL, 3000);
"#,
        e_alpha = seed.entity_alpha,
        e_beta = seed.entity_beta,
        e_gamma = seed.entity_gamma,
        e_other = seed.entity_other_ns,
        e_del = seed.entity_deleted,
        n_alpha = seed.note_alpha,
        n_beta = seed.note_beta,
        n_gamma = seed.note_gamma,
        n_other = seed.note_other_ns,
        n_del = seed.note_deleted,
        g_ab = seed.edge_a_to_b,
        g_ac = seed.edge_a_to_c,
        g_da = seed.edge_d_to_a,
        g_be = seed.edge_b_to_e,
        g_del = seed.edge_deleted,
        na = seed.node_a,
        nb = seed.node_b,
        nc = seed.node_c,
        nd = seed.node_d,
        ne = seed.node_e,
        ev1 = seed.event_one,
        ev2 = seed.event_two,
        ev3 = seed.event_three,
        ev_other = seed.event_other_ns,
        ev_tgt = seed.event_target,
        ev_sess = seed.event_session,
    )
}

async fn run_sqlite_case(case: &SuiteCase, seed: &SeedData) -> CaseOutcome {
    let backend = StorageBackend::memory().expect("in-memory sqlite backend");
    backend
        .prepare_core_schema()
        .expect("prepare sqlite core schema");
    if case.kind.needs_seed() {
        let sql = backend.sql();
        let mut writer = sql.writer().await.expect("sqlite writer");
        writer
            .execute_script(seed_sql("", seed))
            .await
            .expect("seed sqlite fixture");
    }

    let seed_owned = seed.clone();
    let future = match case.kind {
        CaseKind::Entity(f) => f(Box::new(backend) as Box<dyn EntityStore>),
        CaseKind::SeededEntity(f) => f(Box::new(backend) as Box<dyn EntityStore>, seed_owned),
        CaseKind::Note(f) => f(Box::new(backend) as Box<dyn NoteStore>),
        CaseKind::SeededNote(f) => f(Box::new(backend) as Box<dyn NoteStore>, seed_owned),
        CaseKind::Graph(f) => f(Box::new(backend) as Box<dyn GraphStore>),
        CaseKind::SeededGraph(f) => f(Box::new(backend) as Box<dyn GraphStore>, seed_owned),
        CaseKind::Event(f) => f(Box::new(backend) as Box<dyn EventStore>),
        CaseKind::SeededEvent(f) => f(Box::new(backend) as Box<dyn EventStore>, seed_owned),
    };
    classify_result(tokio::spawn(future).await)
}

async fn run_postgres_case(
    url: &PostgresUrl,
    admin: &mut PostgresStore,
    case: &SuiteCase,
    seed: &SeedData,
) -> CaseOutcome {
    let schema = fresh_schema("case");
    let mut store = PostgresStore::open(url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open postgres case schema");
    if case.kind.needs_seed() {
        let prefix = format!("\"{schema}\".");
        let tx = store
            .write_transaction("test_seed")
            .await
            .expect("postgres seed transaction");
        tx.batch_execute(&seed_sql(&prefix, seed))
            .await
            .expect("seed postgres fixture");
        tx.commit().await.expect("commit postgres seed");
    }

    let stores = PostgresStores::new(store);
    // A handle writes through the store traits only while it holds the writer claim for its
    // project, so each case takes the claim for its own schema before it runs.
    if let Err(error) = stores
        .take_writer_claim(&schema, "trait-suite", Duration::from_secs(60))
        .await
    {
        drop_schema_named(admin, &schema).await;
        panic!("take the writer claim for the case project: {error}");
    }
    let seed_owned = seed.clone();
    let future = match case.kind {
        CaseKind::Entity(f) => f(Box::new(stores) as Box<dyn EntityStore>),
        CaseKind::SeededEntity(f) => f(Box::new(stores) as Box<dyn EntityStore>, seed_owned),
        CaseKind::Note(f) => f(Box::new(stores) as Box<dyn NoteStore>),
        CaseKind::SeededNote(f) => f(Box::new(stores) as Box<dyn NoteStore>, seed_owned),
        CaseKind::Graph(f) => f(Box::new(stores) as Box<dyn GraphStore>),
        CaseKind::SeededGraph(f) => f(Box::new(stores) as Box<dyn GraphStore>, seed_owned),
        CaseKind::Event(f) => f(Box::new(stores) as Box<dyn EventStore>),
        CaseKind::SeededEvent(f) => f(Box::new(stores) as Box<dyn EventStore>, seed_owned),
    };
    let outcome = classify_result(tokio::spawn(future).await);
    // Always drop the case's schema even if the case panicked or failed.
    drop_schema_named(admin, &schema).await;
    outcome
}

#[tokio::test]
async fn sqlite_trait_suite() {
    let seed = SeedData::deterministic();
    let mut report = SuiteReport::new("sqlite");
    for case in all_cases() {
        let outcome = run_sqlite_case(&case, &seed).await;
        report.push(case.name, outcome);
    }
    eprintln!("{report}");
    assert!(
        report.unserved().is_empty() && report.failed().is_empty(),
        "every storage trait case must pass on SQLite:\n{report}"
    );
}

#[tokio::test]
async fn postgres_trait_suite() {
    let Some(url) = live_url() else { return };
    let seed = SeedData::deterministic();
    let admin_schema = fresh_schema("admin");
    let mut admin = PostgresStore::open(&url, &admin_schema, OpenMode::ReadWrite)
        .await
        .expect("open admin schema");

    let mut report = SuiteReport::new("postgres");
    for case in all_cases() {
        let outcome = run_postgres_case(&url, &mut admin, &case, &seed).await;
        report.push(case.name, outcome);
    }

    drop_schema_named(&mut admin, &admin_schema).await;
    eprintln!("{report}");
    assert!(
        report.failed().is_empty(),
        "served Postgres methods must match SQLite behaviour:\n{report}"
    );
}

#[test]
fn postgres_required_without_url_is_refused() {
    assert!(live_url_from(None, Some("1")).is_err());
    assert!(live_url_from(Some(""), Some("1")).is_err());
    assert!(live_url_from(None, None)
        .expect("optional without url")
        .is_none());
    assert!(live_url_from(Some(""), None)
        .expect("optional empty url")
        .is_none());
    assert!(live_url_from(
        Some("postgres://postgres:postgres@127.0.0.1:54322/postgres?sslmode=disable"),
        Some("1")
    )
    .expect("valid url")
    .is_some());
}

#[tokio::test]
async fn runner_classifies_named_refusal_as_unserved_and_wrong_behaviour_as_failed() {
    let unserved = classify_result(
        tokio::spawn(async {
            Err::<(), StorageError>(StorageError::Unsupported {
                capability: StorageCapability::Notes,
                operation: "get_note".into(),
                message: "not served".into(),
            })
        })
        .await,
    );
    assert_eq!(
        unserved,
        CaseOutcome::Unserved {
            capability: StorageCapability::Notes,
            operation: "get_note".to_owned(),
        }
    );

    let unnamed_unsupported = classify_result(
        tokio::spawn(async {
            Err::<(), StorageError>(StorageError::Unsupported {
                capability: StorageCapability::Notes,
                operation: "".into(),
                message: "missing name".into(),
            })
        })
        .await,
    );
    assert!(matches!(unnamed_unsupported, CaseOutcome::Failed(_)));

    let wrong = classify_result(
        tokio::spawn(async {
            assert_eq!(1, 2, "wrong result");
            Ok::<(), StorageError>(())
        })
        .await,
    );
    assert!(matches!(wrong, CaseOutcome::Failed(msg) if msg.contains("wrong result")));
}
