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

#[tokio::test]
async fn entity_writes_upsert_replace_and_delete_on_postgres() {
    use khive_storage::{BatchWriteErrorClass, DeleteMode, Entity};

    let Some(url) = live_url() else { return };
    let schema = fresh_schema("entity_writes");
    let writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open read-write");
    let stores = PostgresStores::new(writer);

    // 1. Fresh upsert preserves id, timestamps, properties, tags, and starts at version 1.
    let id = Uuid::new_v4();
    let entity = Entity::minimal(id, "ns", "concept", "Alpha", 100, 200)
        .with_entity_type(Some("term"))
        .with_description("first")
        .with_properties(serde_json::json!({"rank": 1}))
        .with_tags(vec!["t1".to_owned(), "t2".to_owned()]);
    stores.upsert_entity(entity.clone()).await.expect("upsert");

    let fetched = stores
        .get_entity(id)
        .await
        .expect("get")
        .expect("inserted entity");
    assert_eq!(fetched.id, id);
    assert_eq!(fetched.name, "Alpha");
    assert_eq!(fetched.entity_type.as_deref(), Some("term"));
    assert_eq!(fetched.description.as_deref(), Some("first"));
    assert_eq!(fetched.properties, Some(serde_json::json!({"rank": 1})));
    assert_eq!(fetched.tags, vec!["t1".to_owned(), "t2".to_owned()]);
    assert_eq!(
        (fetched.created_at, fetched.updated_at, fetched.version),
        (100, 200, 1)
    );

    // 2. Conflict upsert updates fields and advances version to 2 even with stale incoming version.
    let mut updated = entity.clone();
    updated.name = "Alpha v2".to_owned();
    updated.updated_at = 250;
    stores.upsert_entity(updated).await.expect("upsert update");
    let fetched = stores.get_entity(id).await.expect("get").expect("updated");
    assert_eq!(fetched.name, "Alpha v2");
    assert_eq!(
        (fetched.created_at, fetched.updated_at, fetched.version),
        (100, 250, 2)
    );

    // 3. insert_entity_if_absent returns false on collision without mutating, true on fresh row.
    assert!(!stores
        .insert_entity_if_absent(entity.clone())
        .await
        .expect("conditional collision"));
    let still = stores
        .get_entity(id)
        .await
        .expect("get")
        .expect("unchanged");
    assert_eq!((still.name.as_str(), still.version), ("Alpha v2", 2));

    let fresh_id = Uuid::new_v4();
    let fresh = Entity::minimal(fresh_id, "ns", "concept", "Fresh", 300, 300);
    assert!(stores
        .insert_entity_if_absent(fresh.clone())
        .await
        .expect("conditional insert"));
    assert_eq!(
        stores
            .get_entity(fresh_id)
            .await
            .expect("get")
            .expect("fresh")
            .version,
        1
    );

    // 4. replace_entity_if_unchanged succeeds on matching snapshot and refuses stale/non-advancing.
    let mut cas = still.clone();
    cas.name = "CAS winner".to_owned();
    cas.updated_at = 250; // Equal updated_at must fail.
    assert!(!stores
        .replace_entity_if_unchanged(cas.clone(), still.updated_at, still.deleted_at)
        .await
        .expect("non-advancing CAS"));
    cas.updated_at = 260;
    assert!(stores
        .replace_entity_if_unchanged(cas.clone(), still.updated_at, still.deleted_at)
        .await
        .expect("matching CAS"));
    let after_cas = stores
        .get_entity(id)
        .await
        .expect("get")
        .expect("after cas");
    assert_eq!(
        (
            after_cas.name.as_str(),
            after_cas.updated_at,
            after_cas.version
        ),
        ("CAS winner", 260, 3)
    );
    // Replaying the same CAS with stale snapshot returns false.
    assert!(!stores
        .replace_entity_if_unchanged(cas, still.updated_at, still.deleted_at)
        .await
        .expect("stale CAS"));

    // 5. upsert_entities records per-item failure via savepoint without rolling back valid rows.
    let mut raw = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("raw open");
    {
        let tx = raw.write_transaction("seed_key").await.expect("tx");
        tx.batch_execute(&format!(
            "INSERT INTO \"{schema}\".entity_keys (namespace, kind, key, entity_id, created_at) \
             VALUES ('ns', 'concept', 'k-guard', '{fresh_id}', 301)"
        ))
        .await
        .expect("insert key");
        tx.commit().await.expect("commit key");
    }
    let batch_good_id = Uuid::new_v4();
    let batch_good = Entity::minimal(batch_good_id, "ns", "concept", "Good", 400, 400);
    let mut batch_bad = fresh.clone();
    batch_bad.kind = "document".to_owned(); // Violates entity_keys_kind_guard trigger.
    let summary = stores
        .upsert_entities(vec![batch_good, batch_bad])
        .await
        .expect("batch upsert");
    assert_eq!(
        (summary.attempted, summary.affected, summary.failed),
        (2, 1, 1)
    );
    assert_eq!(
        summary.errors.first().map(|err| err.class),
        Some(BatchWriteErrorClass::Constraint)
    );
    assert!(stores
        .get_entity(batch_good_id)
        .await
        .expect("get good")
        .is_some());

    // 6. Soft delete sets deleted_at, bumps version once, and is idempotent on repeat.
    assert!(stores
        .delete_entity(id, DeleteMode::Soft)
        .await
        .expect("soft delete"));
    assert!(stores.get_entity(id).await.expect("get").is_none());
    let deleted = stores
        .get_entity_including_deleted(id)
        .await
        .expect("get incl deleted")
        .expect("tombstone");
    assert!(deleted.deleted_at.is_some());
    assert_eq!(deleted.version, 4);
    assert!(!stores
        .delete_entity(id, DeleteMode::Soft)
        .await
        .expect("repeat soft delete"));
    assert_eq!(
        stores
            .get_entity_including_deleted(id)
            .await
            .expect("get")
            .expect("tombstone")
            .version,
        4
    );

    // 7. Hard delete removes the row (even when tombstoned) and returns false on repeat.
    assert!(stores
        .delete_entity(id, DeleteMode::Hard)
        .await
        .expect("hard delete"));
    assert!(stores
        .get_entity_including_deleted(id)
        .await
        .expect("get")
        .is_none());
    assert!(!stores
        .delete_entity(id, DeleteMode::Hard)
        .await
        .expect("repeat hard delete"));

    // 8. Read-only store refuses writes by name.
    let ro = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
            .await
            .expect("open ro"),
    );
    match ro.upsert_entity(entity).await {
        Err(StorageError::Unsupported { operation, .. }) => assert_eq!(operation, "upsert_entity"),
        other => panic!("expected read-only refusal, got {other:?}"),
    }

    drop(ro);
    drop(stores);
    drop_schema(&mut raw).await;
}

#[tokio::test]
async fn note_writes_upsert_patch_key_and_delete_on_postgres() {
    use khive_storage::note::NoteKeyAssignOutcome;
    use khive_storage::{BatchWriteErrorClass, DeleteMode, Note, NoteStore};

    let Some(url) = live_url() else { return };
    let schema = fresh_schema("note_writes");
    let writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open read-write");
    let stores = PostgresStores::new(writer);
    let mut raw = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("raw open");
    let s = format!("\"{schema}\"");

    // 1. Fresh upsert preserves id, timestamps, key, due_source, strict_due_key, version 1.
    let id = Uuid::new_v4();
    let mut note = Note::new("ns", "observation", "body v1").with_name("First");
    note.id = id;
    note.created_at = 1000;
    note.updated_at = 2000;
    note.salience = Some(0.75);
    note.decay_factor = Some(0.1);
    note.expires_at = Some(9000);
    note.key = Some("immutable-k".to_owned());
    note.properties = Some(serde_json::json!({
        "next_attempt_at": "2026-12-11T10:00:00Z",
        "score": 42
    }));
    stores.upsert_note(note.clone()).await.expect("upsert note");

    {
        let tx = raw.read_transaction().await.expect("read");
        let rows = tx
            .query_typed(
                &format!(
                    "SELECT namespace, kind, status, name, content, created_at, updated_at, \
                            key, version, due_source, length(strict_due_key) \
                     FROM {s}.notes WHERE id = '{id}'"
                ),
                &[],
            )
            .await
            .expect("select note");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get::<_, String>(0), "ns");
        assert_eq!(rows[0].get::<_, String>(1), "observation");
        assert_eq!(rows[0].get::<_, String>(2), "active");
        assert_eq!(
            rows[0].get::<_, Option<String>>(3).as_deref(),
            Some("First")
        );
        assert_eq!(rows[0].get::<_, String>(4), "body v1");
        assert_eq!(rows[0].get::<_, i64>(5), 1000);
        assert_eq!(rows[0].get::<_, i64>(6), 2000);
        assert_eq!(
            rows[0].get::<_, Option<String>>(7).as_deref(),
            Some("immutable-k")
        );
        assert_eq!(rows[0].get::<_, i64>(8), 1);
        assert_eq!(
            rows[0].get::<_, Option<String>>(9).as_deref(),
            Some("2026-12-11T10:00:00Z")
        );
        assert_eq!(rows[0].get::<_, Option<i32>>(10), Some(12));
        tx.commit().await.expect("commit");
    }

    // 2. Conflict upsert preserves created_at and key, updates content, advances version to 2.
    let mut updated = note.clone();
    updated.content = "body v2".to_owned();
    updated.created_at = 9999; // Must be ignored on conflict update.
    updated.updated_at = 2500;
    updated.key = Some("attempted-key-change".to_owned()); // Must be ignored.
    stores.upsert_note(updated).await.expect("upsert update");
    {
        let tx = raw.read_transaction().await.expect("read");
        let rows = tx
            .query_typed(
                &format!(
                    "SELECT content, created_at, updated_at, key, version \
                     FROM {s}.notes WHERE id = '{id}'"
                ),
                &[],
            )
            .await
            .expect("select updated");
        assert_eq!(rows[0].get::<_, String>(0), "body v2");
        assert_eq!(rows[0].get::<_, i64>(1), 1000);
        assert_eq!(rows[0].get::<_, i64>(2), 2500);
        assert_eq!(
            rows[0].get::<_, Option<String>>(3).as_deref(),
            Some("immutable-k")
        );
        assert_eq!(rows[0].get::<_, i64>(4), 2);
        tx.commit().await.expect("commit");
    }

    // 3. insert_note_if_absent returns false on collision and true on fresh note.
    assert!(!stores
        .insert_note_if_absent(note.clone())
        .await
        .expect("collision"));
    let second_id = Uuid::new_v4();
    let mut second = Note::new("ns", "observation", "second");
    second.id = second_id;
    second.created_at = 3000;
    second.updated_at = 3000;
    assert!(stores
        .insert_note_if_absent(second.clone())
        .await
        .expect("fresh insert"));

    // 4. replace_note_if_unchanged enforces snapshot & advancing updated_at.
    let mut cas = second.clone();
    cas.content = "cas v2".to_owned();
    cas.updated_at = 3000; // Non-advancing must fail.
    assert!(!stores
        .replace_note_if_unchanged(cas.clone(), 3000, None)
        .await
        .expect("non-advancing cas"));
    cas.updated_at = 3100;
    assert!(stores
        .replace_note_if_unchanged(cas.clone(), 3000, None)
        .await
        .expect("matching cas"));
    assert!(!stores
        .replace_note_if_unchanged(cas, 3000, None)
        .await
        .expect("stale cas"));
    assert_eq!(
        count(
            &mut raw,
            &format!("SELECT version FROM {s}.notes WHERE id = '{second_id}'")
        )
        .await,
        2
    );

    // 5. assign_note_key_if_unset covers Assigned, AlreadyKeyed, KeyTaken, NotFound.
    assert_eq!(
        stores
            .assign_note_key_if_unset(second_id, "immutable-k", "ns")
            .await
            .expect("key taken"),
        NoteKeyAssignOutcome::KeyTaken
    );
    assert_eq!(
        stores
            .assign_note_key_if_unset(second_id, "second-k", "ns")
            .await
            .expect("assigned"),
        NoteKeyAssignOutcome::Assigned
    );
    assert_eq!(
        stores
            .assign_note_key_if_unset(second_id, "other-k", "ns")
            .await
            .expect("already keyed"),
        NoteKeyAssignOutcome::AlreadyKeyed {
            existing: "second-k".to_owned()
        }
    );
    assert_eq!(
        stores
            .assign_note_key_if_unset(Uuid::new_v4(), "missing-k", "ns")
            .await
            .expect("not found"),
        NoteKeyAssignOutcome::NotFound
    );

    // 6. update_note_properties & set_note_property.
    assert!(stores
        .set_note_property(second_id, "a.b", serde_json::json!(null), 3200)
        .await
        .expect("set null prop on NULL properties"));
    assert!(stores
        .set_note_property(
            second_id,
            "next_attempt_at",
            serde_json::json!("2026-12-12T00:00:00Z"),
            3300
        )
        .await
        .expect("set due prop"));
    {
        let tx = raw.read_transaction().await.expect("read");
        let rows = tx
            .query_typed(
                &format!(
                    "SELECT properties, due_source, updated_at FROM {s}.notes WHERE id = '{second_id}'"
                ),
                &[],
            )
            .await
            .expect("select props");
        let props: serde_json::Value =
            serde_json::from_str(&rows[0].get::<_, String>(0)).expect("json");
        assert_eq!(
            props,
            serde_json::json!({"a.b": null, "next_attempt_at": "2026-12-12T00:00:00Z"})
        );
        assert_eq!(
            rows[0].get::<_, Option<String>>(1).as_deref(),
            Some("2026-12-12T00:00:00Z")
        );
        assert_eq!(rows[0].get::<_, i64>(2), 3300);
        tx.commit().await.expect("commit");
    }
    match stores
        .set_note_property(second_id, "bad\0key", serde_json::json!(1), 3400)
        .await
    {
        Err(StorageError::InvalidInput { operation, .. }) => {
            assert_eq!(operation, "set_note_property")
        }
        other => panic!("expected InvalidInput for NUL key, got {other:?}"),
    }
    // Non-object properties must return false from set_note_property.
    assert!(stores
        .update_note_properties(second_id, Some(serde_json::json!([1, 2])), 3500)
        .await
        .expect("set array properties"));
    assert!(!stores
        .set_note_property(second_id, "x", serde_json::json!(true), 3600)
        .await
        .expect("non-object returns false"));

    // 7. upsert_notes partial-failure batch via savepoint.
    let batch_good = Note::new("ns", "observation", "batch ok");
    let batch_good_id = batch_good.id;
    let mut batch_dup_key = Note::new("ns", "observation", "dup key");
    batch_dup_key.key = Some("immutable-k".to_owned());
    let summary = stores
        .upsert_notes(vec![batch_good, batch_dup_key])
        .await
        .expect("batch upsert notes");
    assert_eq!(
        (summary.attempted, summary.affected, summary.failed),
        (2, 1, 1)
    );
    assert_eq!(
        summary.errors.first().map(|err| err.class),
        Some(BatchWriteErrorClass::Constraint)
    );
    assert_eq!(
        count(
            &mut raw,
            &format!("SELECT count(*) FROM {s}.notes WHERE id = '{batch_good_id}'")
        )
        .await,
        1
    );

    // 8. try_insert_note dedups on external_id and errors on PK collision.
    let mut ext1 = Note::new("ns", "message", "hello");
    ext1.properties = Some(serde_json::json!({
        "external_id": "ext-1",
        "channel_kind": "email",
        "channel_slug": "inbox"
    }));
    let ext1_id = ext1.id;
    assert!(stores.try_insert_note(ext1).await.expect("first ext"));
    let mut ext2 = Note::new("ns", "message", "hello again");
    ext2.properties = Some(serde_json::json!({
        "external_id": "ext-1",
        "channel_kind": "email",
        "channel_slug": "inbox"
    }));
    assert!(!stores.try_insert_note(ext2).await.expect("dedup ext"));
    // Duplicate PK without matching external_id must error, not return Ok(false).
    let mut pk_collision = Note::new("ns", "observation", "pk clash");
    pk_collision.id = ext1_id;
    assert!(stores.try_insert_note(pk_collision).await.is_err());

    // 9. Soft delete and hard delete.
    assert!(stores
        .delete_note(id, DeleteMode::Soft)
        .await
        .expect("soft delete note"));
    assert!(!stores
        .delete_note(id, DeleteMode::Soft)
        .await
        .expect("repeat soft delete note"));
    assert!(!stores
        .update_note_properties(id, Some(serde_json::json!({"a": 1})), 4000)
        .await
        .expect("update deleted note properties returns false"));
    {
        let tx = raw.read_transaction().await.expect("read");
        let rows = tx
            .query_typed(
                &format!("SELECT status, deleted_at, version FROM {s}.notes WHERE id = '{id}'"),
                &[],
            )
            .await
            .expect("select deleted");
        assert_eq!(rows[0].get::<_, String>(0), "deleted");
        assert!(rows[0].get::<_, Option<i64>>(1).is_some());
        assert_eq!(rows[0].get::<_, i64>(2), 3);
        tx.commit().await.expect("commit");
    }
    assert!(stores
        .delete_note(id, DeleteMode::Hard)
        .await
        .expect("hard delete note"));
    assert!(!stores
        .delete_note(id, DeleteMode::Hard)
        .await
        .expect("repeat hard delete note"));
    assert_eq!(
        count(
            &mut raw,
            &format!("SELECT count(*) FROM {s}.notes WHERE id = '{id}'")
        )
        .await,
        0
    );

    drop(stores);
    drop_schema(&mut raw).await;
}

#[tokio::test]
async fn graph_edge_writes_upsert_replace_delete_and_purge_on_postgres() {
    use chrono::{TimeZone, Utc};
    use khive_storage::{DeleteMode, Edge, EdgeRelation, GraphStore, LinkId};

    let Some(url) = live_url() else { return };
    let schema = fresh_schema("graph_writes");
    let writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open read-write");
    let stores = PostgresStores::new(writer);
    let mut raw = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("raw open");
    let s = format!("\"{schema}\"");

    let n1 = Uuid::from_u128(10);
    let n2 = Uuid::from_u128(20);
    let n3 = Uuid::from_u128(30);
    let t1 = Utc.timestamp_micros(1_000_000).unwrap();
    let t2 = Utc.timestamp_micros(2_000_000).unwrap();
    let t3 = Utc.timestamp_micros(3_000_000).unwrap();

    // 1. Fresh upsert preserves id, timestamps, weight, metadata, target_backend.
    let e1_id = LinkId::from(Uuid::new_v4());
    let e1 = Edge {
        id: e1_id,
        namespace: "ns".to_owned(),
        source_id: n1,
        target_id: n2,
        relation: EdgeRelation::Supports,
        weight: 0.8,
        created_at: t1,
        updated_at: t1,
        deleted_at: None,
        metadata: Some(serde_json::json!({"note": "initial"})),
        target_backend: Some("local".to_owned()),
    };
    stores.upsert_edge(e1.clone()).await.expect("upsert edge");

    // 2. Natural-key conflict updates weight/metadata while preserving original id and created_at.
    let mut e1_nk = e1.clone();
    e1_nk.id = LinkId::from(Uuid::new_v4());
    e1_nk.weight = 0.9;
    e1_nk.created_at = t2;
    e1_nk.updated_at = t2;
    e1_nk.metadata = Some(serde_json::json!({"note": "nk-update"}));
    stores
        .upsert_edge(e1_nk)
        .await
        .expect("upsert edge natural key");
    {
        let tx = raw.read_transaction().await.expect("read");
        let rows = tx
            .query_typed(
                &format!(
                    "SELECT id, weight, created_at, updated_at, metadata \
                     FROM {s}.graph_edges WHERE namespace = 'ns' AND source_id = '{n1}'"
                ),
                &[],
            )
            .await
            .expect("select edge");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get::<_, String>(0), Uuid::from(e1_id).to_string());
        assert_eq!(rows[0].get::<_, f64>(1), 0.9);
        assert_eq!(rows[0].get::<_, i64>(2), 1_000_000);
        assert_eq!(rows[0].get::<_, i64>(3), 2_000_000);
        assert_eq!(
            rows[0].get::<_, Option<String>>(4).as_deref(),
            Some(r#"{"note":"nk-update"}"#)
        );
        tx.commit().await.expect("commit");
    }

    // 3. Symmetric relation canonicalizes endpoints (n2 > n1 becomes n1 -> n2).
    let sym_id = LinkId::from(Uuid::new_v4());
    let sym = Edge {
        id: sym_id,
        namespace: "ns".to_owned(),
        source_id: n2,
        target_id: n1,
        relation: EdgeRelation::CompetesWith,
        weight: 0.5,
        created_at: t1,
        updated_at: t1,
        deleted_at: None,
        metadata: None,
        target_backend: None,
    };
    assert!(stores
        .insert_edge_if_absent(sym.clone())
        .await
        .expect("insert symmetric"));
    // Reversed natural key collides and returns false.
    let mut sym_rev = sym.clone();
    sym_rev.id = LinkId::from(Uuid::new_v4());
    sym_rev.source_id = n1;
    sym_rev.target_id = n2;
    assert!(!stores
        .insert_edge_if_absent(sym_rev)
        .await
        .expect("symmetric collision"));
    {
        let tx = raw.read_transaction().await.expect("read");
        let rows = tx
            .query_typed(
                &format!(
                    "SELECT source_id, target_id FROM {s}.graph_edges WHERE id = '{}'",
                    Uuid::from(sym_id)
                ),
                &[],
            )
            .await
            .expect("select sym");
        assert_eq!(rows[0].get::<_, String>(0), n1.to_string());
        assert_eq!(rows[0].get::<_, String>(1), n2.to_string());
        tx.commit().await.expect("commit");
    }

    // 4. replace_edge_if_unchanged enforces snapshot and strictly advancing updated_at.
    let mut cas = sym.clone();
    cas.weight = 0.7;
    cas.updated_at = t1; // Non-advancing must fail.
    assert!(!stores
        .replace_edge_if_unchanged(cas.clone(), t1, None)
        .await
        .expect("non-advancing cas"));
    cas.updated_at = t2;
    assert!(stores
        .replace_edge_if_unchanged(cas.clone(), t1, None)
        .await
        .expect("matching cas"));
    assert!(!stores
        .replace_edge_if_unchanged(cas, t1, None)
        .await
        .expect("stale cas"));

    // 5. Soft delete prevents silent resurrection on upsert_edge and rolls back upsert_edges batch.
    assert!(stores
        .delete_edge(e1_id, DeleteMode::Soft)
        .await
        .expect("soft delete edge"));
    assert!(!stores
        .delete_edge(e1_id, DeleteMode::Soft)
        .await
        .expect("repeat soft delete edge"));
    match stores.upsert_edge(e1.clone()).await {
        Err(StorageError::Conflict {
            operation, message, ..
        }) => {
            assert_eq!(operation, "upsert_edge");
            assert!(message.contains("resurrection"), "{message}");
        }
        other => panic!("expected resurrection conflict, got {other:?}"),
    }

    let atomic_probe_id = LinkId::from(Uuid::new_v4());
    let atomic_probe = Edge {
        id: atomic_probe_id,
        namespace: "ns".to_owned(),
        source_id: n2,
        target_id: n3,
        relation: EdgeRelation::DerivedFrom,
        weight: 1.0,
        created_at: t2,
        updated_at: t2,
        deleted_at: None,
        metadata: None,
        target_backend: None,
    };
    // Batch with valid edge + tombstoned edge must roll back the valid edge too.
    assert!(stores
        .upsert_edges(vec![atomic_probe.clone(), e1.clone()])
        .await
        .is_err());
    assert_eq!(
        count(
            &mut raw,
            &format!(
                "SELECT count(*) FROM {s}.graph_edges WHERE id = '{}'",
                Uuid::from(atomic_probe_id)
            )
        )
        .await,
        0
    );

    // Valid batch commits all edges.
    let self_loop = Edge {
        id: LinkId::from(Uuid::new_v4()),
        namespace: "other_ns".to_owned(),
        source_id: n1,
        target_id: n1,
        relation: EdgeRelation::Supersedes,
        weight: 0.4,
        created_at: t3,
        updated_at: t3,
        deleted_at: None,
        metadata: None,
        target_backend: None,
    };
    let summary = stores
        .upsert_edges(vec![atomic_probe, self_loop])
        .await
        .expect("batch upsert edges");
    assert_eq!(
        (summary.attempted, summary.affected, summary.failed),
        (2, 2, 0)
    );

    // 6. purge_incident_edges deletes live, soft-deleted, self-loop, and cross-namespace edges
    // touching n1 (e1, sym, self_loop = 3), leaving atomic_probe (n2 -> n3) intact.
    let purged = stores.purge_incident_edges(n1).await.expect("purge");
    assert_eq!(purged, 3);
    assert_eq!(
        count(&mut raw, &format!("SELECT count(*) FROM {s}.graph_edges")).await,
        1
    );

    // 7. Hard delete removes the remaining edge and returns false on repeat.
    assert!(stores
        .delete_edge(atomic_probe_id, DeleteMode::Hard)
        .await
        .expect("hard delete"));
    assert!(!stores
        .delete_edge(atomic_probe_id, DeleteMode::Hard)
        .await
        .expect("repeat hard delete"));

    drop(stores);
    drop_schema(&mut raw).await;
}

#[tokio::test]
async fn event_appends_preserve_fields_and_observations_on_postgres() {
    use khive_storage::{Event, EventOutcome, EventStore, SubstrateKind};
    use khive_types::{EventKind, RefResolution};

    let Some(url) = live_url() else { return };
    let schema = fresh_schema("event_writes");
    let writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open read-write");
    let stores = PostgresStores::new(writer);
    let mut raw = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("raw open");
    let s = format!("\"{schema}\"");

    // 1. append_event preserves every field and writes derived event_observations.
    let event_id = Uuid::new_v4();
    let src = Uuid::new_v4();
    let tgt = Uuid::new_v4();
    let edge_id = Uuid::new_v4();
    let session_id = Uuid::new_v4();
    let agg_id = Uuid::new_v4();
    let mut link_event = Event::new(
        "ns",
        "link",
        EventKind::LinkCreated,
        SubstrateKind::Entity,
        "actor-1",
    )
    .with_outcome(EventOutcome::Success)
    .with_payload(serde_json::json!({
        "source_id": src.to_string(),
        "target_id": tgt.to_string(),
        "source_kind": "entity",
        "target_kind": "note"
    }))
    .with_payload_schema_version(2)
    .with_profile_state_version(7)
    .with_duration_us(420)
    .with_target(edge_id)
    .with_session_id(session_id)
    .with_aggregate("graph", agg_id);
    link_event.id = event_id;
    link_event.created_at = 55_000;
    link_event.op_index = Some(3);
    link_event.ref_resolution = Some(RefResolution::Resolved);

    stores
        .append_event(link_event.clone())
        .await
        .expect("append event");

    {
        let tx = raw.read_transaction().await.expect("read");
        let rows = tx
            .query_typed(
                &format!(
                    "SELECT namespace, verb, substrate, actor, kind, outcome, \
                            payload_schema_version, profile_state_version, duration_us, \
                            target_id, session_id, aggregate_kind, aggregate_id, created_at, \
                            op_index, ref_resolution \
                     FROM {s}.events WHERE id = '{event_id}'"
                ),
                &[],
            )
            .await
            .expect("select event");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get::<_, String>(0), "ns");
        assert_eq!(rows[0].get::<_, String>(1), "link");
        assert_eq!(rows[0].get::<_, String>(2), "entity");
        assert_eq!(rows[0].get::<_, String>(3), "actor-1");
        assert_eq!(rows[0].get::<_, String>(4), "link_created");
        assert_eq!(rows[0].get::<_, String>(5), "success");
        assert_eq!(rows[0].get::<_, i64>(6), 2);
        assert_eq!(rows[0].get::<_, Option<i64>>(7), Some(7));
        assert_eq!(rows[0].get::<_, i64>(8), 420);
        assert_eq!(
            rows[0].get::<_, Option<String>>(9).as_deref(),
            Some(edge_id.to_string().as_str())
        );
        assert_eq!(
            rows[0].get::<_, Option<String>>(10).as_deref(),
            Some(session_id.to_string().as_str())
        );
        assert_eq!(
            rows[0].get::<_, Option<String>>(11).as_deref(),
            Some("graph")
        );
        assert_eq!(
            rows[0].get::<_, Option<String>>(12).as_deref(),
            Some(agg_id.to_string().as_str())
        );
        assert_eq!(rows[0].get::<_, i64>(13), 55_000);
        assert_eq!(rows[0].get::<_, Option<i64>>(14), Some(3));
        assert_eq!(
            rows[0].get::<_, Option<String>>(15).as_deref(),
            Some("resolved")
        );

        let obs = tx
            .query_typed(
                &format!(
                    "SELECT entity_id, referent_kind, role, position \
                     FROM {s}.event_observations WHERE event_id = '{event_id}' \
                     ORDER BY role, position"
                ),
                &[],
            )
            .await
            .expect("select observations");
        assert_eq!(obs.len(), 3);
        assert_eq!(
            (
                obs[0].get::<_, String>(0),
                obs[0].get::<_, String>(1),
                obs[0].get::<_, String>(2),
                obs[0].get::<_, i64>(3)
            ),
            (src.to_string(), "entity".to_owned(), "target".to_owned(), 0)
        );
        assert_eq!(
            (
                obs[1].get::<_, String>(0),
                obs[1].get::<_, String>(1),
                obs[1].get::<_, String>(2),
                obs[1].get::<_, i64>(3)
            ),
            (tgt.to_string(), "note".to_owned(), "target".to_owned(), 1)
        );
        assert_eq!(
            (
                obs[2].get::<_, String>(0),
                obs[2].get::<_, String>(1),
                obs[2].get::<_, String>(2),
                obs[2].get::<_, i64>(3)
            ),
            (
                edge_id.to_string(),
                "edge".to_owned(),
                "target".to_owned(),
                2
            )
        );
        tx.commit().await.expect("commit");
    }

    // 2. Mismatched op_index / ref_resolution is refused before writing.
    let mut bad = Event::new(
        "ns",
        "create",
        EventKind::EntityCreated,
        SubstrateKind::Entity,
        "actor-1",
    );
    bad.op_index = Some(0);
    bad.ref_resolution = None;
    match stores.append_event(bad).await {
        Err(StorageError::InvalidInput { operation, .. }) => assert_eq!(operation, "append_event"),
        other => panic!("expected InvalidInput for half attribution, got {other:?}"),
    }

    // 3. append_events is atomic: duplicate id rolls back earlier rows in the same batch.
    let fresh_batch_event = Event::new(
        "ns",
        "create",
        EventKind::EntityCreated,
        SubstrateKind::Entity,
        "actor-1",
    )
    .with_target(src);
    let fresh_batch_id = fresh_batch_event.id;
    assert!(stores
        .append_events(vec![fresh_batch_event.clone(), link_event])
        .await
        .is_err());
    assert_eq!(
        count(
            &mut raw,
            &format!("SELECT count(*) FROM {s}.events WHERE id = '{fresh_batch_id}'")
        )
        .await,
        0
    );

    // 4. Valid batch commits every event and observation.
    let second_batch_event = Event::new(
        "ns",
        "search",
        EventKind::SearchExecuted,
        SubstrateKind::Note,
        "actor-2",
    )
    .with_payload(serde_json::json!({
        "result_kind": "note",
        "candidates": [tgt.to_string()],
        "selected": [tgt.to_string()]
    }));
    let second_batch_id = second_batch_event.id;
    let summary = stores
        .append_events(vec![fresh_batch_event, second_batch_event])
        .await
        .expect("append events batch");
    assert_eq!(
        (summary.attempted, summary.affected, summary.failed),
        (2, 2, 0)
    );
    assert_eq!(
        count(&mut raw, &format!("SELECT count(*) FROM {s}.events")).await,
        3
    );
    assert_eq!(
        count(
            &mut raw,
            &format!(
                "SELECT count(*) FROM {s}.event_observations WHERE event_id = '{second_batch_id}'"
            )
        )
        .await,
        2
    );

    drop(stores);
    drop_schema(&mut raw).await;
}

#[tokio::test]
async fn ndjson_export_and_import_round_trip_byte_identically_and_refuse_non_empty_schema() {
    use chrono::{TimeZone, Utc};
    use khive_db_postgres::{export_ndjson, import_ndjson, TransferSummary};
    use khive_storage::{
        DeleteMode, Edge, EdgeRelation, Entity, Event, EventOutcome, EventStore, GraphStore,
        LinkId, Note, NoteStore, SubstrateKind,
    };
    use khive_types::{EventKind, RefResolution};

    let Some(url) = live_url() else { return };
    let schema_a = fresh_schema("xfer_src");
    let schema_b = fresh_schema("xfer_dst");
    let schema_empty = fresh_schema("xfer_empty");

    let mut store_a = PostgresStore::open(&url, &schema_a, OpenMode::ReadWrite)
        .await
        .expect("open source");
    let mut store_b = PostgresStore::open(&url, &schema_b, OpenMode::ReadWrite)
        .await
        .expect("open dest");
    let mut store_empty = PostgresStore::open(&url, &schema_empty, OpenMode::ReadWrite)
        .await
        .expect("open empty");

    // Empty schema exports empty string and imports cleanly.
    let empty_export = export_ndjson(&mut store_empty).await.expect("empty export");
    assert!(empty_export.is_empty());
    let empty_summary = import_ndjson(&mut store_empty, &empty_export)
        .await
        .expect("empty import");
    assert_eq!(empty_summary, TransferSummary::default());

    let stores_a = PostgresStores::new(
        PostgresStore::open(&url, &schema_a, OpenMode::ReadWrite)
            .await
            .expect("stores a"),
    );

    // Populate a small graph covering every table, version > 1, tombstones, keys, aliases,
    // strict_due_key, and event observations.
    let e_live_id = Uuid::new_v4();
    let e_live = Entity::minimal(e_live_id, "ns", "concept", "Alpha", 100, 150)
        .with_entity_type(Some("term"))
        .with_description("live entity")
        .with_properties(serde_json::json!({"nested": {"x": 1}, "flag": true}))
        .with_tags(vec!["tag-a".to_owned(), "tag-b".to_owned()]);
    stores_a
        .upsert_entity(e_live.clone())
        .await
        .expect("insert live entity");
    let mut e_live_v2 = e_live.clone();
    e_live_v2.name = "Alpha v2".to_owned();
    e_live_v2.updated_at = 200;
    stores_a
        .upsert_entity(e_live_v2.clone())
        .await
        .expect("update live entity v2");
    let mut e_live_v3 = e_live_v2;
    e_live_v3.name = "Alpha v3".to_owned();
    e_live_v3.updated_at = 250;
    stores_a
        .upsert_entity(e_live_v3)
        .await
        .expect("update live entity v3");

    let e_dead_id = Uuid::new_v4();
    let e_dead = Entity::minimal(e_dead_id, "ns", "concept", "Gone", 10, 20);
    stores_a
        .upsert_entity(e_dead)
        .await
        .expect("insert dead entity");

    // Seed entity_keys, entity_aliases, and content_ref on schema_a.
    {
        let tx = store_a
            .write_transaction("seed_keys_aliases")
            .await
            .expect("tx");
        tx.batch_execute(&format!(
            "UPDATE \"{schema_a}\".entities SET content_ref = 'sha256:abc', version = 4 \
             WHERE id = '{e_live_id}';
             INSERT INTO \"{schema_a}\".entity_keys (namespace, kind, key, entity_id, created_at) \
             VALUES ('ns', 'concept', 'k-live', '{e_live_id}', 101), \
                    ('ns', 'concept', 'k-dead', '{e_dead_id}', 11);
             INSERT INTO \"{schema_a}\".entity_aliases (namespace, entity_id, alias, origin, created_at) \
             VALUES ('ns', '{e_live_id}', 'alpha', 'caller', 102), \
                    ('ns', '{e_live_id}', 'Alpha', 'rename', 201);"
        ))
        .await
        .expect("seed");
        tx.commit().await.expect("commit");
    }
    // Soft-delete e_dead so its key gains a non-null released_at and version advances to 2.
    assert!(stores_a
        .delete_entity(e_dead_id, DeleteMode::Soft)
        .await
        .expect("soft delete e_dead"));

    // Notes: one live (version 2 with key and strict_due_key) and one soft-deleted (version 2).
    let n_live_id = Uuid::new_v4();
    let mut n_live = Note::new("ns", "observation", "live note").with_name("Obs");
    n_live.id = n_live_id;
    n_live.created_at = 500;
    n_live.updated_at = 510;
    n_live.salience = Some(0.875);
    n_live.decay_factor = Some(0.25);
    n_live.expires_at = Some(9999);
    n_live.key = Some("nk-1".to_owned());
    n_live.properties = Some(serde_json::json!({
        "next_attempt_at": "2026-12-11T12:30:00Z",
        "kind": "demo"
    }));
    stores_a
        .upsert_note(n_live.clone())
        .await
        .expect("insert live note");
    assert!(stores_a
        .set_note_property(n_live_id, "reviewed", serde_json::json!(true), 520)
        .await
        .expect("patch note"));

    let n_dead_id = Uuid::new_v4();
    let mut n_dead = Note::new("ns", "observation", "deleted note");
    n_dead.id = n_dead_id;
    n_dead.created_at = 600;
    n_dead.updated_at = 600;
    stores_a
        .upsert_note(n_dead)
        .await
        .expect("insert dead note");
    assert!(stores_a
        .delete_note(n_dead_id, DeleteMode::Soft)
        .await
        .expect("soft delete note"));

    // Edges: one live and one soft-deleted.
    let t1 = Utc.timestamp_micros(700).unwrap();
    let t2 = Utc.timestamp_micros(750).unwrap();
    let edge_live_id = LinkId::from(Uuid::new_v4());
    let edge_live = Edge {
        id: edge_live_id,
        namespace: "ns".to_owned(),
        source_id: e_live_id,
        target_id: n_live_id,
        relation: EdgeRelation::Supports,
        weight: 0.625,
        created_at: t1,
        updated_at: t2,
        deleted_at: None,
        metadata: Some(serde_json::json!({"source": "graph"})),
        target_backend: Some("primary".to_owned()),
    };
    let edge_dead_id = LinkId::from(Uuid::new_v4());
    let edge_dead = Edge {
        id: edge_dead_id,
        namespace: "ns".to_owned(),
        source_id: e_dead_id,
        target_id: n_dead_id,
        relation: EdgeRelation::DerivedFrom,
        weight: 0.5,
        created_at: t1,
        updated_at: t1,
        deleted_at: None,
        metadata: None,
        target_backend: None,
    };
    stores_a
        .upsert_edges(vec![edge_live, edge_dead])
        .await
        .expect("upsert edges");
    assert!(stores_a
        .delete_edge(edge_dead_id, DeleteMode::Soft)
        .await
        .expect("soft delete edge"));

    // Events with observations and operation attribution.
    let mut ev1 = Event::new(
        "ns",
        "create",
        EventKind::EntityCreated,
        SubstrateKind::Entity,
        "tester",
    )
    .with_outcome(EventOutcome::Success)
    .with_target(e_live_id)
    .with_payload(serde_json::json!({"name": "Alpha"}));
    ev1.created_at = 800;
    ev1.op_index = Some(0);
    ev1.ref_resolution = Some(RefResolution::Literal);

    let mut ev2 = Event::new(
        "ns",
        "link",
        EventKind::LinkCreated,
        SubstrateKind::Entity,
        "tester",
    )
    .with_outcome(EventOutcome::Success)
    .with_target(Uuid::from(edge_live_id))
    .with_profile_state_version(3)
    .with_session_id(Uuid::new_v4())
    .with_aggregate("kg", e_live_id)
    .with_payload(serde_json::json!({
        "source_id": e_live_id.to_string(),
        "target_id": n_live_id.to_string(),
        "source_kind": "entity",
        "target_kind": "note"
    }));
    ev2.created_at = 810;
    stores_a
        .append_events(vec![ev1, ev2])
        .await
        .expect("append events");

    // Export from a read-only handle on schema_a.
    let mut ro_a = PostgresStore::open(&url, &schema_a, OpenMode::ReadOnly)
        .await
        .expect("open ro source");
    let export_a = export_ndjson(&mut ro_a).await.expect("export a");
    drop(ro_a);

    // Every line is valid JSON carrying a kind tag.
    let lines: Vec<&str> = export_a.lines().collect();
    assert_eq!(lines.len(), 12); // 2 entities + 2 keys + 2 aliases + 2 edges + 2 notes + 2 events
    for line in &lines {
        let value: serde_json::Value = serde_json::from_str(line).expect("valid JSON line");
        assert!(
            matches!(
                value["kind"].as_str(),
                Some("entity" | "key" | "alias" | "edge" | "note" | "event")
            ),
            "unexpected kind in {line}"
        );
    }

    // Import into empty schema_b and verify counts.
    let summary = import_ndjson(&mut store_b, &export_a)
        .await
        .expect("import b");
    assert_eq!(
        summary,
        TransferSummary {
            entities: 2,
            keys: 2,
            aliases: 2,
            edges: 2,
            notes: 2,
            events: 2,
            event_observations: 4,
        }
    );

    // Export schema_b and require byte-for-byte identity with export_a.
    let export_b = export_ndjson(&mut store_b).await.expect("export b");
    assert_eq!(
        export_a, export_b,
        "round-trip NDJSON must be byte-identical"
    );

    // Verify read-back on schema_b via served entity reads and plain SQL.
    let stores_b = PostgresStores::new(
        PostgresStore::open(&url, &schema_b, OpenMode::ReadOnly)
            .await
            .expect("ro b"),
    );
    let restored_live = stores_b
        .get_entity(e_live_id)
        .await
        .expect("get live")
        .expect("restored live");
    assert_eq!(restored_live.version, 4);
    assert_eq!(restored_live.content_ref.as_deref(), Some("sha256:abc"));
    assert_eq!(restored_live.aliases.len(), 2);
    let restored_dead = stores_b
        .get_entity_including_deleted(e_dead_id)
        .await
        .expect("get dead")
        .expect("restored dead");
    assert_eq!(restored_dead.version, 2);
    assert!(restored_dead.deleted_at.is_some());

    // Plain SQL read-back for released key, note version + strict_due_key, and observations.
    assert_eq!(
        count(
            &mut store_b,
            &format!(
                "SELECT count(*) FROM \"{schema_b}\".entity_keys \
                 WHERE entity_id = '{e_dead_id}' AND released_at IS NOT NULL"
            )
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &mut store_b,
            &format!("SELECT version FROM \"{schema_b}\".notes WHERE id = '{n_live_id}'")
        )
        .await,
        2
    );
    assert_eq!(
        count(
            &mut store_b,
            &format!(
                "SELECT length(strict_due_key)::bigint FROM \"{schema_b}\".notes \
                 WHERE id = '{n_live_id}'"
            )
        )
        .await,
        12
    );
    assert_eq!(
        count(
            &mut store_b,
            &format!("SELECT count(*) FROM \"{schema_b}\".event_observations")
        )
        .await,
        4
    );

    // Refuses import into a non-empty schema.
    match import_ndjson(&mut store_b, &export_a).await {
        Err(StorageError::Conflict { operation, .. }) => assert_eq!(operation, "import_ndjson"),
        other => panic!("expected non-empty schema refusal, got {other:?}"),
    }

    // Refuses import on a read-only store.
    match stores_b.import_ndjson(&export_a).await {
        Err(StorageError::Unsupported { operation, .. }) => assert_eq!(operation, "import_ndjson"),
        other => panic!("expected read-only import refusal, got {other:?}"),
    }

    drop(stores_b);
    drop(stores_a);
    drop_schema(&mut store_empty).await;
    drop_schema(&mut store_b).await;
    drop_schema(&mut store_a).await;
}
