//! The store against a live Postgres. These tests read the database URL from
//! `KHIVE_TEST_POSTGRES_URL`; without it they return at once, unless
//! `KHIVE_TEST_POSTGRES_REQUIRED=1` is set, which makes a missing URL fail every test so a
//! skipped run cannot pass. Each test works in a schema of its own and drops it at the end. The
//! role needs to create a schema and nothing more.

#![cfg(feature = "postgres")]

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use khive_db_postgres::{OpenMode, PostgresStore, PostgresStores, LEDGER_TABLE, MIGRATIONS};
use khive_storage::{EntityAliasOrigin, EntityFilter, EntityStore, PostgresUrl, StorageError};
use uuid::Uuid;

fn live_url() -> Option<PostgresUrl> {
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

/// A schema name no other test or run uses.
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
    let statement = format!("DROP SCHEMA \"{}\" CASCADE", store.schema());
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

async fn count(store: &mut PostgresStore, query: &str) -> i64 {
    let transaction = store.read_transaction().await.expect("read");
    let rows = transaction.query_typed(query, &[]).await.expect(query);
    let value: i64 = rows[0].get(0);
    transaction.commit().await.expect("commit the read");
    value
}

#[tokio::test]
async fn a_migration_applies_once_and_the_ledger_records_it() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("once");
    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("first open");
    let again = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("second open");
    drop(again);
    let held = store.applied_migrations().await.expect("ledger");
    let expected: Vec<(i64, String)> = MIGRATIONS
        .iter()
        .map(|migration| (migration.version, migration.checksum()))
        .collect();
    assert_eq!(held, expected);
    let tables = count(
        &mut store,
        &format!(
            "SELECT count(*) FROM information_schema.tables WHERE table_schema = '{schema}' \
             AND table_name IN ('entities', 'entities_seq', 'entity_keys', 'entity_aliases', \
             'graph_edges', 'graph_edges_seq', 'notes', 'notes_seq', 'events', \
             'event_observations', '{LEDGER_TABLE}')"
        ),
    )
    .await;
    assert_eq!(tables, 11);
    drop_schema(&mut store).await;
}

#[tokio::test]
async fn two_runners_on_a_fresh_schema_both_open_and_apply_each_migration_once() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("race");
    let (first, second) = tokio::join!(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite),
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
    );
    let mut first = first.expect("first runner");
    second.expect("second runner");
    let rows = count(
        &mut first,
        &format!("SELECT count(*) FROM \"{schema}\".{LEDGER_TABLE}"),
    )
    .await;
    assert_eq!(rows, MIGRATIONS.len() as i64);
    drop_schema(&mut first).await;
}

#[tokio::test]
async fn a_read_only_store_reads_in_read_only_transactions_and_refuses_writes() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("reader");
    let mut writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("migrate");
    let mut reader = PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
        .await
        .expect("read-only open");
    assert_eq!(
        count(
            &mut reader,
            &format!("SELECT count(*) FROM \"{schema}\".entities")
        )
        .await,
        0
    );
    {
        let transaction = reader.read_transaction().await.expect("read");
        let rows = transaction
            .query_typed("SHOW transaction_read_only", &[])
            .await
            .expect("show");
        let value: String = rows[0].get(0);
        assert_eq!(value, "on");
        transaction.commit().await.expect("commit");
    }
    match reader.write_transaction("entity_upsert").await {
        Err(StorageError::Unsupported { operation, .. }) => assert_eq!(operation, "entity_upsert"),
        other => panic!("expected a read-only refusal, got {:?}", other.map(|_| ())),
    }
    drop(reader);
    drop_schema(&mut writer).await;
}

#[tokio::test]
async fn a_read_only_open_of_a_schema_with_no_ledger_is_refused_and_creates_nothing() {
    let Some(url) = live_url() else { return };
    let absent = fresh_schema("absent");
    match PostgresStore::open(&url, &absent, OpenMode::ReadOnly).await {
        Err(StorageError::Conflict { operation, .. }) => {
            assert_eq!(operation, "postgres_schema_version")
        }
        other => panic!("expected a schema version refusal, got {other:?}"),
    }
    let witness = fresh_schema("witness");
    let mut store = PostgresStore::open(&url, &witness, OpenMode::ReadWrite)
        .await
        .expect("witness store");
    let schemas = count(
        &mut store,
        &format!("SELECT count(*) FROM pg_catalog.pg_namespace WHERE nspname = '{absent}'"),
    )
    .await;
    assert_eq!(schemas, 0, "the read-only open created no schema");
    drop_schema(&mut store).await;
}

#[tokio::test]
async fn a_ledger_row_with_other_text_is_refused_in_both_modes() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("tamper");
    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("migrate");
    {
        let transaction = store.write_transaction("test_tamper").await.expect("write");
        transaction
            .batch_execute(&format!(
                "UPDATE \"{schema}\".{LEDGER_TABLE} SET checksum = repeat('0', 64)"
            ))
            .await
            .expect("tamper");
        transaction.commit().await.expect("commit");
    }
    for mode in [OpenMode::ReadOnly, OpenMode::ReadWrite] {
        match PostgresStore::open(&url, &schema, mode).await {
            Err(StorageError::Conflict { message, .. }) => {
                assert!(message.contains("other text"), "{message}")
            }
            other => panic!("expected a refusal in {mode:?}, got {other:?}"),
        }
    }
    drop_schema(&mut store).await;
}

#[tokio::test]
async fn the_schema_keeps_the_entity_and_note_rules_sqlite_keeps() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("rules");
    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("migrate");
    let s = format!("\"{schema}\"");
    {
        let transaction = store.write_transaction("test_rows").await.expect("write");
        transaction
            .batch_execute(&format!(
                "INSERT INTO {s}.entities (id, namespace, kind, name, created_at, updated_at) \
                 VALUES ('e1', 'local', 'concept', 'Alpha', 1, 1);
                 INSERT INTO {s}.entity_keys (namespace, kind, key, entity_id, created_at) \
                 VALUES ('local', 'concept', 'k1', 'e1', 1);
                 UPDATE {s}.entities SET deleted_at = 5, version = 2 WHERE id = 'e1';
                 INSERT INTO {s}.notes (id, namespace, kind, created_at, updated_at) \
                 VALUES ('n1', 'local', 'observation', 1, 1);
                 UPDATE {s}.notes SET content = 'changed' WHERE id = 'n1';"
            ))
            .await
            .expect("rows");
        transaction.commit().await.expect("commit");
    }
    assert_eq!(
        count(
            &mut store,
            &format!("SELECT count(*) FROM {s}.entities_seq")
        )
        .await,
        1
    );
    assert_eq!(
        count(&mut store, &format!("SELECT count(*) FROM {s}.notes_seq")).await,
        1
    );
    assert_eq!(
        count(
            &mut store,
            &format!("SELECT released_at FROM {s}.entity_keys WHERE key = 'k1'")
        )
        .await,
        5,
        "a soft delete releases the entity's keys"
    );
    assert_eq!(
        count(
            &mut store,
            &format!("SELECT version FROM {s}.notes WHERE id = 'n1'")
        )
        .await,
        2,
        "an update advances the note version"
    );
    assert_eq!(
        count(
            &mut store,
            &format!("SELECT count(*) FROM {s}.entities WHERE lower(name) = 'alpha'")
        )
        .await,
        1
    );
    for refused in [
        format!("UPDATE {s}.entities SET name = 'Beta' WHERE id = 'e1'"),
        format!(
            "INSERT INTO {s}.entities (id, namespace, kind, name, created_at, updated_at, version) \
             VALUES ('e2', 'local', 'concept', 'Gamma', 1, 1, 2)"
        ),
    ] {
        let transaction = store.write_transaction("test_guard").await.expect("write");
        let outcome = transaction.batch_execute(&refused).await;
        assert!(outcome.is_err(), "the version guard refuses: {refused}");
        drop(transaction);
    }
    drop_schema(&mut store).await;
}

#[tokio::test]
async fn the_shared_stores_read_an_entity_by_id_and_refuse_what_they_do_not_serve() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("stores");
    let mut writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open read-write");
    let live = Uuid::new_v4();
    let gone = Uuid::new_v4();
    let seed = format!(
        r#"INSERT INTO "{schema}".entities
             (id, namespace, kind, entity_type, name, description, properties, tags,
              created_at, updated_at)
           VALUES ('{live}', 'ns', 'concept', 'term', 'Rate', 'a rate', '{{"unit":"pct"}}',
                   '["a","b"]', 10, 20),
                  ('{gone}', 'ns', 'concept', NULL, 'Gone', NULL, NULL, '[]', 1, 2);
           UPDATE "{schema}".entities SET deleted_at = 30, version = 2 WHERE id = '{gone}';
           INSERT INTO "{schema}".entity_aliases (namespace, entity_id, alias, origin, created_at)
           VALUES ('ns', '{live}', 'rate', 'caller', 11), ('ns', '{live}', 'Pace', 'rename', 12);"#
    );
    let transaction = writer.write_transaction("test_seed").await.expect("seed");
    transaction.batch_execute(&seed).await.expect("seed rows");
    transaction.commit().await.expect("commit the seed");

    let reader = PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
        .await
        .expect("open read-only");
    let stores = PostgresStores::new(reader);
    let entity = stores
        .get_entity(live)
        .await
        .expect("read")
        .expect("the live entity");
    assert_eq!(entity.id, live);
    assert_eq!(
        (
            entity.namespace.as_str(),
            entity.kind.as_str(),
            entity.name.as_str()
        ),
        ("ns", "concept", "Rate")
    );
    assert_eq!(entity.entity_type.as_deref(), Some("term"));
    assert_eq!(entity.description.as_deref(), Some("a rate"));
    assert_eq!(entity.properties, Some(serde_json::json!({"unit": "pct"})));
    assert_eq!(entity.tags, vec!["a".to_owned(), "b".to_owned()]);
    assert_eq!(
        (entity.created_at, entity.updated_at, entity.version),
        (10, 20, 1)
    );
    let aliases: Vec<(&str, EntityAliasOrigin)> = entity
        .aliases
        .iter()
        .map(|alias| (alias.alias.as_str(), alias.origin))
        .collect();
    assert_eq!(
        aliases,
        vec![
            ("Pace", EntityAliasOrigin::Rename),
            ("rate", EntityAliasOrigin::Caller)
        ]
    );

    assert!(
        stores.get_entity(gone).await.expect("read").is_none(),
        "a deleted entity is not live"
    );
    let kept = stores
        .get_entity_including_deleted(gone)
        .await
        .expect("read")
        .expect("the deleted entity");
    assert_eq!((kept.deleted_at, kept.version), (Some(30), 2));
    assert!(kept.aliases.is_empty());
    assert!(stores
        .get_entity_including_deleted(Uuid::new_v4())
        .await
        .expect("read")
        .is_none());

    match stores.count_entities("ns", EntityFilter::default()).await {
        Err(StorageError::Unsupported { operation, .. }) => {
            assert_eq!(operation, "count_entities")
        }
        other => panic!("expected a named refusal, got {other:?}"),
    }
    drop(stores);
    drop_schema(&mut writer).await;
}

mod event_reads {
    use std::collections::BTreeMap;

    use khive_storage::event::{EventGroupBy, EventOrderKey, EventPageQuery};
    use khive_storage::{
        Event, EventFilter, EventOutcome, EventStore, PageRequest, SqlValue, StorageCapability,
        StorageError, SubstrateKind,
    };
    use khive_types::{EventKind, RefResolution};
    use serde_json::json;
    use tokio_postgres::types::Type;
    use uuid::Uuid;

    use super::{drop_schema, fresh_schema, live_url, OpenMode, PostgresStore, PostgresStores};

    #[allow(clippy::too_many_arguments)]
    async fn insert_event_row(
        writer: &mut PostgresStore,
        schema: &str,
        id: &str,
        namespace: &str,
        verb: &str,
        substrate: &str,
        actor: &str,
        kind: &str,
        outcome: &str,
        payload: &str,
        payload_schema_version: i64,
        profile_state_version: Option<i64>,
        duration_us: i64,
        target_id: Option<&str>,
        session_id: Option<&str>,
        aggregate_kind: Option<&str>,
        aggregate_id: Option<&str>,
        created_at: i64,
        op_index: Option<i64>,
        ref_resolution: Option<&str>,
    ) {
        let sql = format!(
            r#"INSERT INTO "{schema}".events
                 (id, namespace, verb, substrate, actor, kind, outcome, payload,
                  payload_schema_version, profile_state_version, duration_us, target_id,
                  session_id, aggregate_kind, aggregate_id, created_at, op_index, ref_resolution)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18)"#
        );
        let transaction = writer.write_transaction("test_seed").await.expect("seed");
        transaction
            .query_typed(
                &sql,
                &[
                    (&id, Type::TEXT),
                    (&namespace, Type::TEXT),
                    (&verb, Type::TEXT),
                    (&substrate, Type::TEXT),
                    (&actor, Type::TEXT),
                    (&kind, Type::TEXT),
                    (&outcome, Type::TEXT),
                    (&payload, Type::TEXT),
                    (&payload_schema_version, Type::INT8),
                    (&profile_state_version, Type::INT8),
                    (&duration_us, Type::INT8),
                    (&target_id, Type::TEXT),
                    (&session_id, Type::TEXT),
                    (&aggregate_kind, Type::TEXT),
                    (&aggregate_id, Type::TEXT),
                    (&created_at, Type::INT8),
                    (&op_index, Type::INT8),
                    (&ref_resolution, Type::TEXT),
                ],
            )
            .await
            .expect("insert event row");
        transaction.commit().await.expect("commit event row");
    }

    async fn insert_observation_row(
        writer: &mut PostgresStore,
        schema: &str,
        event_id: &str,
        entity_id: &str,
        referent_kind: &str,
        role: &str,
        position: i64,
    ) {
        let sql = format!(
            r#"INSERT INTO "{schema}".event_observations
                 (event_id, entity_id, referent_kind, role, position)
               VALUES ($1, $2, $3, $4, $5)"#
        );
        let transaction = writer.write_transaction("test_seed").await.expect("seed");
        transaction
            .query_typed(
                &sql,
                &[
                    (&event_id, Type::TEXT),
                    (&entity_id, Type::TEXT),
                    (&referent_kind, Type::TEXT),
                    (&role, Type::TEXT),
                    (&position, Type::INT8),
                ],
            )
            .await
            .expect("insert observation row");
        transaction.commit().await.expect("commit observation row");
    }

    #[tokio::test]
    async fn get_event_reads_all_fields_across_namespaces_and_writes_still_refuse() {
        let Some(url) = live_url() else { return };
        let schema = fresh_schema("evt_get");
        let mut writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open read-write");

        let full_id = Uuid::now_v7();
        let target_id = Uuid::new_v4();
        let session_id = Uuid::new_v4();
        let aggregate_id = Uuid::new_v4();
        let legacy_id = Uuid::parse_str("f47ac10b-58cc-4372-a567-0e02b2c3d479").unwrap();

        insert_event_row(
            &mut writer,
            &schema,
            &full_id.to_string(),
            "local",
            "search",
            "note",
            "actor:alpha",
            "search_executed",
            "denied",
            r#"{"result_kind":"note","count":3}"#,
            2,
            Some(i64::MAX),
            42,
            Some(&target_id.to_string()),
            Some(&session_id.to_string()),
            Some("proposal"),
            Some(&aggregate_id.to_string()),
            1_700_000_000_000_000,
            Some(i64::from(u32::MAX)),
            Some("resolved"),
        )
        .await;
        insert_event_row(
            &mut writer,
            &schema,
            &legacy_id.to_string(),
            "other",
            "create",
            "entity",
            "actor:legacy",
            "entity_created",
            "error",
            "{}",
            1,
            None,
            0,
            None,
            None,
            None,
            None,
            1_600_000_000_000_000,
            None,
            None,
        )
        .await;

        let reader = PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
            .await
            .expect("open read-only");
        let stores = PostgresStores::new(reader);

        let full = stores
            .get_event(full_id)
            .await
            .expect("get_event")
            .expect("present");
        assert_eq!(
            full,
            Event {
                id: full_id,
                namespace: "local".into(),
                verb: "search".into(),
                substrate: SubstrateKind::Note,
                actor: "actor:alpha".into(),
                kind: EventKind::SearchExecuted,
                outcome: EventOutcome::Denied,
                payload: json!({"result_kind": "note", "count": 3}),
                payload_schema_version: 2,
                profile_state_version: Some(i64::MAX as u64),
                duration_us: 42,
                target_id: Some(target_id),
                session_id: Some(session_id),
                aggregate_kind: Some("proposal".into()),
                aggregate_id: Some(aggregate_id),
                created_at: 1_700_000_000_000_000,
                op_index: Some(u32::MAX),
                ref_resolution: Some(RefResolution::Resolved),
            }
        );

        let other = stores
            .get_event(legacy_id)
            .await
            .expect("get_event across namespaces")
            .expect("other namespace row is still returned by id");
        assert_eq!(other.id, legacy_id);
        assert_eq!(other.namespace, "other");
        assert_eq!(other.outcome, EventOutcome::Error);
        assert_eq!(other.op_index, None);
        assert_eq!(other.ref_resolution, None);
        assert!(stores
            .get_event(Uuid::new_v4())
            .await
            .expect("missing event")
            .is_none());

        let sample = Event::new(
            "local",
            "create",
            EventKind::Audit,
            SubstrateKind::Event,
            "actor:test",
        );
        match stores.append_event(sample.clone()).await {
            Err(StorageError::Unsupported { operation, .. }) => {
                assert_eq!(operation, "append_event")
            }
            other => panic!("expected append_event refusal, got {other:?}"),
        }
        match stores.append_events(vec![sample.clone()]).await {
            Err(StorageError::Unsupported { operation, .. }) => {
                assert_eq!(operation, "append_events")
            }
            other => panic!("expected append_events refusal, got {other:?}"),
        }
        match stores.preflight_event(&sample) {
            Err(StorageError::Unsupported { operation, .. }) => {
                assert_eq!(operation, "preflight_event")
            }
            other => panic!("expected preflight_event refusal, got {other:?}"),
        }
        match stores.append_events_idempotent(vec![sample]).await {
            Err(StorageError::Unsupported { operation, .. }) => {
                assert_eq!(operation, "append_events_idempotent")
            }
            other => panic!("expected append_events_idempotent refusal, got {other:?}"),
        }
        assert!(!stores.supports_idempotent_audit_batch());

        drop(stores);
        drop_schema(&mut writer).await;
    }

    #[tokio::test]
    async fn get_event_rejects_out_of_range_versions_and_corrupt_columns() {
        let Some(url) = live_url() else { return };
        let schema = fresh_schema("evt_bad");
        let mut writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open read-write");

        let neg_schema = Uuid::new_v4();
        let big_schema = Uuid::new_v4();
        let neg_profile = Uuid::new_v4();
        let bad_outcome = Uuid::new_v4();
        let bad_payload = Uuid::new_v4();

        insert_event_row(
            &mut writer,
            &schema,
            &neg_schema.to_string(),
            "local",
            "t",
            "entity",
            "a",
            "audit",
            "success",
            "{}",
            -1,
            None,
            0,
            None,
            None,
            None,
            None,
            1,
            None,
            None,
        )
        .await;
        insert_event_row(
            &mut writer,
            &schema,
            &big_schema.to_string(),
            "local",
            "t",
            "entity",
            "a",
            "audit",
            "success",
            "{}",
            i64::from(u32::MAX) + 1,
            None,
            0,
            None,
            None,
            None,
            None,
            2,
            None,
            None,
        )
        .await;
        insert_event_row(
            &mut writer,
            &schema,
            &neg_profile.to_string(),
            "local",
            "t",
            "entity",
            "a",
            "audit",
            "success",
            "{}",
            1,
            Some(-1),
            0,
            None,
            None,
            None,
            None,
            3,
            None,
            None,
        )
        .await;
        insert_event_row(
            &mut writer,
            &schema,
            &bad_outcome.to_string(),
            "local",
            "t",
            "entity",
            "a",
            "audit",
            "bogus",
            "{}",
            1,
            None,
            0,
            None,
            None,
            None,
            None,
            4,
            None,
            None,
        )
        .await;
        insert_event_row(
            &mut writer,
            &schema,
            &bad_payload.to_string(),
            "local",
            "t",
            "entity",
            "a",
            "audit",
            "success",
            "not-json",
            1,
            None,
            0,
            None,
            None,
            None,
            None,
            5,
            None,
            None,
        )
        .await;

        let reader = PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
            .await
            .expect("open read-only");
        let stores = PostgresStores::new(reader);

        for id in [
            neg_schema,
            big_schema,
            neg_profile,
            bad_outcome,
            bad_payload,
        ] {
            let error = stores
                .get_event(id)
                .await
                .expect_err("corrupt row must fail");
            assert!(
                matches!(
                    error,
                    StorageError::Driver {
                        capability: StorageCapability::Events,
                        ..
                    }
                ),
                "unexpected error for {id}: {error:?}"
            );
        }

        drop(stores);
        drop_schema(&mut writer).await;
    }

    #[tokio::test]
    async fn query_events_orders_paginates_declines_total_and_scopes_to_local() {
        let Some(url) = live_url() else { return };
        let schema = fresh_schema("evt_order");
        let mut writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open read-write");

        let ts = 1_700_000_000_000_000_i64;
        let id_low = Uuid::parse_str("00000000-0000-0000-0000-000000000001").unwrap();
        let id_high = Uuid::parse_str("ffffffff-ffff-ffff-ffff-ffffffffffff").unwrap();
        let newer_low = Uuid::from_u128(2);
        let newer_high = Uuid::from_u128(3);
        let older_low = Uuid::from_u128(4);
        let older_high = Uuid::from_u128(5);
        let foreign = Uuid::from_u128(99);

        for (id, namespace, created_at) in [
            (older_high, "local", ts - 10),
            (id_low, "local", ts),
            (newer_low, "local", ts + 10),
            (older_low, "local", ts - 10),
            (id_high, "local", ts),
            (newer_high, "local", ts + 10),
            (foreign, "other", ts + 100),
        ] {
            insert_event_row(
                &mut writer,
                &schema,
                &id.to_string(),
                namespace,
                "search",
                "note",
                "actor:test",
                "audit",
                "success",
                "{}",
                1,
                None,
                0,
                None,
                None,
                None,
                None,
                created_at,
                None,
                None,
            )
            .await;
        }

        let reader = PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
            .await
            .expect("open read-only");
        let stores = PostgresStores::new(reader);

        let expected = [
            newer_high, newer_low, id_high, id_low, older_high, older_low,
        ];
        let whole = stores
            .query_events(
                EventFilter::default(),
                PageRequest {
                    offset: 0,
                    limit: 10,
                },
            )
            .await
            .expect("query whole");
        assert_eq!(whole.total, None);
        assert_eq!(
            whole.items.iter().map(|event| event.id).collect::<Vec<_>>(),
            expected
        );

        for limit in [1_u32, 2, 3, 4] {
            let mut seen = Vec::new();
            for offset in (0..expected.len()).step_by(limit as usize) {
                let page = stores
                    .query_events(
                        EventFilter::default(),
                        PageRequest {
                            offset: offset as u64,
                            limit,
                        },
                    )
                    .await
                    .expect("query page");
                assert_eq!(page.total, None);
                let ids: Vec<_> = page.items.iter().map(|event| event.id).collect();
                let end = (offset + limit as usize).min(expected.len());
                assert_eq!(ids, expected[offset..end], "offset={offset} limit={limit}");
                seen.extend(ids);
            }
            assert_eq!(seen, expected, "complete walk at limit={limit}");
            let terminal = stores
                .query_events(
                    EventFilter::default(),
                    PageRequest {
                        offset: expected.len() as u64,
                        limit,
                    },
                )
                .await
                .expect("terminal page");
            assert!(terminal.items.is_empty());
        }

        let overflow = stores
            .query_events(
                EventFilter::default(),
                PageRequest {
                    offset: (i64::MAX as u64) + 1,
                    limit: 10,
                },
            )
            .await
            .expect_err("offset overflow must refuse");
        assert!(matches!(
            overflow,
            StorageError::InvalidInput {
                capability: StorageCapability::Events,
                ..
            }
        ));

        drop(stores);
        drop_schema(&mut writer).await;
    }

    #[tokio::test]
    async fn query_events_and_counts_apply_filters_observations_and_payload_equalities() {
        let Some(url) = live_url() else { return };
        let schema = fresh_schema("evt_filter");
        let mut writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open read-write");

        let e1 = Uuid::from_u128(1);
        let e2 = Uuid::from_u128(2);
        let e3 = Uuid::from_u128(3);
        let e4 = Uuid::from_u128(4);
        let e_other = Uuid::from_u128(5);
        let proposal = Uuid::from_u128(999);
        let target = Uuid::from_u128(1001);
        let session = Uuid::from_u128(2002);
        let observed_only = Uuid::from_u128(3001);
        let selected_entity = Uuid::from_u128(3002);
        let payload_uuid = Uuid::from_u128(4004);

        let p1 = json!({
            "flag": true,
            "nested": {"label": "O'Reilly"},
            "nil": null,
            "proposal_id": proposal.to_string(),
            "ref_id": payload_uuid.to_string(),
            "obj": {"k": "v"},
            "items": [42]
        })
        .to_string();
        let p2 = json!({
            "flag": 1,
            "nested": {"label": "other"},
            "nil": null,
            "proposal_id": proposal.to_string()
        })
        .to_string();
        let p3 = json!({
            "flag": false,
            "nested": {"label": "other"},
            "nil": null
        })
        .to_string();
        let p4 = json!({
            "flag": "1",
            "nested": {"label": "other"},
            "nil": null
        })
        .to_string();

        insert_event_row(
            &mut writer,
            &schema,
            &e1.to_string(),
            "local",
            "search",
            "note",
            "actor:a",
            "search_executed",
            "success",
            &p1,
            1,
            None,
            0,
            Some(&target.to_string()),
            Some(&session.to_string()),
            None,
            None,
            10,
            None,
            None,
        )
        .await;
        insert_event_row(
            &mut writer,
            &schema,
            &e2.to_string(),
            "local",
            "recall",
            "entity",
            "actor:b",
            "recall_executed",
            "denied",
            &p2,
            1,
            None,
            0,
            None,
            Some(&session.to_string()),
            None,
            None,
            20,
            None,
            None,
        )
        .await;
        insert_event_row(
            &mut writer,
            &schema,
            &e3.to_string(),
            "local",
            "search",
            "event",
            "actor:a",
            "audit",
            "error",
            &p3,
            1,
            None,
            0,
            Some(&target.to_string()),
            None,
            None,
            None,
            30,
            None,
            None,
        )
        .await;
        insert_event_row(
            &mut writer,
            &schema,
            &e4.to_string(),
            "local",
            "create",
            "note",
            "actor:c",
            "note_created",
            "success",
            &p4,
            1,
            None,
            0,
            None,
            None,
            None,
            None,
            40,
            None,
            None,
        )
        .await;
        insert_event_row(
            &mut writer,
            &schema,
            &e_other.to_string(),
            "other",
            "search",
            "note",
            "actor:a",
            "search_executed",
            "success",
            &p1,
            1,
            None,
            0,
            Some(&target.to_string()),
            Some(&session.to_string()),
            None,
            None,
            15,
            None,
            None,
        )
        .await;

        insert_observation_row(
            &mut writer,
            &schema,
            &e1.to_string(),
            &observed_only.to_string(),
            "note",
            "candidate",
            0,
        )
        .await;
        insert_observation_row(
            &mut writer,
            &schema,
            &e2.to_string(),
            &selected_entity.to_string(),
            "entity",
            "selected",
            0,
        )
        .await;

        let reader = PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
            .await
            .expect("open read-only");
        let stores = PostgresStores::new(reader);

        let assert_ids = |filter: EventFilter, expected: &[Uuid]| {
            let stores = stores.clone();
            let expected = expected.to_vec();
            async move {
                let page = stores
                    .query_events(
                        filter.clone(),
                        PageRequest {
                            limit: 20,
                            offset: 0,
                        },
                    )
                    .await
                    .expect("query_events");
                let actual: Vec<Uuid> = page.items.iter().map(|e| e.id).collect();
                assert_eq!(actual, expected);
                assert_eq!(
                    stores.count_events(filter).await.expect("count_events"),
                    expected.len() as u64
                );
            }
        };

        assert_ids(EventFilter::default(), &[e4, e3, e2, e1]).await;
        assert_ids(
            EventFilter {
                ids: vec![e1, e3, e_other],
                ..EventFilter::default()
            },
            &[e3, e1],
        )
        .await;
        assert_ids(
            EventFilter {
                kinds: vec![EventKind::SearchExecuted, EventKind::Audit],
                ..EventFilter::default()
            },
            &[e3, e1],
        )
        .await;
        assert_ids(
            EventFilter {
                verbs: vec!["search".into()],
                ..EventFilter::default()
            },
            &[e3, e1],
        )
        .await;
        assert_ids(
            EventFilter {
                substrates: vec![SubstrateKind::Entity],
                ..EventFilter::default()
            },
            &[e2],
        )
        .await;
        assert_ids(
            EventFilter {
                actors: vec!["actor:a".into()],
                ..EventFilter::default()
            },
            &[e3, e1],
        )
        .await;
        assert_ids(
            EventFilter {
                after: Some(10),
                before: Some(40),
                ..EventFilter::default()
            },
            &[e3, e2],
        )
        .await;
        assert_ids(
            EventFilter {
                target_id: Some(target),
                ..EventFilter::default()
            },
            &[e3, e1],
        )
        .await;
        assert_ids(
            EventFilter {
                session_id: Some(session),
                ..EventFilter::default()
            },
            &[e2, e1],
        )
        .await;
        assert_ids(
            EventFilter {
                observed: vec![observed_only, selected_entity],
                ..EventFilter::default()
            },
            &[e2, e1],
        )
        .await;
        assert_ids(
            EventFilter {
                selected: vec![observed_only, selected_entity],
                ..EventFilter::default()
            },
            &[e2],
        )
        .await;
        assert_ids(
            EventFilter {
                payload_proposal_id: Some(proposal),
                ..EventFilter::default()
            },
            &[e2, e1],
        )
        .await;
        assert_ids(EventFilter::default().outcome(EventOutcome::Denied), &[e2]).await;

        // Payload equalities matching SQLite json_extract semantics
        assert_ids(
            EventFilter::default().payload_eq("$.flag", SqlValue::Bool(true)),
            &[e2, e1],
        )
        .await;
        assert_ids(
            EventFilter::default().payload_eq("$.flag", SqlValue::Float(1.0)),
            &[e2, e1],
        )
        .await;
        assert_ids(
            EventFilter::default().payload_eq("$.flag", SqlValue::Integer(1)),
            &[e2, e1],
        )
        .await;
        assert_ids(
            EventFilter::default().payload_eq("$.flag", SqlValue::Text("1".into())),
            &[e4],
        )
        .await;
        assert_ids(
            EventFilter::default().payload_eq("$.nested.label", SqlValue::Text("O'Reilly".into())),
            &[e1],
        )
        .await;
        assert_ids(
            EventFilter::default()
                .payload_eq("$.nested.label", SqlValue::Text("' OR 1=1 --".into())),
            &[],
        )
        .await;
        assert_ids(
            EventFilter::default().payload_eq("$.ref_id", SqlValue::Uuid(payload_uuid)),
            &[e1],
        )
        .await;
        assert_ids(
            EventFilter::default().payload_eq("$.obj", SqlValue::Json(json!({"k": "v"}))),
            &[e1],
        )
        .await;
        assert_ids(
            EventFilter::default().payload_eq("$.items.0", SqlValue::Integer(42)),
            &[],
        )
        .await;
        for path in ["$.nil", "$.missing"] {
            assert_ids(EventFilter::default().payload_eq(path, SqlValue::Null), &[]).await;
        }
        assert_ids(
            EventFilter::default().payload_eq("$.flag", SqlValue::Blob(vec![1])),
            &[],
        )
        .await;

        // Grouped counts by verb, kind, and actor (with and without filter)
        assert_eq!(
            stores
                .count_events_grouped(EventFilter::default(), EventGroupBy::Verb)
                .await
                .expect("group by verb"),
            BTreeMap::from([
                ("create".to_owned(), 1),
                ("recall".to_owned(), 1),
                ("search".to_owned(), 2),
            ])
        );
        assert_eq!(
            stores
                .count_events_grouped(EventFilter::default(), EventGroupBy::Kind)
                .await
                .expect("group by kind"),
            BTreeMap::from([
                ("audit".to_owned(), 1),
                ("note_created".to_owned(), 1),
                ("recall_executed".to_owned(), 1),
                ("search_executed".to_owned(), 1),
            ])
        );
        assert_eq!(
            stores
                .count_events_grouped(
                    EventFilter::default().outcome(EventOutcome::Success),
                    EventGroupBy::Actor,
                )
                .await
                .expect("group by actor filtered"),
            BTreeMap::from([("actor:a".to_owned(), 1), ("actor:c".to_owned(), 1)])
        );

        // Invalid JSON equality paths are refused on every filter-bearing read
        for path in [
            "$",
            "$.",
            "$.nested..label",
            "$[0]",
            "$.flag[0]",
            "$.flag' OR 1=1 --",
            "$.é",
        ] {
            let filter = EventFilter::default().payload_eq(path, SqlValue::Integer(1));
            for error in [
                stores
                    .query_events(
                        filter.clone(),
                        PageRequest {
                            limit: 1,
                            offset: 0,
                        },
                    )
                    .await
                    .unwrap_err(),
                stores.count_events(filter.clone()).await.unwrap_err(),
                stores
                    .count_events_grouped(filter, EventGroupBy::Verb)
                    .await
                    .unwrap_err(),
            ] {
                assert!(
                    matches!(
                        error,
                        StorageError::InvalidInput {
                            capability: StorageCapability::Events,
                            ..
                        }
                    ),
                    "expected InvalidInput for path {path:?}, got {error:?}"
                );
            }
        }

        drop(stores);
        drop_schema(&mut writer).await;
    }

    #[tokio::test]
    async fn query_event_page_walks_ascending_physical_ids_and_filters() {
        let Some(url) = live_url() else { return };
        let schema = fresh_schema("evt_page");
        let mut writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open read-write");

        let physical = [
            "AAAAAAAA-0000-0000-0000-000000000001",
            "bbbbbbbb000000000000000000000002",
            "{cccccccc-0000-0000-0000-000000000003}",
            "urn:uuid:dddddddd-0000-0000-0000-000000000004",
            "eeeeeeee-0000-0000-0000-000000000005",
        ];
        for text in physical {
            insert_event_row(
                &mut writer,
                &schema,
                text,
                "local",
                "v",
                "event",
                "chosen",
                "audit",
                "success",
                "{}",
                1,
                None,
                0,
                None,
                None,
                None,
                None,
                10,
                None,
                None,
            )
            .await;
        }
        // Boundary rows: at since_us (0) included, before since_us (-1) excluded, at until_us (100) excluded,
        // plus filtered-out kind/actor/namespace rows.
        for (id, ns, actor, kind, at) in [
            (Uuid::from_u128(100), "local", "chosen", "audit", -1),
            (Uuid::from_u128(101), "local", "chosen", "audit", 0),
            (Uuid::from_u128(102), "local", "chosen", "audit", 100),
            (Uuid::from_u128(103), "local", "other", "audit", 5),
            (
                Uuid::from_u128(104),
                "local",
                "chosen",
                "search_executed",
                5,
            ),
            (Uuid::from_u128(105), "beta", "chosen", "audit", 5),
        ] {
            insert_event_row(
                &mut writer,
                &schema,
                &id.to_string(),
                ns,
                "v",
                "event",
                actor,
                kind,
                "success",
                "{}",
                1,
                None,
                0,
                None,
                None,
                None,
                None,
                at,
                None,
                None,
            )
            .await;
        }

        let reader = PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
            .await
            .expect("open read-only");
        let stores = PostgresStores::new(reader);

        let mut expected_physical: Vec<String> = physical.iter().map(|s| (*s).to_owned()).collect();
        expected_physical.sort_by(|left, right| left.as_bytes().cmp(right.as_bytes()));
        let mut expected_keys = vec![(0_i64, Uuid::from_u128(101).to_string())];
        expected_keys.extend(expected_physical.into_iter().map(|id| (10_i64, id)));

        let mut after = None;
        let mut collected = Vec::new();
        loop {
            let window = stores
                .query_event_page(EventPageQuery {
                    since_us: 0,
                    until_us: 100,
                    kinds: vec![EventKind::Audit],
                    actors: vec!["chosen".into()],
                    exclude_namespaces: vec!["beta".into()],
                    after: after.clone(),
                    max_rows: 1,
                })
                .await
                .expect("query_event_page");
            assert_eq!(window.budget_stop, None);
            if window.rows.is_empty() {
                break;
            }
            assert_eq!(window.rows.len(), 1);
            let row = &window.rows[0];
            collected.push((
                row.order_key.created_at_us,
                row.order_key.physical_id.clone(),
            ));
            assert_eq!(
                row.event.id,
                Uuid::parse_str(&row.order_key.physical_id).unwrap()
            );
            after = Some(row.order_key.clone());
        }
        assert_eq!(collected, expected_keys);

        let excluded = stores
            .query_event_page(EventPageQuery {
                since_us: 0,
                until_us: 100,
                kinds: vec![],
                actors: vec![],
                exclude_namespaces: vec!["local".into()],
                after: None,
                max_rows: 10,
            })
            .await
            .expect("excluded namespace");
        assert!(excluded.rows.is_empty());

        drop(stores);
        drop_schema(&mut writer).await;
    }

    #[tokio::test]
    async fn query_event_page_enforces_raw_text_byte_budget_and_validates_bounds() {
        let Some(url) = live_url() else { return };
        let schema = fresh_schema("evt_budget");
        let mut writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open read-write");

        let id1 = Uuid::from_u128(1);
        let id2 = Uuid::from_u128(2);
        let id3 = Uuid::from_u128(3);
        let big_valid = json!({"large": "x".repeat(600_000)}).to_string();
        let oversized_corrupt = "!".repeat(1024 * 1024 + 1);

        insert_event_row(
            &mut writer,
            &schema,
            &id1.to_string(),
            "local",
            "v",
            "event",
            "chosen",
            "audit",
            "success",
            &big_valid,
            1,
            None,
            0,
            None,
            None,
            None,
            None,
            1,
            None,
            None,
        )
        .await;
        insert_event_row(
            &mut writer,
            &schema,
            &id2.to_string(),
            "local",
            "v",
            "event",
            "chosen",
            "audit",
            "success",
            &big_valid,
            1,
            None,
            0,
            None,
            None,
            None,
            None,
            2,
            None,
            None,
        )
        .await;
        insert_event_row(
            &mut writer,
            &schema,
            &id3.to_string(),
            "local",
            "v",
            "event",
            "chosen",
            "audit",
            "success",
            &oversized_corrupt,
            1,
            None,
            0,
            None,
            None,
            None,
            None,
            3,
            None,
            None,
        )
        .await;
        insert_event_row(
            &mut writer,
            &schema,
            "not-a-uuid",
            "local",
            "v",
            "event",
            "chosen",
            "audit",
            "success",
            &oversized_corrupt,
            1,
            None,
            0,
            None,
            None,
            None,
            None,
            4,
            None,
            None,
        )
        .await;

        let reader = PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
            .await
            .expect("open read-only");
        let stores = PostgresStores::new(reader);

        let base_query = |after: Option<EventOrderKey>, max_rows: u32| EventPageQuery {
            since_us: 0,
            until_us: 100,
            kinds: vec![],
            actors: vec![],
            exclude_namespaces: vec![],
            after,
            max_rows,
        };

        // Cumulative 1 MiB budget stops before row 2 when max_rows=2, but full max_rows=1 has no stop.
        let one = stores
            .query_event_page(base_query(None, 1))
            .await
            .expect("one row");
        assert_eq!(one.rows.len(), 1);
        assert_eq!(one.rows[0].event.id, id1);
        assert_eq!(one.budget_stop, None);

        let two = stores
            .query_event_page(base_query(None, 2))
            .await
            .expect("stopped before row 2");
        assert_eq!(two.rows.len(), 1);
        assert_eq!(two.rows[0].event.id, id1);
        assert_eq!(
            two.budget_stop,
            Some(EventOrderKey {
                created_at_us: 2,
                physical_id: id2.to_string(),
            })
        );

        // Resuming after row 1 returns row 2 and stops before oversized corrupt row 3 without decoding it.
        let resumed = stores
            .query_event_page(base_query(Some(one.rows[0].order_key.clone()), 2))
            .await
            .expect("row 2 then stop before corrupt row 3");
        assert_eq!(resumed.rows.len(), 1);
        assert_eq!(resumed.rows[0].event.id, id2);
        assert_eq!(
            resumed.budget_stop,
            Some(EventOrderKey {
                created_at_us: 3,
                physical_id: id3.to_string(),
            })
        );

        // Starting right at oversized corrupt row 3 returns empty rows and budget_stop on row 3.
        let at_oversized = stores
            .query_event_page(base_query(Some(resumed.rows[0].order_key.clone()), 1))
            .await
            .expect("oversized row 3 stops cleanly");
        assert!(at_oversized.rows.is_empty());
        assert_eq!(
            at_oversized.budget_stop,
            Some(EventOrderKey {
                created_at_us: 3,
                physical_id: id3.to_string(),
            })
        );

        // Oversized row with invalid physical UUID is refused with InvalidInput.
        let bad_key_err = stores
            .query_event_page(base_query(at_oversized.budget_stop, 1))
            .await
            .expect_err("invalid physical uuid must fail");
        assert!(matches!(
            bad_key_err,
            StorageError::InvalidInput { ref message, .. }
                if message == "invalid stored event page ordering key"
        ));

        // Invalid page bounds refuse with InvalidInput.
        let invalid = stores
            .query_event_page(base_query(None, 0))
            .await
            .expect_err("max_rows=0 must fail");
        assert!(matches!(
            invalid,
            StorageError::InvalidInput {
                capability: StorageCapability::Events,
                ..
            }
        ));

        drop(stores);
        drop_schema(&mut writer).await;
    }
}
