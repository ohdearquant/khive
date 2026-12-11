//! Live integration tests for the `PostgresStores` connection pool against both direct Postgres
//! and a transaction-mode connection pooler.

#![cfg(feature = "postgres")]

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{count, drop_schema, fresh_schema, live_url, take_test_claim};
use khive_db_postgres::{OpenMode, PoolStatus, PostgresStore, PostgresStores, WRITER_CLAIM_TABLE};
use khive_storage::{
    Entity, EntityStore, PackPostgresMigration, PostgresUrl, SqlValue, StorageError,
};
use serde_json::json;
use tokio::sync::{Barrier, Notify};
use tokio_postgres::types::Type;
use uuid::Uuid;

const PROBE_MIGRATIONS: &[PackPostgresMigration] = &[PackPostgresMigration {
    version: 1,
    name: "probe_init",
    text: "CREATE TABLE {schema}.pool_probe (id TEXT PRIMARY KEY);",
}];

fn sample_entity(name: &str) -> Entity {
    Entity {
        id: Uuid::new_v4(),
        namespace: "default".to_owned(),
        kind: "concept".to_owned(),
        entity_type: Some("pool_test".to_owned()),
        name: name.to_owned(),
        description: Some("pool integration test entity".to_owned()),
        properties: Some(json!({"source": "pool_test"})),
        tags: vec!["pool".to_owned()],
        created_at: 1_000,
        updated_at: 1_000,
        version: 1,
        deleted_at: None,
        merged_into: None,
        merge_event_id: None,
        content_ref: None,
        aliases: Vec::new(),
    }
}

/// Return a human-readable reason when `url` points at a transaction-mode connection pooler rather
/// than a direct Postgres backend.
fn pooler_skip_reason(url: &PostgresUrl) -> Option<String> {
    if matches!(url.port(), 54329 | 6432 | 6543)
        || url.user().is_some_and(|user| user.contains('.'))
    {
        Some(format!(
            "transaction-mode pooler URL ({}:{}) multiplexes backend sessions so pg_terminate_backend(pid) does not target one client connection",
            url.host(),
            url.port()
        ))
    } else {
        None
    }
}

#[tokio::test]
async fn read_on_another_task_proceeds_while_write_unit_is_open_and_sees_row_after_commit() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("pool_rw_conc");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );
    take_test_claim(&stores, "pool-rw-conc", "holder").await;
    assert_eq!(
        stores.pool_status(),
        PoolStatus {
            open: 1,
            idle: 1,
            cap: 4,
        },
        "pool should open connections lazily starting from the first connection"
    );

    let unit_entity = sample_entity("inside-open-unit");
    let unit_entity_id = unit_entity.id;
    let unit = stores.write_unit().await.expect("open write unit");
    unit.upsert_entity(unit_entity)
        .await
        .expect("upsert inside write unit");

    assert_eq!(
        stores.pool_status(),
        PoolStatus {
            open: 1,
            idle: 0,
            cap: 4,
        }
    );

    // While the unit is open and uncommitted, a read on another task returns within 1 second on a
    // second pooled connection and does not see the unit's row.
    let reader_stores = stores.clone();
    let seen_before_commit = tokio::time::timeout(
        Duration::from_secs(1),
        tokio::spawn(async move { reader_stores.get_entity(unit_entity_id).await }),
    )
    .await
    .expect("read on another task must return within 1 second while write_unit is open")
    .expect("reader task did not panic")
    .expect("read succeeded");
    assert!(
        seen_before_commit.is_none(),
        "read on another connection must not see uncommitted write_unit row"
    );

    // Commit the unit; another task now sees the committed row.
    unit.commit().await.expect("commit write unit");

    let reader_after = stores.clone();
    let seen_after_commit = tokio::time::timeout(
        Duration::from_secs(1),
        tokio::spawn(async move { reader_after.get_entity(unit_entity_id).await }),
    )
    .await
    .expect("read after commit returned promptly")
    .expect("reader task did not panic")
    .expect("read after commit succeeded")
    .expect("committed write_unit row must now be visible");
    assert_eq!(seen_after_commit.name, "inside-open-unit");

    let status = stores.pool_status();
    assert!(status.open >= 2 && status.open <= 4, "{status:?}");
    assert_eq!(status.idle, status.open);

    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn exhausted_pool_refuses_after_wait_and_succeeds_after_return() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("pool_exhaust");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    admin
        .apply_pack_migrations("probe", PROBE_MIGRATIONS)
        .await
        .expect("apply probe migration");

    let stores = PostgresStores::with_pool_cap(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
        2,
    );
    take_test_claim(&stores, "pool-exhaust", "holder").await;
    let probe = stores
        .register_owner_statements(
            "probe",
            PROBE_MIGRATIONS,
            &[(
                "wait_lock",
                "SELECT (pg_advisory_xact_lock(?1) IS NULL) AS locked",
            )],
        )
        .await
        .expect("register probe");
    let wait_lock = probe.get("wait_lock").expect("wait_lock handle").clone();

    assert_eq!(
        stores.pool_status(),
        PoolStatus {
            open: 1,
            idle: 1,
            cap: 2,
        }
    );

    // Checkout 1: open write_unit().
    let unit_one = stores.write_unit().await.expect("first checkout");

    // Checkout 2: a read query parked on a transaction-scoped advisory lock held by `admin`.
    let lock_key = i64::from_le_bytes(Uuid::new_v4().as_bytes()[..8].try_into().unwrap());
    let lock_tx = admin
        .read_transaction()
        .await
        .expect("admin read tx for lock");
    lock_tx
        .query_typed(
            "SELECT pg_advisory_xact_lock($1)",
            &[(&lock_key, Type::INT8)],
        )
        .await
        .expect("admin takes advisory lock");

    let reader_stores = stores.clone();
    let reader_task = tokio::spawn(async move {
        reader_stores
            .query_owned(&wait_lock, &[SqlValue::from_opt_i64(Some(lock_key))])
            .await
    });

    // Wait until the second pooled connection is checked out and parked on the advisory lock.
    let wait_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if stores.pool_status()
            == (PoolStatus {
                open: 2,
                idle: 0,
                cap: 2,
            })
        {
            break;
        }
        assert!(
            Instant::now() < wait_deadline,
            "second checkout did not reach open=2 idle=0, status={:?}",
            stores.pool_status()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // With both checkouts held, a third call (a read, bypassing the write gate) with a 300ms wait
    // refuses with a named Pool error.
    let short_wait = stores.with_checkout_timeout(Duration::from_millis(300));
    let started = Instant::now();
    let err = short_wait
        .get_entity(Uuid::new_v4())
        .await
        .expect_err("third call must refuse when pool cap 2 is exhausted");
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(250),
        "checkout should wait close to 300ms before refusing, waited {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "checkout wait must be bounded, waited {elapsed:?}"
    );
    match err {
        StorageError::Pool { operation, message } => {
            assert_eq!(operation, "postgres_pool_checkout");
            assert!(message.contains("cap 2"), "missing cap in error: {message}");
            assert!(
                message.contains("300ms"),
                "missing wait duration in error: {message}"
            );
        }
        other => panic!("expected StorageError::Pool on exhaustion, got {other:?}"),
    }

    // Returning checkout 1 allows the third call to succeed immediately while checkout 2 is held.
    unit_one.commit().await.expect("return first checkout");
    assert_eq!(
        stores.pool_status(),
        PoolStatus {
            open: 2,
            idle: 1,
            cap: 2,
        }
    );
    assert!(short_wait
        .get_entity(Uuid::new_v4())
        .await
        .expect("call must succeed after one checkout is returned")
        .is_none());

    // Release the advisory lock so checkout 2 finishes and returns to the pool.
    lock_tx.commit().await.expect("release advisory lock");
    tokio::time::timeout(Duration::from_secs(5), reader_task)
        .await
        .expect("parked reader finished promptly")
        .expect("reader task did not panic")
        .expect("parked reader query succeeded");
    assert_eq!(
        stores.pool_status(),
        PoolStatus {
            open: 2,
            idle: 2,
            cap: 2,
        }
    );

    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn cap_one_runs_write_read_and_write_unit_in_sequence() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("pool_cap1");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    // Cap 0 clamps to minimum 1.
    let clamped = PostgresStores::with_pool_cap(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open clamped"),
        0,
    );
    assert_eq!(clamped.pool_status().cap, 1);
    drop(clamped);

    let stores = PostgresStores::with_pool_cap(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
        1,
    );
    take_test_claim(&stores, "pool-cap1", "holder").await;
    assert_eq!(
        stores.pool_status(),
        PoolStatus {
            open: 1,
            idle: 1,
            cap: 1,
        }
    );

    // 1. Write.
    let e1 = sample_entity("cap1-per-call");
    stores
        .upsert_entity(e1.clone())
        .await
        .expect("cap 1 per-call write");

    // 2. Read.
    let got_e1 = stores
        .get_entity(e1.id)
        .await
        .expect("cap 1 read")
        .expect("entity written");
    assert_eq!(got_e1.name, "cap1-per-call");

    // 3. Write unit.
    let e2 = sample_entity("cap1-unit");
    let unit = stores.write_unit().await.expect("cap 1 write unit");
    unit.upsert_entity(e2.clone())
        .await
        .expect("cap 1 upsert in unit");

    // With cap 1, a second call waits until the unit commits (or times out).
    let short_wait = stores.with_checkout_timeout(Duration::from_millis(150));
    let err = short_wait
        .get_entity(e1.id)
        .await
        .expect_err("cap 1 must serialize concurrent calls");
    assert!(matches!(err, StorageError::Pool { .. }), "{err:?}");

    unit.commit().await.expect("cap 1 commit");

    let got_e2 = stores
        .get_entity(e2.id)
        .await
        .expect("cap 1 read after unit")
        .expect("unit entity committed");
    assert_eq!(got_e2.name, "cap1-unit");
    assert_eq!(
        stores.pool_status(),
        PoolStatus {
            open: 1,
            idle: 1,
            cap: 1,
        }
    );

    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn writer_claim_renewal_keeps_claim_held_during_five_second_write_unit() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("pool_claim_renew");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores_a = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open A"),
    );
    let stores_b = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open B"),
    );

    let lease = Duration::from_secs(2);
    stores_a
        .take_writer_claim("proj-long-unit", "holder-a@host-a", lease)
        .await
        .expect("A takes 2s writer claim");
    let renewal_task = stores_a.spawn_writer_claim_renewal();

    let unit = stores_a.write_unit().await.expect("A opens write unit");
    let entity = sample_entity("committed-after-5s-unit");
    let entity_id = entity.id;
    unit.upsert_entity(entity)
        .await
        .expect("write inside long unit");

    // Hold the unit open for 3 seconds (past the 2s lease). Renewal checks out another pooled
    // connection and keeps the lease alive without waiting behind the open unit.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(
        stores_a.writer_claim_status().is_held(),
        "claim must stay Held past the 2s lease while write_unit is open"
    );
    let mid_err = tokio::time::timeout(
        Duration::from_secs(1),
        stores_b.take_writer_claim("proj-long-unit", "holder-b@host-b", lease),
    )
    .await
    .expect("contender refusal must not block while claim is live")
    .expect_err("second holder must be refused while unit is open past 2s lease");
    match mid_err {
        StorageError::Conflict { message, .. } => {
            assert!(message.contains("holder-a@host-a"), "{message}");
        }
        other => panic!("expected Conflict mid-unit, got {other:?}"),
    }

    // Hold the unit open for the remaining 2 seconds (5 seconds total).
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(
        stores_a.writer_claim_status().is_held(),
        "claim must stay Held for the full 5s write_unit"
    );

    unit.commit()
        .await
        .expect("long write_unit must commit cleanly");
    assert!(
        stores_a.writer_claim_status().is_held(),
        "claim must remain Held after long write_unit commits"
    );

    // Second holder is still refused after the unit commits.
    let post_err = stores_b
        .take_writer_claim("proj-long-unit", "holder-b@host-b", lease)
        .await
        .expect_err("second holder must still be refused after commit");
    match post_err {
        StorageError::Conflict { message, .. } => {
            assert!(message.contains("holder-a@host-a"), "{message}");
        }
        other => panic!("expected Conflict post-commit, got {other:?}"),
    }

    let persisted = stores_b
        .get_entity(entity_id)
        .await
        .expect("read committed entity")
        .expect("committed entity must exist");
    assert_eq!(persisted.name, "committed-after-5s-unit");

    drop(stores_a);
    tokio::time::timeout(Duration::from_secs(3), renewal_task)
        .await
        .expect("renewal task exits once handle drops")
        .expect("renewal task did not panic");

    drop(stores_b);
    drop_schema(&mut admin).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn write_unit_dropped_without_runtime_heals_connection_while_other_connections_work() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("pool_drop_nort");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores = PostgresStores::with_pool_cap(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
        2,
    );
    take_test_claim(&stores, "pool-drop-nort", "holder").await;

    let seeded = sample_entity("seeded-before-abandoned-unit");
    let seeded_id = seeded.id;
    stores.upsert_entity(seeded).await.expect("seed entity");

    let abandoned = sample_entity("abandoned-no-rt");
    let abandoned_id = abandoned.id;
    let unit = stores.write_unit().await.expect("open unit");
    unit.upsert_entity(abandoned)
        .await
        .expect("upsert in abandoned unit");

    // While the unit holds connection 1 and the write gate, other connections in the pool remain
    // usable for reads.
    let other_handle = stores.clone();
    let seen_meanwhile = tokio::time::timeout(
        Duration::from_secs(1),
        tokio::spawn(async move { other_handle.get_entity(seeded_id).await }),
    )
    .await
    .expect("concurrent read on other pooled connection returned within 1s")
    .expect("task did not panic")
    .expect("concurrent read succeeded");
    assert!(seen_meanwhile.is_some());
    assert_eq!(stores.pool_status().open, 2);

    // Drop the open write unit on a plain OS thread with no tokio runtime so it returns its
    // connection to the pool marked `abandoned_transaction` and releases the write gate.
    std::thread::scope(|scope| {
        scope.spawn(move || {
            assert!(tokio::runtime::Handle::try_current().is_err());
            drop(unit);
        });
    });

    // The pool pops the most recently returned connection (LIFO), heals it via ROLLBACK before
    // handing it out, and commits only the new unit's row.
    let after_heal = sample_entity("committed-after-heal");
    let after_heal_id = after_heal.id;
    let next_unit = stores
        .write_unit()
        .await
        .expect("checkout healed connection");
    next_unit
        .upsert_entity(after_heal)
        .await
        .expect("upsert on healed connection");
    next_unit.commit().await.expect("commit after heal");

    assert!(
        stores
            .get_entity(abandoned_id)
            .await
            .expect("check abandoned row")
            .is_none(),
        "dropped write unit row must be rolled back and absent"
    );
    assert!(stores
        .get_entity(seeded_id)
        .await
        .expect("check seeded row")
        .is_some());
    assert!(stores
        .get_entity(after_heal_id)
        .await
        .expect("check after_heal row")
        .is_some());
    assert_eq!(
        count(
            &mut admin,
            &format!("SELECT count(*) FROM \"{schema}\".entities")
        )
        .await,
        2
    );

    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn killed_connection_is_discarded_and_next_call_succeeds_on_fresh_connection() {
    let Some(url) = live_url() else { return };
    if let Some(reason) = pooler_skip_reason(&url) {
        eprintln!(
            "SKIPPED killed_connection_is_discarded_and_next_call_succeeds_on_fresh_connection: {reason}"
        );
        return;
    }

    let schema = fresh_schema("pool_kill");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    admin
        .apply_pack_migrations("probe", PROBE_MIGRATIONS)
        .await
        .expect("apply probe migration");

    // Cap 1 guarantees that the pooled handle holds the exact single backend we terminate.
    let stores = PostgresStores::with_pool_cap(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
        1,
    );
    take_test_claim(&stores, "pool-kill", "holder").await;
    let probe = stores
        .register_owner_statements(
            "probe",
            PROBE_MIGRATIONS,
            &[("backend_pid", "SELECT pg_backend_pid()::BIGINT AS pid")],
        )
        .await
        .expect("register probe");
    let backend_pid = probe.get("backend_pid").expect("backend_pid handle");

    let pid_before = stores
        .query_owned(backend_pid, &[])
        .await
        .expect("read initial backend pid")[0]
        .i64("pid")
        .expect("pid column");
    let pid_i32 = i32::try_from(pid_before).expect("pid fits i32");

    // Terminate that backend from the second handle.
    {
        let tx = admin
            .write_transaction("terminate_pooled_backend")
            .await
            .expect("admin tx");
        let rows = tx
            .query_typed("SELECT pg_terminate_backend($1)", &[(&pid_i32, Type::INT4)])
            .await
            .expect("pg_terminate_backend");
        let terminated: bool = rows[0].get(0);
        assert!(
            terminated,
            "pg_terminate_backend should terminate pid {pid_before}"
        );
        tx.commit().await.expect("commit terminate");
    }

    // Wait until Postgres reports the backend gone and the client's connection task observes EOF.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let tx = admin
            .read_transaction()
            .await
            .expect("poll pg_stat_activity");
        let rows = tx
            .query_typed(
                "SELECT count(*) FROM pg_stat_activity WHERE pid = $1",
                &[(&pid_i32, Type::INT4)],
            )
            .await
            .expect("check pg_stat_activity");
        let remaining: i64 = rows[0].get(0);
        tx.commit().await.expect("commit poll");
        if remaining == 0 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "terminated backend {pid_before} stayed in pg_stat_activity"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(50)).await;

    // The very next call must discard the dead connection and succeed on a fresh one.
    let pid_after = stores
        .query_owned(backend_pid, &[])
        .await
        .expect("next call after termination must succeed on a fresh connection")[0]
        .i64("pid")
        .expect("pid column");
    assert_ne!(
        pid_after, pid_before,
        "fresh connection must have a new backend pid"
    );

    let fresh_entity = sample_entity("written-after-kill");
    stores
        .upsert_entity(fresh_entity.clone())
        .await
        .expect("write succeeds on fresh connection");
    assert!(stores
        .get_entity(fresh_entity.id)
        .await
        .expect("read succeeds on fresh connection")
        .is_some());
    assert_eq!(
        stores.pool_status(),
        PoolStatus {
            open: 1,
            idle: 1,
            cap: 1,
        }
    );

    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn sixteen_concurrent_tasks_mixed_reads_and_writes_respect_cap_four_and_exact_row_count() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("pool_16_tasks");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores = PostgresStores::with_pool_cap(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
        4,
    );
    take_test_claim(&stores, "pool-16-tasks", "holder").await;

    const TASKS: usize = 16;
    const ROUNDS: usize = 4;
    let barrier = Arc::new(Barrier::new(TASKS));
    let max_open = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::with_capacity(TASKS);

    for task_idx in 0..TASKS {
        let stores = stores.clone();
        let barrier = Arc::clone(&barrier);
        let max_open = Arc::clone(&max_open);
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            for round in 0..ROUNDS {
                let entity = sample_entity(&format!("t{task_idx}-r{round}"));
                let id = entity.id;
                stores.upsert_entity(entity).await.expect("upsert entity");

                let status = stores.pool_status();
                assert!(
                    status.open <= 4,
                    "pool must never exceed cap 4, saw {status:?}"
                );
                assert!(
                    status.idle <= status.open,
                    "idle must never exceed open, saw {status:?}"
                );
                assert_eq!(status.cap, 4);
                max_open.fetch_max(status.open, Ordering::Relaxed);

                let fetched = stores
                    .get_entity(id)
                    .await
                    .expect("read own entity")
                    .expect("entity must exist");
                assert_eq!(fetched.id, id);

                let status = stores.pool_status();
                assert!(
                    status.open <= 4,
                    "pool must never exceed cap 4, saw {status:?}"
                );
                max_open.fetch_max(status.open, Ordering::Relaxed);
            }
        }));
    }

    for handle in handles {
        handle.await.expect("worker task finished without panic");
    }

    let peak_open = max_open.load(Ordering::Relaxed);
    assert!(peak_open <= 4, "peak open exceeded cap 4: {peak_open}");
    let final_status = stores.pool_status();
    assert!(final_status.open <= 4, "{final_status:?}");
    assert_eq!(final_status.idle, final_status.open, "{final_status:?}");

    let total_rows = count(
        &mut admin,
        &format!("SELECT count(*) FROM \"{schema}\".entities"),
    )
    .await;
    assert_eq!(
        total_rows,
        i64::try_from(TASKS * ROUNDS).expect("fits i64"),
        "exact row count must match 16 tasks * 4 rounds"
    );

    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn read_only_store_pools_concurrent_reads_and_refuses_writes() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("pool_ro");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let writer = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open writer"),
    );
    take_test_claim(&writer, "pool-ro", "holder").await;
    let mut seeded_ids = Vec::new();
    for i in 0..4 {
        let entity = sample_entity(&format!("ro-seed-{i}"));
        seeded_ids.push(entity.id);
        writer.upsert_entity(entity).await.expect("seed entity");
    }
    drop(writer);

    let ro_stores = PostgresStores::with_pool_cap(
        PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
            .await
            .expect("open read-only store"),
        3,
    );
    assert_eq!(
        ro_stores.pool_status(),
        PoolStatus {
            open: 1,
            idle: 1,
            cap: 3,
        }
    );

    let barrier = Arc::new(Barrier::new(12));
    let mut tasks = Vec::new();
    for idx in 0..12 {
        let ro = ro_stores.clone();
        let barrier = Arc::clone(&barrier);
        let target_id = seeded_ids[idx % seeded_ids.len()];
        tasks.push(tokio::spawn(async move {
            barrier.wait().await;
            let got = ro
                .get_entity(target_id)
                .await
                .expect("read-only pooled read")
                .expect("seeded entity present");
            assert_eq!(got.id, target_id);
            let status = ro.pool_status();
            assert!(
                status.open <= 3,
                "read-only pool exceeded cap 3: {status:?}"
            );
        }));
    }
    for task in tasks {
        task.await.expect("read-only task succeeded");
    }

    let write_err = ro_stores
        .upsert_entity(sample_entity("blocked-on-ro"))
        .await
        .expect_err("read-only pool must refuse per-call write");
    assert!(matches!(write_err, StorageError::Unsupported { .. }));

    let unit_err = ro_stores
        .write_unit()
        .await
        .expect_err("read-only pool must refuse write_unit");
    assert!(matches!(unit_err, StorageError::Unsupported { .. }));

    let status = ro_stores.pool_status();
    assert!(status.open <= 3, "{status:?}");
    assert_eq!(status.idle, status.open, "{status:?}");

    drop(ro_stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn per_call_write_waits_for_open_write_unit_and_lands_after_commit() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("pool_gate_wait");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );
    take_test_claim(&stores, "pool-gate-wait", "holder").await;

    let unit_entity = sample_entity("from-open-unit");
    let unit_entity_id = unit_entity.id;
    let unit = stores.write_unit().await.expect("open unit");
    unit.upsert_entity(unit_entity)
        .await
        .expect("upsert inside unit");

    let started = Arc::new(Notify::new());
    let finished = Arc::new(Notify::new());
    let queued_entity = sample_entity("queued-per-call-write");
    let queued_id = queued_entity.id;

    let writer_stores = stores.clone();
    let started_clone = Arc::clone(&started);
    let finished_clone = Arc::clone(&finished);
    let writer_task = tokio::spawn(async move {
        started_clone.notify_one();
        writer_stores.upsert_entity(queued_entity).await?;
        finished_clone.notify_one();
        Ok::<(), StorageError>(())
    });

    started.notified().await;
    // The per-call write must stay queued behind the open unit's write gate.
    assert!(
        tokio::time::timeout(Duration::from_millis(150), finished.notified())
            .await
            .is_err(),
        "per-call write must wait while write_unit holds the write gate"
    );
    // Reads bypass the write gate and return promptly while the writer is queued.
    assert!(
        tokio::time::timeout(Duration::from_secs(1), stores.get_entity(queued_id))
            .await
            .expect("read must not wait behind write gate")
            .expect("read succeeded")
            .is_none()
    );

    unit.commit().await.expect("commit open unit");

    tokio::time::timeout(Duration::from_secs(5), writer_task)
        .await
        .expect("queued per-call write must finish promptly after unit commits")
        .expect("writer task did not panic")
        .expect("queued per-call write succeeded");

    assert!(stores
        .get_entity(unit_entity_id)
        .await
        .expect("read unit entity")
        .is_some());
    assert!(stores
        .get_entity(queued_id)
        .await
        .expect("read queued per-call entity")
        .is_some());

    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn two_concurrent_per_call_writes_from_two_tasks_both_succeed() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("pool_two_writes");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );
    take_test_claim(&stores, "pool-two-writes", "holder").await;

    let barrier = Arc::new(Barrier::new(2));
    let entity_a = sample_entity("per-call-a");
    let entity_b = sample_entity("per-call-b");
    let id_a = entity_a.id;
    let id_b = entity_b.id;

    let stores_a = stores.clone();
    let barrier_a = Arc::clone(&barrier);
    let task_a = tokio::spawn(async move {
        barrier_a.wait().await;
        stores_a.upsert_entity(entity_a).await
    });

    let stores_b = stores.clone();
    let barrier_b = Arc::clone(&barrier);
    let task_b = tokio::spawn(async move {
        barrier_b.wait().await;
        stores_b.upsert_entity(entity_b).await
    });

    task_a
        .await
        .expect("task A did not panic")
        .expect("per-call write A succeeded");
    task_b
        .await
        .expect("task B did not panic")
        .expect("per-call write B succeeded");

    assert!(stores
        .get_entity(id_a)
        .await
        .expect("read entity A")
        .is_some());
    assert!(stores
        .get_entity(id_b)
        .await
        .expect("read entity B")
        .is_some());

    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn write_gate_wait_times_out_with_named_error_and_handle_recovers_after_unit_finishes() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("pool_gate_to");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );
    take_test_claim(&stores, "pool-gate-to", "holder").await;
    let short_wait = stores.with_checkout_timeout(Duration::from_millis(250));

    let unit = stores.write_unit().await.expect("open unit");
    let unit_entity = sample_entity("unit-holder");
    let unit_entity_id = unit_entity.id;
    unit.upsert_entity(unit_entity)
        .await
        .expect("upsert in held unit");

    // Pool cap is 4 (plenty of idle capacity), so refusal must come from the write gate, not pool
    // exhaustion, and no statement may run.
    let refused_entity = sample_entity("refused-on-gate-timeout");
    let refused_id = refused_entity.id;
    let started = Instant::now();
    let err = short_wait
        .upsert_entity(refused_entity)
        .await
        .expect_err("per-call write must time out on write gate while unit is held");
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(200),
        "gate wait should respect 250ms timeout, waited {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "gate wait must be bounded, waited {elapsed:?}"
    );
    match err {
        StorageError::Pool { operation, message } => {
            assert_eq!(operation, "postgres_write_gate");
            assert!(
                message.contains("write gate"),
                "missing write gate wording: {message}"
            );
            assert!(message.contains("250ms"), "missing timeout: {message}");
        }
        other => panic!("expected StorageError::Pool for write gate timeout, got {other:?}"),
    }

    // A second write_unit() on the short-wait handle also times out on the write gate.
    let unit_err = short_wait
        .write_unit()
        .await
        .expect_err("second write_unit must time out on write gate");
    match unit_err {
        StorageError::Pool { operation, .. } => assert_eq!(operation, "postgres_write_gate"),
        other => panic!("expected write gate Pool error, got {other:?}"),
    }

    unit.commit().await.expect("commit held unit");

    // Refused write must not have sent any statement; handle works cleanly again after commit.
    assert!(stores
        .get_entity(refused_id)
        .await
        .expect("check refused entity")
        .is_none());
    assert!(stores
        .get_entity(unit_entity_id)
        .await
        .expect("check unit entity")
        .is_some());

    let recovered = sample_entity("after-gate-released");
    let recovered_id = recovered.id;
    short_wait
        .upsert_entity(recovered)
        .await
        .expect("per-call write succeeds once write gate is released");
    assert!(stores
        .get_entity(recovered_id)
        .await
        .expect("read recovered entity")
        .is_some());

    let next_unit = short_wait
        .write_unit()
        .await
        .expect("write_unit succeeds once write gate is released");
    next_unit.commit().await.expect("commit recovered unit");

    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn renewal_advances_expires_at_while_write_unit_is_open_past_one_third_of_lease() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("pool_renew_adv");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );

    let lease = Duration::from_secs(3);
    stores
        .take_writer_claim("proj-renew-adv", "holder-a@host-a", lease)
        .await
        .expect("take 3s writer claim");
    let renewal_task = stores.spawn_writer_claim_renewal();

    let unit = stores.write_unit().await.expect("open write unit");
    let entity = sample_entity("written-during-renewal");
    let entity_id = entity.id;
    unit.upsert_entity(entity).await.expect("write inside unit");

    async fn read_expires_epoch(admin: &mut PostgresStore, schema: &str, project: &str) -> f64 {
        let tx = admin.read_transaction().await.expect("read expires_at");
        let rows = tx
            .query_typed(
                &format!(
                    "SELECT EXTRACT(EPOCH FROM expires_at)::DOUBLE PRECISION \
                     FROM \"{schema}\".{WRITER_CLAIM_TABLE} \
                     WHERE project = $1"
                ),
                &[(&project, Type::TEXT)],
            )
            .await
            .expect("query expires_at");
        let epoch: f64 = rows[0].get(0);
        tx.commit().await.expect("commit expires_at read");
        epoch
    }

    let expires_before = read_expires_epoch(&mut admin, &schema, "proj-renew-adv").await;

    // Hold the unit open for longer than lease / 3 (1s) so at least one renewal tick runs while
    // the unit still holds the write gate and its connection.
    tokio::time::sleep(Duration::from_millis(1_600)).await;

    let expires_while_open = read_expires_epoch(&mut admin, &schema, "proj-renew-adv").await;
    assert!(
        expires_while_open > expires_before,
        "renewal must advance expires_at while write_unit is open (before={expires_before}, after={expires_while_open})"
    );
    assert!(
        stores.writer_claim_status().is_held(),
        "claim must remain Held while unit is open"
    );

    unit.commit().await.expect("commit unit after renewal");
    assert!(stores
        .get_entity(entity_id)
        .await
        .expect("read committed entity")
        .is_some());

    drop(stores);
    tokio::time::timeout(Duration::from_secs(3), renewal_task)
        .await
        .expect("renewal task stops once handle drops")
        .expect("renewal task did not panic");

    drop_schema(&mut admin).await;
}
