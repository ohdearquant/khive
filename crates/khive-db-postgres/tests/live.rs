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

fn sample_definition(
    namespace: &str,
    definition_id: &str,
    version: i64,
    kind: &str,
) -> khive_db_postgres::OperationDefinition {
    khive_db_postgres::OperationDefinition {
        namespace: namespace.to_owned(),
        definition_id: definition_id.to_owned(),
        version,
        kind: kind.to_owned(),
        digest: format!("sha256:{namespace}-{definition_id}-v{version}"),
        definition_bytes: vec![0x00, 0x01, b'{', b'}', 0xff, version as u8],
        source_bytes: format!(r#"{{"id":"{definition_id}","version":{version}}}"#),
        created_at_us: 1_700_000_000_000_000 + version,
        published_by: Some("publisher-a".to_owned()),
        proposal_id: Some(format!("prop-{version}")),
    }
}

#[tokio::test]
async fn operation_definitions_insert_and_read_back_by_version_latest_and_list() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("versions_rw");
    let writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open read-write");
    let stores = PostgresStores::new(writer);

    let mut v1 = sample_definition("ns_a", "review", 1, "operation_type");
    v1.published_by = None;
    v1.proposal_id = None;
    let v3 = sample_definition("ns_a", "review", 3, "operation_type");
    let v2 = sample_definition("ns_a", "review", 2, "operation_type");
    let step_same_ns = sample_definition("ns_a", "check", 1, "step_type");
    let other_ns = sample_definition("ns_b", "review", 1, "step_type");

    // Insert out of version order to prove reads sort by version DESC, not insertion order.
    for def in [&v1, &v3, &v2, &step_same_ns, &other_ns] {
        stores
            .insert_operation_definition(def)
            .await
            .expect("insert definition");
    }

    let reader = PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
        .await
        .expect("open read-only");
    let read_stores = PostgresStores::new(reader);

    assert_eq!(
        read_stores
            .get_operation_definition("ns_a", "review", 1)
            .await
            .expect("get v1"),
        Some(v1.clone())
    );
    assert_eq!(
        read_stores
            .get_operation_definition("ns_a", "review", 2)
            .await
            .expect("get v2"),
        Some(v2.clone())
    );
    assert_eq!(
        read_stores
            .get_operation_definition("ns_a", "review", 99)
            .await
            .expect("get missing version"),
        None
    );
    assert_eq!(
        read_stores
            .get_operation_definition("ns_b", "review", 1)
            .await
            .expect("get other namespace"),
        Some(other_ns.clone())
    );

    assert_eq!(
        read_stores
            .latest_operation_definition("ns_a", "review")
            .await
            .expect("latest review"),
        Some(v3.clone())
    );
    assert_eq!(
        read_stores
            .latest_operation_definition("ns_a", "unknown")
            .await
            .expect("latest unknown"),
        None
    );

    assert_eq!(
        read_stores
            .list_operation_definition_versions("ns_a", "review")
            .await
            .expect("list review versions"),
        vec![v3, v2, v1]
    );
    assert_eq!(
        read_stores
            .list_operation_definition_versions("ns_a", "check")
            .await
            .expect("list check versions"),
        vec![step_same_ns]
    );
    assert!(read_stores
        .list_operation_definition_versions("ns_a", "unknown")
        .await
        .expect("list unknown")
        .is_empty());

    match read_stores
        .insert_operation_definition(&sample_definition("ns_a", "review", 4, "operation_type"))
        .await
    {
        Err(StorageError::Unsupported { operation, .. }) => {
            assert_eq!(operation, "insert_operation_definition");
        }
        other => panic!("expected a read-only refusal, got {other:?}"),
    }

    drop(read_stores);
    drop(stores);
    let mut cleanup = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("cleanup open");
    drop_schema(&mut cleanup).await;
}

#[tokio::test]
async fn operation_definitions_refuse_duplicate_version_with_unique_violation() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("versions_dup");
    let writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open read-write");
    let stores = PostgresStores::new(writer);

    let first = sample_definition("ns", "review", 1, "operation_type");
    stores
        .insert_operation_definition(&first)
        .await
        .expect("first insert");

    let mut duplicate = sample_definition("ns", "review", 1, "operation_type");
    duplicate.digest = "sha256:different".to_owned();
    match stores.insert_operation_definition(&duplicate).await {
        Err(StorageError::AlreadyExists { resource, key, .. }) => {
            assert_eq!(resource, "operation_definition");
            assert_eq!(key, "ns/review@v1");
        }
        other => panic!("expected AlreadyExists on duplicate insert, got {other:?}"),
    }

    let mut raw = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open raw");
    let tx = raw
        .write_transaction("test_duplicate_raw")
        .await
        .expect("write tx");
    let error = tx
        .batch_execute(&format!(
            "INSERT INTO \"{schema}\".operation_definitions \
             (namespace, definition_id, version, kind, digest, definition_bytes, source_bytes, created_at_us) \
             VALUES ('ns', 'review', 1, 'operation_type', 'sha256:dup', '\\x01'::bytea, '{{}}', 1)"
        ))
        .await
        .expect_err("duplicate insert must raise unique_violation");
    let db_error = error.as_db_error().expect("postgres db error");
    assert_eq!(
        *db_error.code(),
        tokio_postgres::error::SqlState::UNIQUE_VIOLATION
    );
    drop(tx);

    assert_eq!(
        stores
            .get_operation_definition("ns", "review", 1)
            .await
            .expect("read back"),
        Some(first)
    );

    drop(stores);
    drop_schema(&mut raw).await;
}

#[tokio::test]
async fn operation_definitions_refuse_update_by_trigger() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("versions_no_upd");
    let writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open read-write");
    let stores = PostgresStores::new(writer);

    let original = sample_definition("ns", "review", 1, "operation_type");
    stores
        .insert_operation_definition(&original)
        .await
        .expect("insert");

    let mut raw = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open raw");
    for statement in [
        format!(
            "UPDATE \"{schema}\".operation_definitions \
             SET digest = 'sha256:tampered' \
             WHERE namespace = 'ns' AND definition_id = 'review' AND version = 1"
        ),
        format!(
            "INSERT INTO \"{schema}\".operation_definitions \
             (namespace, definition_id, version, kind, digest, definition_bytes, source_bytes, created_at_us) \
             VALUES ('ns', 'review', 1, 'operation_type', 'sha256:tampered', '\\x01'::bytea, '{{}}', 1) \
             ON CONFLICT (namespace, definition_id, version) DO UPDATE SET digest = EXCLUDED.digest"
        ),
    ] {
        let tx = raw
            .write_transaction("test_refuse_update")
            .await
            .expect("write tx");
        let error = tx
            .batch_execute(&statement)
            .await
            .expect_err("update must be refused by trigger");
        let db_error = error.as_db_error().expect("postgres db error");
        assert!(
            db_error
                .message()
                .contains("operation definitions are immutable"),
            "unexpected trigger message: {}",
            db_error.message()
        );
        drop(tx);
    }

    assert_eq!(
        stores
            .get_operation_definition("ns", "review", 1)
            .await
            .expect("read back"),
        Some(original)
    );

    drop(stores);
    drop_schema(&mut raw).await;
}

#[tokio::test]
async fn operation_definitions_refuse_delete_by_trigger() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("versions_no_del");
    let writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open read-write");
    let stores = PostgresStores::new(writer);

    let original = sample_definition("ns", "review", 1, "operation_type");
    stores
        .insert_operation_definition(&original)
        .await
        .expect("insert");

    let mut raw = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open raw");
    let tx = raw
        .write_transaction("test_refuse_delete")
        .await
        .expect("write tx");
    let error = tx
        .batch_execute(&format!(
            "DELETE FROM \"{schema}\".operation_definitions \
             WHERE namespace = 'ns' AND definition_id = 'review' AND version = 1"
        ))
        .await
        .expect_err("delete must be refused by trigger");
    let db_error = error.as_db_error().expect("postgres db error");
    assert!(
        db_error
            .message()
            .contains("operation definitions are immutable"),
        "unexpected trigger message: {}",
        db_error.message()
    );
    drop(tx);

    assert_eq!(
        stores
            .get_operation_definition("ns", "review", 1)
            .await
            .expect("read back"),
        Some(original)
    );

    drop(stores);
    drop_schema(&mut raw).await;
}

#[tokio::test]
async fn operation_definitions_refuse_truncate_by_trigger() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("versions_no_trunc");
    let writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open read-write");
    let stores = PostgresStores::new(writer);

    let original = sample_definition("ns", "review", 1, "operation_type");
    stores
        .insert_operation_definition(&original)
        .await
        .expect("insert");

    let mut raw = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open raw");
    let tx = raw
        .write_transaction("test_refuse_truncate")
        .await
        .expect("write tx");
    let error = tx
        .batch_execute(&format!("TRUNCATE \"{schema}\".operation_definitions"))
        .await
        .expect_err("truncate must be refused by trigger");
    let db_error = error.as_db_error().expect("postgres db error");
    assert!(
        db_error
            .message()
            .contains("operation definitions are immutable"),
        "unexpected trigger message: {}",
        db_error.message()
    );
    drop(tx);

    assert_eq!(
        stores
            .get_operation_definition("ns", "review", 1)
            .await
            .expect("read back"),
        Some(original)
    );

    drop(stores);
    drop_schema(&mut raw).await;
}

#[tokio::test]
async fn operation_definitions_refuse_kind_change_across_versions_by_trigger() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("versions_one_kind");
    let writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open read-write");
    let stores = PostgresStores::new(writer);

    let v1 = sample_definition("ns", "review", 1, "operation_type");
    stores
        .insert_operation_definition(&v1)
        .await
        .expect("insert v1");

    let wrong_kind = sample_definition("ns", "review", 2, "step_type");
    match stores.insert_operation_definition(&wrong_kind).await {
        Err(StorageError::Conflict { message, .. }) => {
            assert!(
                message.contains("an operation definition id keeps one kind"),
                "unexpected conflict message: {message}"
            );
        }
        other => panic!("expected Conflict from one_kind trigger, got {other:?}"),
    }

    assert_eq!(
        stores
            .list_operation_definition_versions("ns", "review")
            .await
            .expect("list"),
        vec![v1]
    );

    drop(stores);
    let mut cleanup = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("cleanup open");
    drop_schema(&mut cleanup).await;
}

#[tokio::test]
async fn operation_definitions_enforce_check_constraints() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("versions_checks");
    let writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open read-write");
    let stores = PostgresStores::new(writer);

    let mut zero_version = sample_definition("ns", "review", 0, "operation_type");
    zero_version.created_at_us = 1;
    let bad_kind = sample_definition("ns", "review", 1, "invalid_kind");
    let empty_namespace = sample_definition("", "review", 1, "operation_type");
    let mut negative_time = sample_definition("ns", "review", 1, "operation_type");
    negative_time.created_at_us = -1;

    for invalid in [zero_version, bad_kind, empty_namespace, negative_time] {
        match stores.insert_operation_definition(&invalid).await {
            Err(StorageError::InvalidInput { operation, .. }) => {
                assert_eq!(operation, "insert_operation_definition");
            }
            other => panic!("expected InvalidInput for {invalid:?}, got {other:?}"),
        }
    }

    drop(stores);
    let mut cleanup = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("cleanup open");
    drop_schema(&mut cleanup).await;
}
