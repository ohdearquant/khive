//! Concurrent multi-writer races and two-schema role isolation against a live Postgres
//! (ADR-228 R6, R8). Each test opens independent connections on a fresh schema and cleans up
//! every schema and role it creates.

#![cfg(feature = "postgres")]

mod common;

use std::collections::BTreeSet;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use chrono::{TimeZone, Utc};
use common::{count, drop_schema, fresh_schema, live_url, take_test_claim};
use khive_db_postgres::{OpenMode, PostgresStore, PostgresStores};
use khive_storage::{
    Edge, EdgeRelation, Entity, EntityStore, Event, EventOutcome, EventStore, GraphStore, LinkId,
    Note, NoteStore, PostgresUrl, StorageCapability, StorageError, SubstrateKind,
};
use khive_types::EventKind;
use tokio::sync::{Barrier, Mutex, MutexGuard};
use tokio_postgres::error::SqlState;
use tokio_postgres::types::Type;
use uuid::Uuid;

const TASKS: usize = 8;
const OPS_PER_TASK: usize = 50;

/// Run one multi-connection test at a time so parallel test threads do not exhaust the server's
/// `max_connections` (each test opens up to `TASKS` + 1 independent connections).
async fn test_gate() -> MutexGuard<'static, ()> {
    static GATE: OnceLock<Mutex<()>> = OnceLock::new();
    GATE.get_or_init(|| Mutex::new(())).lock().await
}

fn pg_error(error: &StorageError) -> Option<&tokio_postgres::Error> {
    match error {
        StorageError::Driver { source, .. } => source.downcast_ref::<tokio_postgres::Error>(),
        _ => None,
    }
}

fn is_permission_denied(error: &StorageError) -> bool {
    pg_error(error).is_some_and(|pg| pg.code() == Some(&SqlState::INSUFFICIENT_PRIVILEGE))
}

fn url_for_role(base: &PostgresUrl, role: &str, password: &str) -> PostgresUrl {
    let login_user = match base.user().and_then(|user| user.split_once('.')) {
        Some((_, tenant)) => format!("{role}.{tenant}"),
        None => role.to_owned(),
    };
    let host = if base.host().contains(':') {
        format!("[{}]", base.host())
    } else {
        base.host().to_owned()
    };
    let mut text = format!("postgres://{login_user}:{password}@{host}:{}", base.port());
    if let Some(db) = base.database() {
        text.push('/');
        text.push_str(db);
    }
    if !base.params().is_empty() {
        text.push('?');
        for (index, (name, value)) in base.params().iter().enumerate() {
            if index > 0 {
                text.push('&');
            }
            text.push_str(name);
            text.push('=');
            text.push_str(value);
        }
    }
    PostgresUrl::parse(&text).expect("valid role Postgres URL")
}

#[tokio::test]
async fn concurrent_entity_key_creation_admits_one_winner_and_refuses_losers() {
    let Some(url) = live_url() else { return };
    let _gate = test_gate().await;
    let schema = fresh_schema("race_ekey");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open schema");

    // 1A. Caller keys in entity_keys: 8 independent connections race on the same
    // (namespace, kind, key) for 50 rounds. Each task inserts its entity and claims the key in
    // one transaction. Exactly one writer wins per key; every loser rolls back and fails with a
    // unique constraint violation on idx_entity_keys_held (matching SQLite's
    // SQLITE_CONSTRAINT_UNIQUE on idx_entity_keys_held wrapped as StorageError::Driver).
    let mut key_handles = Vec::with_capacity(TASKS);
    for _ in 0..TASKS {
        key_handles.push(
            PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
                .await
                .expect("open key writer"),
        );
    }

    let key_barriers: Arc<Vec<Barrier>> = Arc::new(
        (0..OPS_PER_TASK)
            .map(|_| Barrier::new(TASKS))
            .collect::<Vec<_>>(),
    );

    let mut key_tasks = Vec::with_capacity(TASKS);
    for (task_idx, mut raw_store) in key_handles.into_iter().enumerate() {
        let schema_name = schema.clone();
        let key_barriers = Arc::clone(&key_barriers);
        key_tasks.push(tokio::spawn(async move {
            let mut key_outcomes = Vec::with_capacity(OPS_PER_TASK);
            for round in 0..OPS_PER_TASK {
                let entity_id = Uuid::new_v4();
                let entity_id_str = entity_id.to_string();
                let name = format!("holder-{round}-{task_idx}");
                let key = format!("contested-key-{round}");
                let created_at = 1_000 + round as i64;
                let entity_sql = format!(
                    "INSERT INTO \"{schema_name}\".entities \
                       (id, namespace, kind, name, created_at, updated_at) \
                     VALUES ($1, $2, $3, $4, $5, $5)"
                );
                let key_sql = format!(
                    "INSERT INTO \"{schema_name}\".entity_keys \
                       (namespace, kind, key, entity_id, created_at) \
                     VALUES ($1, $2, $3, $4, $5)"
                );

                key_barriers[round].wait().await;
                let tx = raw_store
                    .write_transaction("claim_entity_key")
                    .await
                    .expect("start key tx");
                tx.query_typed(
                    &entity_sql,
                    &[
                        (&entity_id_str, Type::TEXT),
                        (&"ns", Type::TEXT),
                        (&"concept", Type::TEXT),
                        (&name, Type::TEXT),
                        (&created_at, Type::INT8),
                    ],
                )
                .await
                .expect("insert candidate entity");
                let outcome = match tx
                    .query_typed(
                        &key_sql,
                        &[
                            (&"ns", Type::TEXT),
                            (&"concept", Type::TEXT),
                            (&key, Type::TEXT),
                            (&entity_id_str, Type::TEXT),
                            (&created_at, Type::INT8),
                        ],
                    )
                    .await
                {
                    Ok(_) => {
                        tx.commit().await.expect("commit winning key");
                        Ok(entity_id)
                    }
                    Err(error) => {
                        drop(tx);
                        Err(StorageError::driver(
                            StorageCapability::Entities,
                            "claim_entity_key",
                            error,
                        ))
                    }
                };
                key_outcomes.push(outcome);
            }
            key_outcomes
        }));
    }

    let mut per_round_key_winners: Vec<Vec<Uuid>> = vec![Vec::new(); OPS_PER_TASK];
    let mut per_round_key_losers = vec![0usize; OPS_PER_TASK];
    for task in key_tasks {
        let key_outcomes = task.await.expect("join key task");
        for (round, outcome) in key_outcomes.into_iter().enumerate() {
            match outcome {
                Ok(entity_id) => per_round_key_winners[round].push(entity_id),
                Err(error) => {
                    assert!(
                        matches!(
                            error,
                            StorageError::Driver {
                                capability: StorageCapability::Entities,
                                ..
                            }
                        ),
                        "expected Entities Driver error for duplicate key, got {error:?}"
                    );
                    let pg = pg_error(&error).expect("tokio_postgres::Error source");
                    let db = pg.as_db_error().expect("database error");
                    assert_eq!(
                        *db.code(),
                        SqlState::UNIQUE_VIOLATION,
                        "expected UNIQUE_VIOLATION on entity_keys, got {db:?}"
                    );
                    assert_eq!(
                        db.constraint(),
                        Some("idx_entity_keys_held"),
                        "expected idx_entity_keys_held constraint, got {db:?}"
                    );
                    per_round_key_losers[round] += 1;
                }
            }
        }
    }

    // 1B. Entity primary-key conditional insert (insert_entity_if_absent): 8 independent
    // PostgresStores handles race on 50 shared UUIDs. Exactly one returns Ok(true) and seven
    // return Ok(false), matching SqlEntityStore::insert_entity_if_absent on SQLite.
    let mut store_handles = Vec::with_capacity(TASKS);
    for idx in 0..TASKS {
        let stores = PostgresStores::new(
            PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
                .await
                .expect("open writer stores"),
        );
        take_test_claim(
            &stores,
            &format!("race-ekey-{idx}"),
            &format!("holder-{idx}"),
        )
        .await;
        store_handles.push(stores);
    }
    let id_barriers: Arc<Vec<Barrier>> = Arc::new(
        (0..OPS_PER_TASK)
            .map(|_| Barrier::new(TASKS))
            .collect::<Vec<_>>(),
    );
    let shared_ids: Arc<Vec<Uuid>> = Arc::new((0..OPS_PER_TASK).map(|_| Uuid::new_v4()).collect());

    let mut id_tasks = Vec::with_capacity(TASKS);
    for (task_idx, stores) in store_handles.into_iter().enumerate() {
        let id_barriers = Arc::clone(&id_barriers);
        let shared_ids = Arc::clone(&shared_ids);
        id_tasks.push(tokio::spawn(async move {
            let mut id_outcomes = Vec::with_capacity(OPS_PER_TASK);
            for round in 0..OPS_PER_TASK {
                let id = shared_ids[round];
                let entity = Entity::minimal(
                    id,
                    "ns",
                    "concept",
                    format!("pk-winner-{round}-{task_idx}"),
                    2_000 + round as i64,
                    2_000 + round as i64,
                );
                id_barriers[round].wait().await;
                let inserted = stores
                    .insert_entity_if_absent(entity)
                    .await
                    .expect("insert_entity_if_absent");
                id_outcomes.push((inserted, format!("pk-winner-{round}-{task_idx}")));
            }
            id_outcomes
        }));
    }

    let mut per_round_id_winners: Vec<Vec<String>> = vec![Vec::new(); OPS_PER_TASK];
    for task in id_tasks {
        let id_outcomes = task.await.expect("join id task");
        for (round, (inserted, name)) in id_outcomes.into_iter().enumerate() {
            if inserted {
                per_round_id_winners[round].push(name);
            }
        }
    }

    let reader = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
            .await
            .expect("open reader"),
    );

    for round in 0..OPS_PER_TASK {
        assert_eq!(
            per_round_key_winners[round].len(),
            1,
            "round {round} must have exactly one entity_keys winner"
        );
        assert_eq!(
            per_round_key_losers[round],
            TASKS - 1,
            "round {round} must refuse every losing entity_keys claim"
        );
        assert_eq!(
            per_round_id_winners[round].len(),
            1,
            "round {round} must have exactly one insert_entity_if_absent winner"
        );
        let stored = reader
            .get_entity(shared_ids[round])
            .await
            .expect("read winning entity")
            .expect("winning entity exists");
        assert_eq!(stored.name, per_round_id_winners[round][0]);
        assert_eq!(stored.version, 1);
    }

    let s = format!("\"{schema}\"");
    assert_eq!(
        count(
            &mut admin,
            &format!("SELECT count(*) FROM {s}.entity_keys WHERE released_at IS NULL")
        )
        .await,
        OPS_PER_TASK as i64
    );
    let expected_entities = (2 * OPS_PER_TASK) as i64;
    assert_eq!(
        count(&mut admin, &format!("SELECT count(*) FROM {s}.entities")).await,
        expected_entities
    );
    assert_eq!(
        count(
            &mut admin,
            &format!("SELECT count(DISTINCT seq) FROM {s}.entities_seq")
        )
        .await,
        expected_entities
    );

    drop(reader);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn concurrent_edge_natural_key_upserts_leave_one_live_row() {
    let Some(url) = live_url() else { return };
    let _gate = test_gate().await;
    let schema = fresh_schema("race_edge");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open schema");

    let mut handles = Vec::with_capacity(TASKS);
    for idx in 0..TASKS {
        let stores = PostgresStores::new(
            PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
                .await
                .expect("open edge writer"),
        );
        take_test_claim(
            &stores,
            &format!("race-edge-{idx}"),
            &format!("holder-{idx}"),
        )
        .await;
        handles.push(stores);
    }

    // 50 distinct natural keys:
    // - rounds 0..25: every writer submits a fresh LinkId for the same natural key
    // - rounds 25..50: every writer submits the same LinkId AND same natural key from empty
    let natural_keys: Arc<Vec<(Uuid, Uuid, LinkId)>> = Arc::new(
        (0..OPS_PER_TASK)
            .map(|_| (Uuid::new_v4(), Uuid::new_v4(), LinkId::from(Uuid::new_v4())))
            .collect(),
    );
    let barriers: Arc<Vec<Barrier>> = Arc::new(
        (0..OPS_PER_TASK)
            .map(|_| Barrier::new(TASKS))
            .collect::<Vec<_>>(),
    );

    let mut tasks = Vec::with_capacity(TASKS);
    for (task_idx, stores) in handles.into_iter().enumerate() {
        let natural_keys = Arc::clone(&natural_keys);
        let barriers = Arc::clone(&barriers);
        tasks.push(tokio::spawn(async move {
            let mut errors = Vec::new();
            for round in 0..OPS_PER_TASK {
                let (source_id, target_id, shared_edge_id) = natural_keys[round];
                let edge_id = if round < OPS_PER_TASK / 2 {
                    LinkId::from(Uuid::new_v4())
                } else {
                    shared_edge_id
                };
                let ts = Utc
                    .timestamp_micros(10_000 + (round * TASKS + task_idx) as i64)
                    .single()
                    .expect("valid timestamp");
                let edge = Edge {
                    id: edge_id,
                    namespace: "ns".to_owned(),
                    source_id,
                    target_id,
                    relation: EdgeRelation::Supports,
                    weight: 0.1 * (task_idx as f64 + 1.0),
                    created_at: ts,
                    updated_at: ts,
                    deleted_at: None,
                    metadata: Some(serde_json::json!({ "writer": task_idx, "round": round })),
                    target_backend: Some("local".to_owned()),
                };
                barriers[round].wait().await;
                if let Err(error) = stores.upsert_edge(edge).await {
                    errors.push(format!("round {round} task {task_idx}: {error}"));
                }
            }
            errors
        }));
    }

    let mut errors = Vec::new();
    for task in tasks {
        errors.extend(task.await.expect("join edge writer"));
    }
    assert!(
        errors.is_empty(),
        "concurrent upsert_edge failures: {errors:?}"
    );

    let s = format!("\"{schema}\"");
    assert_eq!(
        count(
            &mut admin,
            &format!("SELECT count(*) FROM {s}.graph_edges WHERE deleted_at IS NULL")
        )
        .await,
        OPS_PER_TASK as i64
    );
    assert_eq!(
        count(&mut admin, &format!("SELECT count(*) FROM {s}.graph_edges")).await,
        OPS_PER_TASK as i64
    );
    assert_eq!(
        count(
            &mut admin,
            &format!("SELECT count(DISTINCT seq) FROM {s}.graph_edges_seq")
        )
        .await,
        OPS_PER_TASK as i64
    );
    for (round, (source_id, target_id, _)) in natural_keys.iter().enumerate() {
        let rows = count(
            &mut admin,
            &format!(
                "SELECT count(*) FROM {s}.graph_edges \
                 WHERE namespace = 'ns' AND source_id = '{source_id}' \
                   AND target_id = '{target_id}' AND relation = 'supports' \
                   AND deleted_at IS NULL"
            ),
        )
        .await;
        assert_eq!(
            rows, 1,
            "natural key in round {round} must resolve to one live row"
        );
    }

    drop_schema(&mut admin).await;
}

/// SQLite's `events` table (`crates/khive-db/sql/events-ddl.sql`, `crates/khive-db/src/stores/event.rs`,
/// `crates/khive-db/sql/events-cursor-page.sql`) has no sequence column and no `events_seq` table:
/// events are keyed by `id TEXT PRIMARY KEY` and ordered by `(created_at, id)`. Under concurrent
/// appends every distinct event (and its derived observations) is stored once, and racing on a
/// duplicate event id admits one winner and refuses every loser with a primary-key violation.
#[tokio::test]
async fn concurrent_event_appends_store_every_event_once() {
    let Some(url) = live_url() else { return };
    let _gate = test_gate().await;
    let schema = fresh_schema("race_event");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open schema");

    let mut handles = Vec::with_capacity(TASKS);
    for idx in 0..TASKS {
        let stores = PostgresStores::new(
            PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
                .await
                .expect("open event writer"),
        );
        take_test_claim(
            &stores,
            &format!("race-event-{idx}"),
            &format!("holder-{idx}"),
        )
        .await;
        handles.push(stores);
    }

    let start_barrier = Arc::new(Barrier::new(TASKS));
    let dup_rounds = 10usize;
    let dup_ids: Arc<Vec<Uuid>> = Arc::new((0..dup_rounds).map(|_| Uuid::new_v4()).collect());
    let dup_barriers: Arc<Vec<Barrier>> = Arc::new(
        (0..dup_rounds)
            .map(|_| Barrier::new(TASKS))
            .collect::<Vec<_>>(),
    );

    let mut tasks = Vec::with_capacity(TASKS);
    for (task_idx, stores) in handles.into_iter().enumerate() {
        let start_barrier = Arc::clone(&start_barrier);
        let dup_ids = Arc::clone(&dup_ids);
        let dup_barriers = Arc::clone(&dup_barriers);
        tasks.push(tokio::spawn(async move {
            let mut appended_ids = Vec::with_capacity(OPS_PER_TASK);
            start_barrier.wait().await;
            for step in 0..OPS_PER_TASK {
                let target = Uuid::new_v4();
                let mut event = Event::new(
                    "ns",
                    "create",
                    EventKind::EntityCreated,
                    SubstrateKind::Entity,
                    format!("writer-{task_idx}"),
                )
                .with_outcome(EventOutcome::Success)
                .with_target(target)
                .with_payload(serde_json::json!({ "writer": task_idx, "step": step }));
                event.created_at = 50_000 + (step * TASKS + task_idx) as i64;
                let id = event.id;
                stores.append_event(event).await.expect("append event");
                appended_ids.push(id);
            }

            let mut dup_outcomes = Vec::with_capacity(dup_rounds);
            for round in 0..dup_rounds {
                let mut event = Event::new(
                    "ns",
                    "create",
                    EventKind::EntityCreated,
                    SubstrateKind::Entity,
                    format!("writer-{task_idx}"),
                )
                .with_outcome(EventOutcome::Success)
                .with_target(Uuid::new_v4());
                event.id = dup_ids[round];
                event.created_at = 90_000 + round as i64;
                dup_barriers[round].wait().await;
                dup_outcomes.push(stores.append_event(event).await);
            }
            (appended_ids, dup_outcomes)
        }));
    }

    let mut expected_ids = BTreeSet::new();
    let mut dup_wins = vec![0usize; dup_rounds];
    let mut dup_losses = vec![0usize; dup_rounds];
    for task in tasks {
        let (ids, dup_outcomes) = task.await.expect("join event writer");
        for id in ids {
            assert!(expected_ids.insert(id.to_string()));
        }
        for (round, outcome) in dup_outcomes.into_iter().enumerate() {
            match outcome {
                Ok(()) => dup_wins[round] += 1,
                Err(error) => {
                    assert!(
                        matches!(
                            error,
                            StorageError::Driver {
                                capability: StorageCapability::Events,
                                ..
                            }
                        ),
                        "expected Events Driver error on duplicate event id, got {error:?}"
                    );
                    let pg = pg_error(&error).expect("tokio_postgres::Error source");
                    assert_eq!(pg.code(), Some(&SqlState::UNIQUE_VIOLATION));
                    dup_losses[round] += 1;
                }
            }
        }
    }
    for round in 0..dup_rounds {
        assert_eq!(dup_wins[round], 1);
        assert_eq!(dup_losses[round], TASKS - 1);
        expected_ids.insert(dup_ids[round].to_string());
    }

    let s = format!("\"{schema}\"");
    let expected_total = (TASKS * OPS_PER_TASK + dup_rounds) as i64;
    assert_eq!(
        count(&mut admin, &format!("SELECT count(*) FROM {s}.events")).await,
        expected_total
    );
    assert_eq!(
        count(
            &mut admin,
            &format!("SELECT count(*) FROM {s}.event_observations")
        )
        .await,
        expected_total
    );

    let tx = admin.read_transaction().await.expect("read events");
    let rows = tx
        .query_typed(&format!("SELECT id FROM {s}.events"), &[])
        .await
        .expect("select event ids");
    let stored_ids: BTreeSet<String> = rows.iter().map(|row| row.get::<_, String>(0)).collect();
    tx.commit().await.expect("commit event read");
    assert_eq!(stored_ids, expected_ids);

    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn concurrent_entity_updates_advance_version_once_without_lost_updates() {
    let Some(url) = live_url() else { return };
    let _gate = test_gate().await;
    let schema = fresh_schema("race_update");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open schema");

    let mut handles = Vec::with_capacity(TASKS);
    for idx in 0..TASKS {
        let stores = PostgresStores::new(
            PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
                .await
                .expect("open entity updater"),
        );
        take_test_claim(
            &stores,
            &format!("race-update-{idx}"),
            &format!("holder-{idx}"),
        )
        .await;
        handles.push(stores);
    }

    let entity_id = Uuid::new_v4();
    let initial = Entity::minimal(entity_id, "ns", "concept", "Counter", 1_000, 1_000)
        .with_properties(serde_json::json!({ "count": 0_i64 }));
    handles[0]
        .upsert_entity(initial)
        .await
        .expect("seed counter entity");

    let start_barrier = Arc::new(Barrier::new(TASKS));
    let mut tasks = Vec::with_capacity(TASKS);
    for (task_idx, stores) in handles.into_iter().enumerate() {
        let start_barrier = Arc::clone(&start_barrier);
        tasks.push(tokio::spawn(async move {
            let mut admitted_from = Vec::with_capacity(OPS_PER_TASK);
            let mut retries = 0usize;
            start_barrier.wait().await;
            for step in 0..OPS_PER_TASK {
                loop {
                    let current = stores
                        .get_entity(entity_id)
                        .await
                        .expect("read snapshot")
                        .expect("counter entity exists");
                    let current_count = current
                        .properties
                        .as_ref()
                        .and_then(|value| value.get("count"))
                        .and_then(serde_json::Value::as_i64)
                        .expect("integer count");
                    let mut next = current.clone();
                    next.updated_at = current.updated_at + 1;
                    next.properties = Some(serde_json::json!({
                        "count": current_count + 1,
                        "last_writer": task_idx,
                        "last_step": step
                    }));
                    if stores
                        .replace_entity_if_unchanged(next, current.updated_at, current.deleted_at)
                        .await
                        .expect("replace_entity_if_unchanged")
                    {
                        admitted_from.push(current.version);
                        break;
                    }
                    retries += 1;
                }
            }
            (admitted_from, retries)
        }));
    }

    let mut all_admitted = Vec::with_capacity(TASKS * OPS_PER_TASK);
    let mut total_retries = 0usize;
    for task in tasks {
        let (admitted, retries) = task.await.expect("join entity updater");
        assert_eq!(admitted.len(), OPS_PER_TASK);
        all_admitted.extend(admitted);
        total_retries += retries;
    }

    all_admitted.sort_unstable();
    let total_updates = (TASKS * OPS_PER_TASK) as i64;
    let expected_versions: Vec<i64> = (1..=total_updates).collect();
    assert_eq!(
        all_admitted, expected_versions,
        "every version step must be admitted exactly once"
    );
    assert!(
        total_retries > 0,
        "8 concurrent writers racing one row must trigger version-guard retries"
    );

    let reader = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
            .await
            .expect("open reader"),
    );
    let final_entity = reader
        .get_entity(entity_id)
        .await
        .expect("read final entity")
        .expect("entity remains live");
    assert_eq!(final_entity.version, 1 + total_updates);
    assert_eq!(
        final_entity
            .properties
            .as_ref()
            .and_then(|value| value.get("count"))
            .and_then(serde_json::Value::as_i64),
        Some(total_updates),
        "no concurrent update may be lost silently"
    );

    // The version trigger also refuses a direct update that repeats or skips a version.
    let s = format!("\"{schema}\"");
    for bad_version in [final_entity.version, final_entity.version + 2] {
        let tx = admin.write_transaction("bad_version").await.expect("tx");
        let outcome = tx
            .query_typed(
                &format!("UPDATE {s}.entities SET version = $1 WHERE id = $2"),
                &[
                    (&bad_version, Type::INT8),
                    (&entity_id.to_string(), Type::TEXT),
                ],
            )
            .await;
        assert!(
            outcome.is_err(),
            "version guard must refuse setting version to {bad_version}"
        );
        drop(tx);
    }

    drop(reader);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn two_schemas_hold_separate_rows_and_role_privileges_isolate_them() {
    let Some(url) = live_url() else { return };
    let _gate = test_gate().await;
    let schema_one = fresh_schema("iso_one");
    let schema_two = fresh_schema("iso_two");

    let mut admin_one = PostgresStore::open(&url, &schema_one, OpenMode::ReadWrite)
        .await
        .expect("open schema one");
    let mut admin_two = PostgresStore::open(&url, &schema_two, OpenMode::ReadWrite)
        .await
        .expect("open schema two");

    let stores_one = PostgresStores::new(
        PostgresStore::open(&url, &schema_one, OpenMode::ReadWrite)
            .await
            .expect("stores one"),
    );
    take_test_claim(&stores_one, "iso-one", "admin-holder").await;
    let stores_two = PostgresStores::new(
        PostgresStore::open(&url, &schema_two, OpenMode::ReadWrite)
            .await
            .expect("stores two"),
    );
    take_test_claim(&stores_two, "iso-two", "admin-holder").await;

    // Seed identical UUIDs and table names in both schemas with distinct contents.
    let shared_entity_id = Uuid::new_v4();
    let shared_note_id = Uuid::new_v4();
    let shared_edge_id = LinkId::from(Uuid::new_v4());
    let shared_event_id = Uuid::new_v4();

    stores_one
        .upsert_entity(Entity::minimal(
            shared_entity_id,
            "ns",
            "concept",
            "Alpha in schema one",
            100,
            100,
        ))
        .await
        .expect("seed entity one");
    stores_two
        .upsert_entity(Entity::minimal(
            shared_entity_id,
            "ns",
            "concept",
            "Beta in schema two",
            200,
            200,
        ))
        .await
        .expect("seed entity two");

    let mut note_one = Note::new("ns", "observation", "note in schema one");
    note_one.id = shared_note_id;
    let mut note_two = Note::new("ns", "observation", "note in schema two");
    note_two.id = shared_note_id;
    stores_one
        .upsert_note(note_one)
        .await
        .expect("seed note one");
    stores_two
        .upsert_note(note_two)
        .await
        .expect("seed note two");

    let ts = Utc.timestamp_micros(500).single().expect("ts");
    let edge_one = Edge {
        id: shared_edge_id,
        namespace: "ns".to_owned(),
        source_id: shared_entity_id,
        target_id: shared_note_id,
        relation: EdgeRelation::Supports,
        weight: 0.25,
        created_at: ts,
        updated_at: ts,
        deleted_at: None,
        metadata: Some(serde_json::json!({ "schema": "one" })),
        target_backend: None,
    };
    let mut edge_two = edge_one.clone();
    edge_two.weight = 0.75;
    edge_two.metadata = Some(serde_json::json!({ "schema": "two" }));
    stores_one
        .upsert_edge(edge_one)
        .await
        .expect("seed edge one");
    stores_two
        .upsert_edge(edge_two)
        .await
        .expect("seed edge two");

    let mut ev_one = Event::new(
        "ns",
        "create",
        EventKind::EntityCreated,
        SubstrateKind::Entity,
        "actor-one",
    );
    ev_one.id = shared_event_id;
    let mut ev_two = Event::new(
        "ns",
        "create",
        EventKind::EntityCreated,
        SubstrateKind::Entity,
        "actor-two",
    );
    ev_two.id = shared_event_id;
    stores_one
        .append_event(ev_one)
        .await
        .expect("seed event one");
    stores_two
        .append_event(ev_two)
        .await
        .expect("seed event two");

    // Verify both stores see different rows in identically named tables.
    assert_eq!(
        stores_one
            .get_entity(shared_entity_id)
            .await
            .expect("get one")
            .expect("entity one")
            .name,
        "Alpha in schema one"
    );
    assert_eq!(
        stores_two
            .get_entity(shared_entity_id)
            .await
            .expect("get two")
            .expect("entity two")
            .name,
        "Beta in schema two"
    );

    // Check whether the test role can create roles.
    let can_create_role = {
        let tx = admin_one.read_transaction().await.expect("check role");
        let rows = tx
            .query_typed(
                "SELECT rolsuper OR rolcreaterole FROM pg_catalog.pg_roles WHERE rolname = current_user",
                &[],
            )
            .await
            .expect("query pg_roles");
        let allowed: bool = rows[0].get(0);
        tx.commit().await.expect("commit role check");
        allowed
    };

    if !can_create_role {
        eprintln!(
            "skipping role isolation part of two_schemas_hold_separate_rows_and_role_privileges_isolate_them: \
             current Postgres role lacks CREATEROLE"
        );
        drop(stores_one);
        drop(stores_two);
        drop_schema(&mut admin_one).await;
        drop_schema(&mut admin_two).await;
        return;
    }

    let role_a = fresh_schema("role_a");
    let role_b = fresh_schema("role_b");
    let role_password = "khive_iso_role_pw";

    {
        let tx = admin_one
            .write_transaction("create_isolation_roles")
            .await
            .expect("role tx");
        tx.batch_execute(&format!(
            "CREATE ROLE \"{role_a}\" LOGIN PASSWORD '{role_password}';
             CREATE ROLE \"{role_b}\" LOGIN PASSWORD '{role_password}';
             REVOKE ALL ON SCHEMA \"{schema_one}\" FROM PUBLIC;
             REVOKE ALL ON SCHEMA \"{schema_two}\" FROM PUBLIC;
             GRANT USAGE ON SCHEMA \"{schema_one}\" TO \"{role_a}\";
             GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA \"{schema_one}\" TO \"{role_a}\";
             GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA \"{schema_one}\" TO \"{role_a}\";
             GRANT USAGE ON SCHEMA \"{schema_two}\" TO \"{role_b}\";
             GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA \"{schema_two}\" TO \"{role_b}\";
             GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA \"{schema_two}\" TO \"{role_b}\";"
        ))
        .await
        .expect("create roles and grants");
        tx.commit().await.expect("commit roles");
    }

    let role_a_url = url_for_role(&url, &role_a, role_password);
    let role_b_url = url_for_role(&url, &role_b, role_password);

    let role_check: Result<(), String> = async {
        // Role A reads and writes schema one via PostgresStores.
        let role_a_store = PostgresStore::open(&role_a_url, &schema_one, OpenMode::ReadWrite)
            .await
            .map_err(|error| format!("role A failed to open schema one: {error}"))?;
        let role_a_stores = PostgresStores::new(role_a_store);
        role_a_stores
            .take_writer_claim("iso-role-a", "role-a", "test-host", Duration::from_secs(60))
            .await
            .map_err(|error| format!("role A failed to take writer claim: {error}"))?;

        let seen_by_a = role_a_stores
            .get_entity(shared_entity_id)
            .await
            .map_err(|error| format!("role A failed to read schema one: {error}"))?
            .ok_or_else(|| "role A did not see seeded entity in schema one".to_owned())?;
        if seen_by_a.name != "Alpha in schema one" {
            return Err(format!(
                "role A read unexpected name from schema one: {}",
                seen_by_a.name
            ));
        }

        let created_by_a = Uuid::new_v4();
        role_a_stores
            .upsert_entity(Entity::minimal(
                created_by_a,
                "ns",
                "concept",
                "Written by role A",
                300,
                300,
            ))
            .await
            .map_err(|error| format!("role A failed to write schema one: {error}"))?;
        let read_back = role_a_stores
            .get_entity(created_by_a)
            .await
            .map_err(|error| format!("role A failed to read back write: {error}"))?
            .ok_or_else(|| "role A write missing in schema one".to_owned())?;
        if read_back.name != "Written by role A" {
            return Err(format!("unexpected read-back name: {}", read_back.name));
        }
        drop(role_a_stores);

        // Role A is refused on schema two with a permission error (both open modes and direct SQL).
        for mode in [OpenMode::ReadOnly, OpenMode::ReadWrite] {
            match PostgresStore::open(&role_a_url, &schema_two, mode).await {
                Err(error) if is_permission_denied(&error) => {}
                other => {
                    return Err(format!(
                        "expected permission error opening schema two as role A ({mode:?}), got {:?}",
                        other.map(|_| ())
                    ));
                }
            }
        }

        let mut role_a_raw = PostgresStore::open(&role_a_url, &schema_one, OpenMode::ReadWrite)
            .await
            .map_err(|error| format!("role A reopen schema one: {error}"))?;
        {
            let tx = role_a_raw
                .read_transaction()
                .await
                .map_err(|error| format!("role A read tx: {error}"))?;
            match tx
                .query_typed(&format!("SELECT count(*) FROM \"{schema_two}\".entities"), &[])
                .await
            {
                Err(error) if error.code() == Some(&SqlState::INSUFFICIENT_PRIVILEGE) => {}
                other => {
                    return Err(format!(
                        "expected 42501 reading schema two as role A, got {other:?}"
                    ));
                }
            }
            drop(tx);
        }
        {
            let tx = role_a_raw
                .write_transaction("cross_schema_write")
                .await
                .map_err(|error| format!("role A write tx: {error}"))?;
            let probe_id = Uuid::new_v4().to_string();
            match tx
                .query_typed(
                    &format!(
                        "INSERT INTO \"{schema_two}\".entities \
                           (id, namespace, kind, name, created_at, updated_at) \
                         VALUES ($1, 'ns', 'concept', 'Denied', 1, 1)"
                    ),
                    &[(&probe_id, Type::TEXT)],
                )
                .await
            {
                Err(error) if error.code() == Some(&SqlState::INSUFFICIENT_PRIVILEGE) => {}
                other => {
                    return Err(format!(
                        "expected 42501 writing schema two as role A, got {other:?}"
                    ));
                }
            }
            drop(tx);
        }
        drop(role_a_raw);

        // Role B reads schema two (seeing Beta, not Role A's row) and is refused on schema one.
        let role_b_stores = PostgresStores::new(
            PostgresStore::open(&role_b_url, &schema_two, OpenMode::ReadWrite)
                .await
                .map_err(|error| format!("role B failed to open schema two: {error}"))?,
        );
        let seen_by_b = role_b_stores
            .get_entity(shared_entity_id)
            .await
            .map_err(|error| format!("role B failed to read schema two: {error}"))?
            .ok_or_else(|| "role B did not see seeded entity in schema two".to_owned())?;
        if seen_by_b.name != "Beta in schema two" {
            return Err(format!(
                "role B read unexpected name from schema two: {}",
                seen_by_b.name
            ));
        }
        if role_b_stores
            .get_entity(created_by_a)
            .await
            .map_err(|error| format!("role B lookup: {error}"))?
            .is_some()
        {
            return Err("schema two must not hold rows written to schema one".to_owned());
        }
        drop(role_b_stores);

        match PostgresStore::open(&role_b_url, &schema_one, OpenMode::ReadOnly).await {
            Err(error) if is_permission_denied(&error) => {}
            other => {
                return Err(format!(
                    "expected permission error opening schema one as role B, got {:?}",
                    other.map(|_| ())
                ));
            }
        }

        // Confirm tables of the same name hold distinct row counts and contents across schemas.
        if count(
            &mut admin_one,
            &format!("SELECT count(*) FROM \"{schema_one}\".entities"),
        )
        .await
            != 2
        {
            return Err("schema one should hold 2 entities".to_owned());
        }
        if count(
            &mut admin_two,
            &format!("SELECT count(*) FROM \"{schema_two}\".entities"),
        )
        .await
            != 1
        {
            return Err("schema two should hold 1 entity".to_owned());
        }
        let check_scalar = |actual: String, expected: &str, label: &str| -> Result<(), String> {
            if actual == expected {
                Ok(())
            } else {
                Err(format!("{label}: expected {expected:?}, got {actual:?}"))
            }
        };
        {
            let tx1 = admin_one
                .read_transaction()
                .await
                .map_err(|error| error.to_string())?;
            let tx2 = admin_two
                .read_transaction()
                .await
                .map_err(|error| error.to_string())?;
            let n1: String = tx1
                .query_typed(
                    &format!("SELECT content FROM \"{schema_one}\".notes WHERE id = $1"),
                    &[(&shared_note_id.to_string(), Type::TEXT)],
                )
                .await
                .map_err(|error| error.to_string())?[0]
                .get(0);
            let n2: String = tx2
                .query_typed(
                    &format!("SELECT content FROM \"{schema_two}\".notes WHERE id = $1"),
                    &[(&shared_note_id.to_string(), Type::TEXT)],
                )
                .await
                .map_err(|error| error.to_string())?[0]
                .get(0);
            check_scalar(n1, "note in schema one", "schema_one.notes")?;
            check_scalar(n2, "note in schema two", "schema_two.notes")?;

            let e1: String = tx1
                .query_typed(
                    &format!("SELECT actor FROM \"{schema_one}\".events WHERE id = $1"),
                    &[(&shared_event_id.to_string(), Type::TEXT)],
                )
                .await
                .map_err(|error| error.to_string())?[0]
                .get(0);
            let e2: String = tx2
                .query_typed(
                    &format!("SELECT actor FROM \"{schema_two}\".events WHERE id = $1"),
                    &[(&shared_event_id.to_string(), Type::TEXT)],
                )
                .await
                .map_err(|error| error.to_string())?[0]
                .get(0);
            check_scalar(e1, "actor-one", "schema_one.events")?;
            check_scalar(e2, "actor-two", "schema_two.events")?;

            let w1: f64 = tx1
                .query_typed(
                    &format!("SELECT weight FROM \"{schema_one}\".graph_edges WHERE id = $1"),
                    &[(&Uuid::from(shared_edge_id).to_string(), Type::TEXT)],
                )
                .await
                .map_err(|error| error.to_string())?[0]
                .get(0);
            let w2: f64 = tx2
                .query_typed(
                    &format!("SELECT weight FROM \"{schema_two}\".graph_edges WHERE id = $1"),
                    &[(&Uuid::from(shared_edge_id).to_string(), Type::TEXT)],
                )
                .await
                .map_err(|error| error.to_string())?[0]
                .get(0);
            if (w1 - 0.25).abs() > f64::EPSILON || (w2 - 0.75).abs() > f64::EPSILON {
                return Err(format!("unexpected edge weights across schemas: {w1} vs {w2}"));
            }
            tx1.commit().await.map_err(|error| error.to_string())?;
            tx2.commit().await.map_err(|error| error.to_string())?;
        }
        Ok(())
    }
    .await;

    // Always clean up schemas first (removing schema ACL dependencies), then drop both roles.
    drop(stores_one);
    drop(stores_two);
    drop_schema(&mut admin_one).await;
    drop_schema(&mut admin_two).await;
    {
        let tx = admin_one
            .write_transaction("drop_isolation_roles")
            .await
            .expect("drop roles tx");
        tx.batch_execute(&format!(
            "DROP ROLE IF EXISTS \"{role_a}\"; DROP ROLE IF EXISTS \"{role_b}\";"
        ))
        .await
        .expect("drop isolation roles");
        tx.commit().await.expect("commit drop roles");
    }

    role_check.expect("role isolation assertions passed");
}
