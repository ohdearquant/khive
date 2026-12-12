//! Live cancellation tests verifying that dropping a future at any transaction await marks the
//! pooled connection for healing and never returns an unmarked connection with an open or
//! unresolved transaction.

use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{TimeZone, Utc};
use khive_storage::{
    Edge, EdgeRelation, Entity, EntityStore, Event, EventOutcome, EventStore, GraphStore, LinkId,
    Note, NoteStore, PackPostgresMigration, PostgresUrl, SqlAccess, SqlStatement, SqlValue,
    StorageCapability, StorageError, SubstrateKind,
};
use khive_types::EventKind;
use serde_json::json;
use tokio_postgres::types::Type;
use uuid::Uuid;

use crate::write_unit::rollback_unit;
use crate::{OpenMode, PoolStatus, PostgresStore, PostgresStores};

const TEST_PACK_MIGRATIONS: &[PackPostgresMigration] = &[PackPostgresMigration {
    version: 1,
    name: "cancel_probe_init",
    text: "CREATE TABLE {schema}.cancel_items (id TEXT PRIMARY KEY, label TEXT NOT NULL);",
}];

pub(crate) fn live_url() -> Option<PostgresUrl> {
    match std::env::var("KHIVE_TEST_POSTGRES_URL") {
        Ok(text) if !text.is_empty() => {
            Some(PostgresUrl::parse(&text).expect("KHIVE_TEST_POSTGRES_URL is a Postgres URL"))
        }
        _ => {
            assert!(
                std::env::var("KHIVE_TEST_POSTGRES_REQUIRED").as_deref() != Ok("1"),
                "KHIVE_TEST_POSTGRES_REQUIRED=1 is set and KHIVE_TEST_POSTGRES_URL is not"
            );
            None
        }
    }
}

fn fresh_schema(label: &str) -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.subsec_nanos())
        .unwrap_or(0);
    format!(
        "khive_test_{label}_{}_{nanos}_{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

async fn drop_schema(store: &mut PostgresStore) {
    let statement = format!("DROP SCHEMA IF EXISTS \"{}\" CASCADE", store.schema());
    let transaction = store
        .write_transaction("test_cleanup")
        .await
        .expect("cleanup");
    transaction
        .batch_execute(&statement)
        .await
        .expect("drop the schema");
    transaction.commit().await.expect("commit the drop");
}

async fn count_rows(store: &mut PostgresStore, query: &str) -> i64 {
    let transaction = store.read_transaction().await.expect("read count");
    let rows = transaction.query_typed(query, &[]).await.expect(query);
    let value: i64 = rows[0].get(0);
    transaction.commit().await.expect("commit count");
    value
}

async fn entity_exists_on_admin(admin: &mut PostgresStore, schema: &str, id: Uuid) -> bool {
    let id_text = id.to_string();
    let tx = admin.read_transaction().await.expect("admin read");
    let rows = tx
        .query_typed(
            &format!("SELECT 1 FROM \"{schema}\".entities WHERE id = $1"),
            &[(&id_text, Type::TEXT)],
        )
        .await
        .expect("query entity on admin");
    tx.commit().await.expect("commit admin read");
    !rows.is_empty()
}

fn sample_entity(name: &str) -> Entity {
    Entity {
        id: Uuid::new_v4(),
        namespace: "default".to_owned(),
        kind: "concept".to_owned(),
        entity_type: Some("cancel_test".to_owned()),
        name: name.to_owned(),
        description: Some("cancel safety test".to_owned()),
        properties: Some(json!({"source": "cancel_tests"})),
        tags: vec!["cancel".to_owned()],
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

fn sample_note() -> Note {
    Note {
        id: Uuid::new_v4(),
        namespace: "default".to_owned(),
        kind: "observation".to_owned(),
        status: "active".to_owned(),
        name: Some("cancel-note".to_owned()),
        content: "body".to_owned(),
        salience: Some(0.5),
        decay_factor: Some(0.95),
        expires_at: None,
        properties: None,
        created_at: 2_000,
        updated_at: 2_000,
        deleted_at: None,
        key: None,
        version: 1,
    }
}

fn sample_edge(source: Uuid, target: Uuid) -> Edge {
    let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
    Edge {
        id: LinkId::from(Uuid::new_v4()),
        namespace: "default".to_owned(),
        source_id: source,
        target_id: target,
        relation: EdgeRelation::Supports,
        weight: 1.0,
        created_at: now,
        updated_at: now,
        deleted_at: None,
        metadata: None,
        target_backend: None,
    }
}

fn sample_event(target: Uuid) -> Event {
    Event {
        id: Uuid::new_v4(),
        namespace: "default".to_owned(),
        verb: "create".to_owned(),
        substrate: SubstrateKind::Entity,
        actor: "tester".to_owned(),
        kind: EventKind::EntityCreated,
        outcome: EventOutcome::Success,
        payload: json!({"target_id": target.to_string()}),
        payload_schema_version: 1,
        profile_state_version: None,
        duration_us: 10,
        target_id: Some(target),
        session_id: None,
        aggregate_kind: None,
        aggregate_id: None,
        created_at: 3_000,
        op_index: None,
        ref_resolution: None,
    }
}

/// Poll `fut` exactly once so it suspends at its first network await, then drop it without
/// sleeping.
async fn poll_once_and_drop<F: Future>(fut: F) {
    let mut completed = false;
    {
        let mut fut = std::pin::pin!(fut);
        tokio::select! {
            biased;
            _ = &mut fut => {
                completed = true;
            }
            () = std::future::ready(()) => {}
        }
    }
    assert!(
        !completed,
        "future completed synchronously on first poll instead of suspending at the await"
    );
}

/// Poll `fut` until `flag` becomes `true` and `fut` suspends at the next await, then drop it
/// without letting it complete.
async fn poll_until_flag_and_drop<F: Future>(fut: F, flag: &AtomicBool) {
    let mut completed = false;
    {
        let mut fut = std::pin::pin!(fut);
        std::future::poll_fn(|cx| {
            if fut.as_mut().poll(cx).is_ready() {
                completed = true;
                return std::task::Poll::Ready(());
            }
            if flag.load(Ordering::Acquire) {
                return std::task::Poll::Ready(());
            }
            std::task::Poll::Pending
        })
        .await;
    }
    assert!(
        !completed,
        "future completed instead of suspending at the await after the flag was set"
    );
}

/// Check out the cap-1 connection (triggering healing), verify `pg_current_xact_id_if_assigned()`
/// is NULL outside any new transaction, and verify the connection returns clean.
async fn assert_healed_with_no_leftover_xid(stores: &PostgresStores) {
    let store = stores.store().await.expect("checkout healed connection");
    assert!(
        !store.has_abandoned_transaction(),
        "checkout must clear abandoned_transaction before handing out the connection"
    );
    let rows = store
        .client()
        .query_typed("SELECT pg_current_xact_id_if_assigned()::text", &[])
        .await
        .expect("check pg_current_xact_id_if_assigned");
    let xid: Option<String> = rows[0].get(0);
    assert!(
        xid.is_none(),
        "healed connection must have no leftover transaction, got xid={xid:?}"
    );
    drop(store);
    assert_eq!(stores.pool().idle_abandoned_count(), 0);
    assert_eq!(
        stores.pool_status(),
        PoolStatus {
            open: 1,
            idle: 1,
            cap: 1,
        }
    );
}

/// Assert that a fresh write succeeds on `stores` and is visible on an independent connection.
async fn assert_fresh_write_succeeds(
    stores: &PostgresStores,
    admin: &mut PostgresStore,
    schema: &str,
    label: &str,
) {
    let fresh = sample_entity(label);
    let fresh_id = fresh.id;
    stores
        .upsert_entity(fresh)
        .await
        .expect("fresh write must succeed on healed cap-1 handle");
    assert!(
        entity_exists_on_admin(admin, schema, fresh_id).await,
        "fresh write must be committed and visible on independent connection"
    );
}

#[tokio::test]
async fn write_unit_commit_dropped_after_one_poll_marks_connection_and_recovers() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("cancel_wu_commit");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    admin
        .apply_pack_migrations("cancel_probe", TEST_PACK_MIGRATIONS)
        .await
        .expect("apply pack migrations");

    let stores = PostgresStores::with_pool_cap(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
        1,
    );
    stores
        .take_writer_claim("cancel-wu-commit", "holder", Duration::from_secs(60))
        .await
        .expect("take claim");
    let probe = stores
        .register_owner_statements(
            "cancel_probe",
            TEST_PACK_MIGRATIONS,
            &[
                (
                    "insert_item",
                    "INSERT INTO {schema}.cancel_items (id, label) VALUES (?1, ?2)",
                ),
                (
                    "select_item",
                    "SELECT id FROM {schema}.cancel_items WHERE id = ?1",
                ),
            ],
        )
        .await
        .expect("register probe");
    let insert_item = probe.get("insert_item").expect("insert_item");
    let select_item = probe.get("select_item").expect("select_item");

    let unit_entity = sample_entity("dropped-commit-entity");
    let unit_entity_id = unit_entity.id;
    let unit = stores.write_unit().await.expect("open write unit");
    unit.upsert_entity(unit_entity)
        .await
        .expect("upsert entity in unit");
    unit.execute_owned(
        insert_item,
        &[
            SqlValue::Text("item-1".to_owned()),
            SqlValue::Text("dropped-commit".to_owned()),
        ],
    )
    .await
    .expect("insert owned item in unit");

    poll_once_and_drop(unit.commit()).await;

    assert_eq!(
        stores.pool().idle_abandoned_count(),
        1,
        "dropping PgWriteUnit::commit mid-await must return the connection marked abandoned"
    );

    assert_healed_with_no_leftover_xid(&stores).await;
    assert_fresh_write_succeeds(&stores, &mut admin, &schema, "after-dropped-commit").await;

    // The dropped unit's two rows must be either both committed (visible to admin and stores) or
    // both absent (invisible to admin and stores), never partially visible or stuck in a leaked tx.
    let entity_on_admin = entity_exists_on_admin(&mut admin, &schema, unit_entity_id).await;
    let entity_on_stores = stores
        .get_entity(unit_entity_id)
        .await
        .expect("read dropped entity on stores")
        .is_some();
    let item_on_admin = count_rows(
        &mut admin,
        &format!("SELECT count(*) FROM \"{schema}\".cancel_items WHERE id = 'item-1'"),
    )
    .await
        == 1;
    let item_on_stores = !stores
        .query_owned(select_item, &[SqlValue::Text("item-1".to_owned())])
        .await
        .expect("read dropped item on stores")
        .is_empty();
    assert_eq!(
        entity_on_admin, entity_on_stores,
        "entity visibility must match across independent connections"
    );
    assert_eq!(
        item_on_admin, item_on_stores,
        "owned item visibility must match across independent connections"
    );
    assert_eq!(
        entity_on_admin, item_on_admin,
        "dropped write unit rows must be atomically all-present or all-absent"
    );

    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn write_unit_rollback_unit_dropped_after_one_poll_marks_connection_and_recovers() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("cancel_wu_rb");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores = PostgresStores::with_pool_cap(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
        1,
    );
    stores
        .take_writer_claim("cancel-wu-rb", "holder", Duration::from_secs(60))
        .await
        .expect("take claim");

    let rolled_back = sample_entity("dropped-rollback-unit");
    let rolled_back_id = rolled_back.id;
    let mut unit = stores.write_unit().await.expect("open write unit");
    unit.upsert_entity(rolled_back)
        .await
        .expect("upsert in unit");

    poll_once_and_drop(rollback_unit(&mut unit)).await;
    drop(unit);

    assert_eq!(
        stores.pool().idle_abandoned_count(),
        1,
        "dropping rollback_unit mid-await must return the connection marked abandoned"
    );

    assert_healed_with_no_leftover_xid(&stores).await;
    assert_fresh_write_succeeds(&stores, &mut admin, &schema, "after-dropped-rollback-unit").await;

    assert!(
        !entity_exists_on_admin(&mut admin, &schema, rolled_back_id).await,
        "rolled-back entity must not persist on admin"
    );
    assert!(
        stores
            .get_entity(rolled_back_id)
            .await
            .expect("read rolled-back entity")
            .is_none(),
        "rolled-back entity must not be visible on stores"
    );

    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn roll_back_abandoned_transaction_dropped_after_one_poll_keeps_mark_and_recovers() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("cancel_rb_aband");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores = PostgresStores::with_pool_cap(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
        1,
    );
    stores
        .take_writer_claim("cancel-rb-aband", "holder", Duration::from_secs(60))
        .await
        .expect("take claim");

    let abandoned_id = Uuid::new_v4();
    {
        let store = stores.store().await.expect("checkout connection");
        let id_text = abandoned_id.to_string();
        store
            .client()
            .batch_execute("BEGIN")
            .await
            .expect("begin raw tx");
        store
            .client()
            .query_typed(
                &format!(
                    "INSERT INTO \"{schema}\".entities \
                     (id, namespace, kind, name, created_at, updated_at) \
                     VALUES ($1, 'default', 'concept', 'raw-abandoned', 1, 1)"
                ),
                &[(&id_text, Type::TEXT)],
            )
            .await
            .expect("insert in raw tx");
        store.mark_abandoned_transaction();

        poll_once_and_drop(store.roll_back_abandoned_transaction()).await;
        assert!(
            store.has_abandoned_transaction(),
            "dropping roll_back_abandoned_transaction mid-await must keep the abandoned mark set"
        );
    }

    assert_eq!(
        stores.pool().idle_abandoned_count(),
        1,
        "connection dropped mid roll_back_abandoned_transaction must stay marked in idle list"
    );

    assert_healed_with_no_leftover_xid(&stores).await;
    assert_fresh_write_succeeds(&stores, &mut admin, &schema, "after-dropped-rb-aband").await;
    assert!(
        !entity_exists_on_admin(&mut admin, &schema, abandoned_id).await,
        "abandoned raw insert must be rolled back"
    );

    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn guarded_write_tx_commit_and_rollback_dropped_after_one_poll_mark_and_recover() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("cancel_gtx_w");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores = PostgresStores::with_pool_cap(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
        1,
    );
    stores
        .take_writer_claim("cancel-gtx-w", "holder", Duration::from_secs(60))
        .await
        .expect("take claim");

    // 1. GuardedTransaction::commit dropped mid-await.
    let commit_id = Uuid::new_v4();
    {
        let mut store = stores
            .store_for_write("test_commit_cancel")
            .await
            .expect("checkout for commit test");
        let tx = store
            .begin_write_transaction("test_commit_cancel")
            .await
            .expect("begin guarded write tx");
        let id_text = commit_id.to_string();
        tx.query_typed(
            &format!(
                "INSERT INTO \"{schema}\".entities \
                 (id, namespace, kind, name, created_at, updated_at) \
                 VALUES ($1, 'default', 'concept', 'gtx-commit', 1, 1)"
            ),
            &[(&id_text, Type::TEXT)],
        )
        .await
        .expect("insert in guarded tx");
        poll_once_and_drop(tx.commit()).await;
    }
    assert_eq!(
        stores.pool().idle_abandoned_count(),
        1,
        "dropping GuardedTransaction::commit mid-await must keep the connection marked abandoned"
    );
    assert_healed_with_no_leftover_xid(&stores).await;
    assert_fresh_write_succeeds(&stores, &mut admin, &schema, "after-gtx-commit").await;
    assert_eq!(
        entity_exists_on_admin(&mut admin, &schema, commit_id).await,
        stores
            .get_entity(commit_id)
            .await
            .expect("read gtx-commit entity")
            .is_some(),
        "dropped GuardedTransaction::commit row must be consistently present or absent"
    );

    // 2. GuardedTransaction::rollback dropped mid-await.
    let rollback_id = Uuid::new_v4();
    {
        let mut store = stores
            .store_for_write("test_rollback_cancel")
            .await
            .expect("checkout for rollback test");
        let tx = store
            .begin_write_transaction("test_rollback_cancel")
            .await
            .expect("begin guarded write tx");
        let id_text = rollback_id.to_string();
        tx.query_typed(
            &format!(
                "INSERT INTO \"{schema}\".entities \
                 (id, namespace, kind, name, created_at, updated_at) \
                 VALUES ($1, 'default', 'concept', 'gtx-rollback', 1, 1)"
            ),
            &[(&id_text, Type::TEXT)],
        )
        .await
        .expect("insert in guarded tx");
        poll_once_and_drop(tx.rollback()).await;
    }
    assert_eq!(
        stores.pool().idle_abandoned_count(),
        1,
        "dropping GuardedTransaction::rollback mid-await must keep the connection marked abandoned"
    );
    assert_healed_with_no_leftover_xid(&stores).await;
    assert_fresh_write_succeeds(&stores, &mut admin, &schema, "after-gtx-rollback").await;
    assert!(
        !entity_exists_on_admin(&mut admin, &schema, rollback_id).await,
        "rolled-back guarded tx entity must be absent"
    );

    // 3. begin_write_transaction dropped during START TRANSACTION.
    {
        let mut store = stores
            .store_for_write("test_begin_cancel")
            .await
            .expect("checkout for begin test");
        poll_once_and_drop(store.begin_write_transaction("test_begin_cancel")).await;
    }
    assert_eq!(
        stores.pool().idle_abandoned_count(),
        1,
        "dropping begin_write_transaction mid-await must keep the connection marked abandoned"
    );
    assert_healed_with_no_leftover_xid(&stores).await;
    assert_fresh_write_succeeds(&stores, &mut admin, &schema, "after-gtx-begin").await;

    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn guarded_read_tx_commit_dropped_after_one_poll_marks_connection_and_recovers() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("cancel_gtx_r");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores = PostgresStores::with_pool_cap(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
        1,
    );
    stores
        .take_writer_claim("cancel-gtx-r", "holder", Duration::from_secs(60))
        .await
        .expect("take claim");

    {
        let mut store = stores.store().await.expect("checkout for read commit");
        let tx = store
            .begin_read_transaction()
            .await
            .expect("begin guarded read tx");
        let _ = tx.query_typed("SELECT 1", &[]).await.expect("read query");
        poll_once_and_drop(tx.commit()).await;
    }
    assert_eq!(
        stores.pool().idle_abandoned_count(),
        1,
        "dropping guarded read transaction commit mid-await must mark the connection abandoned"
    );
    assert_healed_with_no_leftover_xid(&stores).await;
    assert_fresh_write_succeeds(&stores, &mut admin, &schema, "after-read-commit").await;

    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn a_pooled_read_transaction_reads_one_repeatable_read_snapshot() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("read_snapshot");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
            .await
            .expect("open read-only stores"),
    );
    let count_sql = format!("SELECT count(*) FROM \"{schema}\".entities");

    {
        let mut store = stores.store().await.expect("checkout for read");
        let tx = store
            .begin_read_transaction()
            .await
            .expect("begin guarded read tx");
        let isolation: String = tx
            .query_typed("SHOW transaction_isolation", &[])
            .await
            .expect("show isolation")[0]
            .get(0);
        assert_eq!(isolation, "repeatable read");
        let read_only: String = tx
            .query_typed("SHOW transaction_read_only", &[])
            .await
            .expect("show read only")[0]
            .get(0);
        assert_eq!(read_only, "on");
        let before: i64 = tx.query_typed(&count_sql, &[]).await.expect("count before")[0].get(0);
        {
            let insert = admin
                .write_transaction("test_insert")
                .await
                .expect("admin write");
            insert
                .batch_execute(&format!(
                    "INSERT INTO \"{schema}\".entities \
                     (id, namespace, kind, name, created_at, updated_at) \
                     VALUES ('{}', 'local', 'concept', 'snapshot', 1, 1)",
                    Uuid::new_v4()
                ))
                .await
                .expect("insert");
            insert.commit().await.expect("commit the insert");
        }
        let after: i64 = tx.query_typed(&count_sql, &[]).await.expect("count after")[0].get(0);
        assert_eq!(
            (before, after),
            (0, 0),
            "a commit between two statements of one read is not seen by the second"
        );
        tx.commit().await.expect("commit the read");
    }
    assert_eq!(
        count_rows(&mut admin, &count_sql).await,
        1,
        "the next read sees the commit"
    );

    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn writer_claim_take_renew_release_dropped_after_one_poll_mark_and_recover() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("cancel_claim");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores = PostgresStores::with_pool_cap(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
        1,
    );

    // 1. take_writer_claim dropped mid-await.
    poll_once_and_drop(stores.take_writer_claim(
        "cancel-claim-proj",
        "holder",
        Duration::from_secs(60),
    ))
    .await;
    assert_eq!(
        stores.pool().idle_abandoned_count(),
        1,
        "dropping take_writer_claim mid-await must mark the connection abandoned"
    );
    assert_healed_with_no_leftover_xid(&stores).await;

    // Now actually take the claim.
    stores
        .take_writer_claim("cancel-claim-proj", "holder", Duration::from_secs(60))
        .await
        .expect("take claim after recovery");

    // 2. renew_writer_claim dropped mid-await.
    poll_once_and_drop(stores.renew_writer_claim()).await;
    assert_eq!(
        stores.pool().idle_abandoned_count(),
        1,
        "dropping renew_writer_claim mid-await must mark the connection abandoned"
    );
    assert_healed_with_no_leftover_xid(&stores).await;
    assert_fresh_write_succeeds(&stores, &mut admin, &schema, "after-dropped-renew").await;

    // 3. release_writer_claim dropped mid-await.
    poll_once_and_drop(stores.release_writer_claim()).await;
    assert_eq!(
        stores.pool().idle_abandoned_count(),
        1,
        "dropping release_writer_claim mid-await must mark the connection abandoned"
    );
    assert_healed_with_no_leftover_xid(&stores).await;

    // Re-take (or verify release/re-take) and write cleanly.
    stores
        .release_writer_claim()
        .await
        .expect("complete release after recovery");
    stores
        .take_writer_claim("cancel-claim-proj", "holder", Duration::from_secs(60))
        .await
        .expect("re-take claim after recovery");
    assert_fresh_write_succeeds(&stores, &mut admin, &schema, "after-dropped-release").await;

    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn pack_schema_verify_and_apply_dropped_after_one_poll_mark_and_recover() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("cancel_pack");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores = PostgresStores::with_pool_cap(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
        1,
    );
    stores
        .take_writer_claim("cancel-pack", "holder", Duration::from_secs(60))
        .await
        .expect("take claim");

    // 1. apply_pack_migrations on a pooled connection dropped mid-await.
    {
        let mut store = stores.store().await.expect("checkout for pack migrate");
        poll_once_and_drop(store.apply_pack_migrations("cancel_probe", TEST_PACK_MIGRATIONS)).await;
    }
    assert_eq!(
        stores.pool().idle_abandoned_count(),
        1,
        "dropping apply_pack_migrations mid-await must mark the connection abandoned"
    );
    assert_healed_with_no_leftover_xid(&stores).await;

    // Apply migrations cleanly via admin so verify_pack_migrations can run.
    admin
        .apply_pack_migrations("cancel_probe", TEST_PACK_MIGRATIONS)
        .await
        .expect("apply pack migrations cleanly");

    // 2. register_owner_statements (verify_pack_migrations on pooled connection) dropped mid-await.
    poll_once_and_drop(stores.register_owner_statements(
        "cancel_probe",
        TEST_PACK_MIGRATIONS,
        &[("read_items", "SELECT id FROM {schema}.cancel_items")],
    ))
    .await;
    assert_eq!(
        stores.pool().idle_abandoned_count(),
        1,
        "dropping register_owner_statements / verify_pack_migrations mid-await must mark abandoned"
    );
    assert_healed_with_no_leftover_xid(&stores).await;
    assert_fresh_write_succeeds(&stores, &mut admin, &schema, "after-pack-verify").await;

    let registered = stores
        .register_owner_statements(
            "cancel_probe",
            TEST_PACK_MIGRATIONS,
            &[("read_items", "SELECT id FROM {schema}.cancel_items")],
        )
        .await
        .expect("register after recovery");
    assert_eq!(registered.len(), 1);

    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn transfer_export_and_import_dropped_after_one_poll_mark_and_recover() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("cancel_transfer");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores = PostgresStores::with_pool_cap(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
        1,
    );
    stores
        .take_writer_claim("cancel-transfer", "holder", Duration::from_secs(60))
        .await
        .expect("take claim");

    // 1. export_ndjson dropped mid-await.
    poll_once_and_drop(stores.export_ndjson()).await;
    assert_eq!(
        stores.pool().idle_abandoned_count(),
        1,
        "dropping export_ndjson mid-await must mark the connection abandoned"
    );
    assert_healed_with_no_leftover_xid(&stores).await;

    // 2. import_ndjson dropped mid-await on empty schema.
    let imported_id = Uuid::new_v4();
    let sample_ndjson = format!(
        "{{\"kind\":\"entity\",\"id\":\"{imported_id}\",\"namespace\":\"default\",\
          \"entity_kind\":\"concept\",\"entity_type\":null,\"name\":\"Imported\",\
          \"description\":null,\"properties\":null,\"tags\":[],\"created_at\":1,\
          \"updated_at\":1,\"version\":1,\"deleted_at\":null,\"merged_into\":null,\
          \"merge_event_id\":null,\"content_ref\":null}}\n"
    );
    poll_once_and_drop(stores.import_ndjson(&sample_ndjson)).await;
    assert_eq!(
        stores.pool().idle_abandoned_count(),
        1,
        "dropping import_ndjson mid-await must mark the connection abandoned"
    );
    assert_healed_with_no_leftover_xid(&stores).await;
    assert_fresh_write_succeeds(&stores, &mut admin, &schema, "after-dropped-import").await;
    assert!(
        !entity_exists_on_admin(&mut admin, &schema, imported_id).await,
        "import cancelled before commit must not persist its entity"
    );

    let exported = stores
        .export_ndjson()
        .await
        .expect("export succeeds after recovery");
    assert!(
        exported.contains("after-dropped-import"),
        "export must contain the fresh entity written after recovery"
    );

    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn store_trait_writes_and_reads_dropped_after_one_poll_mark_and_recover() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("cancel_traits");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    admin
        .apply_pack_migrations("cancel_probe", TEST_PACK_MIGRATIONS)
        .await
        .expect("apply pack migrations");

    let stores = PostgresStores::with_pool_cap(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
        1,
    );
    stores
        .take_writer_claim("cancel-traits", "holder", Duration::from_secs(60))
        .await
        .expect("take claim");
    let probe = stores
        .register_owner_statements(
            "cancel_probe",
            TEST_PACK_MIGRATIONS,
            &[("read_items", "SELECT id FROM {schema}.cancel_items")],
        )
        .await
        .expect("register probe");
    let read_items = probe.get("read_items").expect("read_items");

    // EntityStore::upsert_entity
    poll_once_and_drop(stores.upsert_entity(sample_entity("dropped-upsert"))).await;
    assert_eq!(stores.pool().idle_abandoned_count(), 1);
    assert_healed_with_no_leftover_xid(&stores).await;

    // EntityStore::get_entity (reader)
    poll_once_and_drop(stores.get_entity(Uuid::new_v4())).await;
    assert_eq!(stores.pool().idle_abandoned_count(), 1);
    assert_healed_with_no_leftover_xid(&stores).await;

    // NoteStore::upsert_note
    poll_once_and_drop(stores.upsert_note(sample_note())).await;
    assert_eq!(stores.pool().idle_abandoned_count(), 1);
    assert_healed_with_no_leftover_xid(&stores).await;

    // GraphStore::upsert_edge
    let src = sample_entity("edge-src");
    let dst = sample_entity("edge-dst");
    let src_id = src.id;
    let dst_id = dst.id;
    stores.upsert_entity(src).await.expect("seed src");
    stores.upsert_entity(dst).await.expect("seed dst");
    poll_once_and_drop(stores.upsert_edge(sample_edge(src_id, dst_id))).await;
    assert_eq!(stores.pool().idle_abandoned_count(), 1);
    assert_healed_with_no_leftover_xid(&stores).await;

    // EventStore::append_event
    poll_once_and_drop(stores.append_event(sample_event(src_id))).await;
    assert_eq!(stores.pool().idle_abandoned_count(), 1);
    assert_healed_with_no_leftover_xid(&stores).await;

    // PostgresStores::query_owned (reader)
    poll_once_and_drop(stores.query_owned(read_items, &[])).await;
    assert_eq!(stores.pool().idle_abandoned_count(), 1);
    assert_healed_with_no_leftover_xid(&stores).await;

    assert_fresh_write_succeeds(&stores, &mut admin, &schema, "after-all-trait-cancels").await;

    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn sql_access_reader_query_dropped_after_one_poll_marks_connection_and_recovers() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("cancel_sql_rd");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    admin
        .apply_pack_migrations("cancel_probe", TEST_PACK_MIGRATIONS)
        .await
        .expect("apply pack migrations");

    let stores = PostgresStores::with_pool_cap(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
        1,
    );
    stores
        .take_writer_claim("cancel-sql-rd", "holder", Duration::from_secs(60))
        .await
        .expect("take claim");

    {
        let mut reader = stores.reader().await.expect("checkout sql reader");
        poll_once_and_drop(reader.query_row(SqlStatement::new(
            "SELECT id FROM {schema}.cancel_items",
            vec![],
        )))
        .await;
    }
    assert_eq!(
        stores.pool().idle_abandoned_count(),
        1,
        "dropping SqlReader::query_row mid-await must return the connection marked abandoned"
    );

    assert_healed_with_no_leftover_xid(&stores).await;
    assert_fresh_write_succeeds(&stores, &mut admin, &schema, "after-sql-reader-cancel").await;

    let mut reader = stores
        .reader()
        .await
        .expect("checkout sql reader after heal");
    let rows = reader
        .query_all(SqlStatement::new(
            "SELECT id FROM {schema}.cancel_items",
            vec![],
        ))
        .await
        .expect("query_all succeeds after recovery");
    assert!(rows.is_empty());
    drop(reader);

    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn sql_access_writer_execute_dropped_after_one_poll_marks_connection_and_recovers() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("cancel_sql_wr");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    admin
        .apply_pack_migrations("cancel_probe", TEST_PACK_MIGRATIONS)
        .await
        .expect("apply pack migrations");

    let stores = PostgresStores::with_pool_cap(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
        1,
    );
    stores
        .take_writer_claim("cancel-sql-wr", "holder", Duration::from_secs(60))
        .await
        .expect("take claim");

    {
        let mut writer = stores.writer().await.expect("checkout sql writer");
        poll_once_and_drop(writer.execute(SqlStatement::new(
            "INSERT INTO {schema}.cancel_items (id, label) VALUES (?1, ?2)",
            vec![
                SqlValue::Text("cancel-exec".to_owned()),
                SqlValue::Text("dropped".to_owned()),
            ],
        )))
        .await;
    }
    assert_eq!(
        stores.pool().idle_abandoned_count(),
        1,
        "dropping SqlWriter::execute mid-await must return the connection marked abandoned"
    );

    assert_healed_with_no_leftover_xid(&stores).await;
    assert_fresh_write_succeeds(&stores, &mut admin, &schema, "after-sql-writer-cancel").await;
    assert_eq!(
        count_rows(
            &mut admin,
            &format!("SELECT count(*) FROM \"{schema}\".cancel_items WHERE id = 'cancel-exec'"),
        )
        .await,
        0,
        "cancelled SqlWriter::execute insert must not persist"
    );

    let mut writer = stores
        .writer()
        .await
        .expect("checkout sql writer after heal");
    let affected = writer
        .execute(SqlStatement::new(
            "INSERT INTO {schema}.cancel_items (id, label) VALUES (?1, ?2)",
            vec![
                SqlValue::Text("after-exec-heal".to_owned()),
                SqlValue::Text("ok".to_owned()),
            ],
        ))
        .await
        .expect("execute succeeds after recovery");
    assert_eq!(affected, 1);
    drop(writer);
    assert_eq!(
        count_rows(
            &mut admin,
            &format!("SELECT count(*) FROM \"{schema}\".cancel_items WHERE id = 'after-exec-heal'"),
        )
        .await,
        1
    );

    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn sql_access_atomic_unit_commit_dropped_after_one_poll_marks_connection_and_recovers() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("cancel_sql_au_c");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    admin
        .apply_pack_migrations("cancel_probe", TEST_PACK_MIGRATIONS)
        .await
        .expect("apply pack migrations");

    let stores = PostgresStores::with_pool_cap(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
        1,
    );
    stores
        .take_writer_claim("cancel-sql-au-c", "holder", Duration::from_secs(60))
        .await
        .expect("take claim");

    let entered_commit = Arc::new(AtomicBool::new(false));
    let entered_commit_op = Arc::clone(&entered_commit);
    poll_until_flag_and_drop(
        stores.atomic_unit(Box::new(move |writer| {
            Box::pin(async move {
                writer
                    .execute(SqlStatement::new(
                        "INSERT INTO {schema}.cancel_items (id, label) VALUES (?1, ?2)",
                        vec![
                            SqlValue::Text("au-commit-1".to_owned()),
                            SqlValue::Text("first".to_owned()),
                        ],
                    ))
                    .await?;
                writer
                    .execute(SqlStatement::new(
                        "INSERT INTO {schema}.cancel_items (id, label) VALUES (?1, ?2)",
                        vec![
                            SqlValue::Text("au-commit-2".to_owned()),
                            SqlValue::Text("second".to_owned()),
                        ],
                    ))
                    .await?;
                entered_commit_op.store(true, Ordering::Release);
                Ok(Box::new(()) as Box<dyn std::any::Any + Send>)
            })
        })),
        &entered_commit,
    )
    .await;

    assert_eq!(
        stores.pool().idle_abandoned_count(),
        1,
        "dropping SqlAccess::atomic_unit mid-COMMIT must return the connection marked abandoned"
    );

    assert_healed_with_no_leftover_xid(&stores).await;
    assert_fresh_write_succeeds(&stores, &mut admin, &schema, "after-atomic-commit-cancel").await;

    // Both rows from the dropped commit must be atomically all-present or all-absent and agree
    // across independent connections.
    let first_on_admin = count_rows(
        &mut admin,
        &format!("SELECT count(*) FROM \"{schema}\".cancel_items WHERE id = 'au-commit-1'"),
    )
    .await
        == 1;
    let second_on_admin = count_rows(
        &mut admin,
        &format!("SELECT count(*) FROM \"{schema}\".cancel_items WHERE id = 'au-commit-2'"),
    )
    .await
        == 1;
    let mut reader = stores.reader().await.expect("reader after atomic commit");
    let count_on_stores = reader
        .query_scalar(SqlStatement::new(
            "SELECT count(*) FROM {schema}.cancel_items WHERE id IN (?1, ?2)",
            vec![
                SqlValue::Text("au-commit-1".to_owned()),
                SqlValue::Text("au-commit-2".to_owned()),
            ],
        ))
        .await
        .expect("count atomic commit rows on stores");
    drop(reader);
    assert_eq!(
        first_on_admin, second_on_admin,
        "atomic_unit rows must be atomically all-present or all-absent"
    );
    let expected_count = if first_on_admin { 2 } else { 0 };
    assert!(
        matches!(count_on_stores, Some(SqlValue::Integer(n)) if n == expected_count),
        "row visibility must match across independent connections, expected {expected_count}, got {count_on_stores:?}"
    );

    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn sql_access_atomic_unit_rollback_dropped_after_one_poll_marks_connection_and_recovers() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("cancel_sql_au_r");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    admin
        .apply_pack_migrations("cancel_probe", TEST_PACK_MIGRATIONS)
        .await
        .expect("apply pack migrations");

    let stores = PostgresStores::with_pool_cap(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
        1,
    );
    stores
        .take_writer_claim("cancel-sql-au-r", "holder", Duration::from_secs(60))
        .await
        .expect("take claim");

    let entered_rollback = Arc::new(AtomicBool::new(false));
    let entered_rollback_op = Arc::clone(&entered_rollback);
    poll_until_flag_and_drop(
        stores.atomic_unit(Box::new(move |writer| {
            Box::pin(async move {
                writer
                    .execute(SqlStatement::new(
                        "INSERT INTO {schema}.cancel_items (id, label) VALUES (?1, ?2)",
                        vec![
                            SqlValue::Text("au-rollback-1".to_owned()),
                            SqlValue::Text("aborted".to_owned()),
                        ],
                    ))
                    .await?;
                entered_rollback_op.store(true, Ordering::Release);
                Err(StorageError::InvalidInput {
                    capability: StorageCapability::Sql,
                    operation: "atomic_unit_abort".into(),
                    message: "aborting atomic unit to exercise rollback".to_owned(),
                })
            })
        })),
        &entered_rollback,
    )
    .await;

    assert_eq!(
        stores.pool().idle_abandoned_count(),
        1,
        "dropping SqlAccess::atomic_unit mid-ROLLBACK must return the connection marked abandoned"
    );

    assert_healed_with_no_leftover_xid(&stores).await;
    assert_fresh_write_succeeds(&stores, &mut admin, &schema, "after-atomic-rollback-cancel").await;

    assert_eq!(
        count_rows(
            &mut admin,
            &format!("SELECT count(*) FROM \"{schema}\".cancel_items WHERE id = 'au-rollback-1'"),
        )
        .await,
        0,
        "rolled-back atomic_unit row must not persist on admin"
    );
    let mut reader = stores.reader().await.expect("reader after atomic rollback");
    let count_on_stores = reader
        .query_scalar(SqlStatement::new(
            "SELECT count(*) FROM {schema}.cancel_items WHERE id = ?1",
            vec![SqlValue::Text("au-rollback-1".to_owned())],
        ))
        .await
        .expect("count atomic rollback rows on stores");
    drop(reader);
    assert!(
        matches!(count_on_stores, Some(SqlValue::Integer(0))),
        "rolled-back atomic_unit row must not be visible on stores, got {count_on_stores:?}"
    );

    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn attachment_insert_and_list_dropped_after_one_poll_mark_and_recover() {
    use khive_storage::{Attachment, AttachmentSubstrate, ContentRef};

    let Some(url) = live_url() else { return };
    let schema = fresh_schema("cancel_attach");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores = PostgresStores::with_pool_cap(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
        1,
    );
    stores
        .take_writer_claim("cancel-attach", "holder", Duration::from_secs(60))
        .await
        .expect("take claim");

    let attachment = Attachment {
        record_uuid: Uuid::new_v4(),
        substrate: AttachmentSubstrate::Entity,
        role: "content".to_owned(),
        content_ref: ContentRef::from_hex("ab".repeat(32)).expect("valid content_ref"),
        media_type: None,
        size_bytes: None,
        created_at: 1,
    };

    // 1. insert_attachment dropped mid-await: nothing persists, the connection is marked.
    poll_once_and_drop(stores.insert_attachment(attachment.clone())).await;
    assert_eq!(
        stores.pool().idle_abandoned_count(),
        1,
        "dropping insert_attachment mid-await must mark the connection abandoned"
    );
    assert_healed_with_no_leftover_xid(&stores).await;
    assert!(
        stores
            .list_all_attachments()
            .await
            .expect("list after dropped insert")
            .is_empty(),
        "an insert cancelled before commit must not persist its row"
    );

    // 2. list_all_attachments dropped mid-await.
    poll_once_and_drop(stores.list_all_attachments()).await;
    assert_eq!(
        stores.pool().idle_abandoned_count(),
        1,
        "dropping list_all_attachments mid-await must mark the connection abandoned"
    );
    assert_healed_with_no_leftover_xid(&stores).await;

    // 3. The same insert succeeds after recovery.
    stores
        .insert_attachment(attachment.clone())
        .await
        .expect("insert after recovery");
    assert_eq!(
        stores
            .list_all_attachments()
            .await
            .expect("list after recovery")
            .len(),
        1
    );

    drop(stores);
    drop_schema(&mut admin).await;
}
