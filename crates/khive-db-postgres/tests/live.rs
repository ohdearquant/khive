//! The store against a live Postgres. These tests read the database URL from
//! `KHIVE_TEST_POSTGRES_URL`; without it they return at once, unless
//! `KHIVE_TEST_POSTGRES_REQUIRED=1` is set, which makes a missing URL fail every test so a
//! skipped run cannot pass. Each test works in a schema of its own and drops it at the end. The
//! role needs to create a schema and nothing more.

#![cfg(feature = "postgres")]

mod common;

use common::{count, drop_schema, fresh_schema, live_url, take_test_claim};
use khive_db_postgres::{
    OpenMode, PostgresStore, PostgresStores, LEDGER_TABLE, MIGRATIONS, WRITER_CLAIM_TABLE,
};
use khive_storage::{EntityAliasOrigin, EntityFilter, EntityStore, StorageError};
use uuid::Uuid;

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
             'event_observations', '{WRITER_CLAIM_TABLE}', 'attachments', '{LEDGER_TABLE}')"
        ),
    )
    .await;
    assert_eq!(tables, 13);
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

    assert_eq!(
        stores
            .count_entities("ns", EntityFilter::default())
            .await
            .expect("count"),
        1,
        "the count leaves the deleted entity out"
    );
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
    take_test_claim(&stores, "entity-writes", "holder").await;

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
    take_test_claim(&stores, "note-writes", "holder").await;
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
    take_test_claim(&stores, "graph-writes", "holder").await;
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
    take_test_claim(&stores, "event-writes", "holder").await;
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
    take_test_claim(&stores_a, "xfer-src", "holder").await;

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
            attachments: 0,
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

#[tokio::test]
async fn try_insert_note_deduplicates_concurrently_and_scopes_by_channel_and_liveness() {
    use std::sync::Arc;

    use khive_storage::{DeleteMode, Note, NoteStore};
    use tokio::sync::Barrier;
    use tokio_postgres::error::SqlState;

    const CONCURRENT_CALLERS: usize = 16;

    let Some(url) = live_url() else { return };
    let schema = fresh_schema("try_note_dedup");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open schema");
    let s = format!("\"{schema}\"");

    // 1. 16 concurrent callers with distinct ids and one identical key tuple:
    // exactly one returns Ok(true), fifteen return Ok(false), and one row exists.
    let mut handles = Vec::with_capacity(CONCURRENT_CALLERS);
    for idx in 0..CONCURRENT_CALLERS {
        let stores = PostgresStores::new(
            PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
                .await
                .expect("open concurrent writer"),
        );
        take_test_claim(
            &stores,
            &format!("try-note-race-{idx}"),
            &format!("holder-{idx}"),
        )
        .await;
        handles.push(stores);
    }
    let barrier = Arc::new(Barrier::new(CONCURRENT_CALLERS));
    let mut tasks = Vec::with_capacity(CONCURRENT_CALLERS);
    for (idx, stores) in handles.into_iter().enumerate() {
        let barrier = Arc::clone(&barrier);
        tasks.push(tokio::spawn(async move {
            let mut note = Note::new("ns", "message", format!("caller-{idx}"));
            note.properties = Some(serde_json::json!({
                "external_id": "race-ext-1",
                "channel_kind": "email",
                "channel_slug": "inbox"
            }));
            let id = note.id;
            barrier.wait().await;
            let result = stores.try_insert_note(note).await;
            (id, result)
        }));
    }

    let mut winners = Vec::new();
    let mut dedups = 0usize;
    let mut errors = Vec::new();
    for task in tasks {
        let (id, result) = task.await.expect("join try_insert_note task");
        match result {
            Ok(true) => winners.push(id),
            Ok(false) => dedups += 1,
            Err(error) => errors.push(format!("{id}: {error}")),
        }
    }
    assert!(errors.is_empty(), "unexpected race errors: {errors:?}");
    assert_eq!(winners.len(), 1, "exactly one caller must win");
    assert_eq!(
        dedups,
        CONCURRENT_CALLERS - 1,
        "every other caller must receive Ok(false)"
    );
    assert_eq!(
        count(&mut admin, &format!("SELECT count(*) FROM {s}.notes")).await,
        1
    );
    let winner_id = winners[0];

    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );
    take_test_claim(&stores, "try-note-seq", "holder").await;

    // 2. Same external_id under a different channel_slug (including case difference) inserts.
    let mut other_slug = Note::new("ns", "message", "other slug");
    other_slug.properties = Some(serde_json::json!({
        "external_id": "race-ext-1",
        "channel_kind": "email",
        "channel_slug": "archive"
    }));
    assert!(stores
        .try_insert_note(other_slug)
        .await
        .expect("different channel_slug inserts"));

    let mut upper_slug = Note::new("ns", "message", "case slug");
    upper_slug.properties = Some(serde_json::json!({
        "external_id": "race-ext-1",
        "channel_kind": "email",
        "channel_slug": "Inbox"
    }));
    assert!(stores
        .try_insert_note(upper_slug)
        .await
        .expect("case-distinct channel_slug inserts"));

    // 3. An empty external_id never deduplicates.
    let mut empty_one = Note::new("ns", "message", "empty 1");
    empty_one.properties = Some(serde_json::json!({
        "external_id": "",
        "channel_kind": "email",
        "channel_slug": "inbox"
    }));
    let mut empty_two = Note::new("ns", "message", "empty 2");
    empty_two.properties = Some(serde_json::json!({
        "external_id": "",
        "channel_kind": "email",
        "channel_slug": "inbox"
    }));
    assert!(stores
        .try_insert_note(empty_one)
        .await
        .expect("first empty external_id"));
    assert!(stores
        .try_insert_note(empty_two)
        .await
        .expect("second empty external_id must not dedup"));

    // 4. A soft-deleted holder does not block a new insert for the same key tuple.
    assert!(stores
        .delete_note(winner_id, DeleteMode::Soft)
        .await
        .expect("soft delete winner"));
    let mut replacement = Note::new("ns", "message", "replacement");
    replacement.properties = Some(serde_json::json!({
        "external_id": "race-ext-1",
        "channel_kind": "email",
        "channel_slug": "inbox"
    }));
    let replacement_id = replacement.id;
    assert!(stores
        .try_insert_note(replacement)
        .await
        .expect("insert after soft-deleted holder"));

    // 5. A duplicate note id stays an error (on notes_pkey) and never returns Ok(false),
    // whether or not the colliding note carries an external_id.
    for props in [
        None,
        Some(serde_json::json!({
            "external_id": "race-ext-1",
            "channel_kind": "email",
            "channel_slug": "other-channel"
        })),
        Some(serde_json::json!({
            "external_id": "race-ext-1",
            "channel_kind": "email",
            "channel_slug": "inbox"
        })),
    ] {
        let mut dup_pk = Note::new("ns", "message", "pk collision");
        dup_pk.id = replacement_id;
        dup_pk.properties = props;
        match stores.try_insert_note(dup_pk).await {
            Err(StorageError::Driver { source, .. }) => {
                let pg = source
                    .downcast_ref::<tokio_postgres::Error>()
                    .expect("tokio_postgres error");
                let db = pg.as_db_error().expect("database error");
                assert_eq!(*db.code(), SqlState::UNIQUE_VIOLATION);
                assert_eq!(db.constraint(), Some("notes_pkey"));
            }
            other => panic!("expected primary-key unique violation, got {other:?}"),
        }
    }

    drop(stores);
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn ndjson_import_preserves_high_entity_versions_in_one_insert_without_leaking_setting() {
    use khive_db_postgres::import_ndjson;
    use khive_storage::Entity;

    let Some(url) = live_url() else { return };
    let schema = fresh_schema("import_ver");
    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open schema");
    let mut other_store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open independent connection");
    let s = format!("\"{schema}\"");

    // 1. A record at version 0 is refused by the importer and by the trigger itself.
    let zero_id = Uuid::new_v4();
    let zero_ndjson = format!(
        "{}\n",
        serde_json::json!({
            "kind": "entity",
            "id": zero_id.to_string(),
            "namespace": "ns",
            "entity_kind": "concept",
            "entity_type": null,
            "name": "Zero",
            "description": null,
            "properties": null,
            "tags": [],
            "created_at": 10,
            "updated_at": 10,
            "version": 0,
            "deleted_at": null,
            "merged_into": null,
            "merge_event_id": null,
            "content_ref": null
        })
    );
    match import_ndjson(&mut store, &zero_ndjson).await {
        Err(StorageError::InvalidInput { operation, .. }) => {
            assert_eq!(operation, "import_ndjson")
        }
        other => panic!("expected InvalidInput for version 0, got {other:?}"),
    }
    {
        let tx = store
            .write_transaction("test_trigger_v0")
            .await
            .expect("tx");
        tx.batch_execute("SET LOCAL khive.import_versions = 'on'")
            .await
            .expect("set local");
        let outcome = tx
            .batch_execute(&format!(
                "INSERT INTO {s}.entities \
                   (id, namespace, kind, name, created_at, updated_at, version) \
                 VALUES ('{zero_id}', 'ns', 'concept', 'Zero', 10, 10, 0)"
            ))
            .await;
        assert!(
            outcome.is_err(),
            "entities_version_guard must refuse version 0 even during import"
        );
        drop(tx);
    }
    assert_eq!(
        count(&mut store, &format!("SELECT count(*) FROM {s}.entities")).await,
        0
    );

    // 2. A record at version 5000 arrives intact in one INSERT (ctid = (0,1)).
    let high_id = Uuid::new_v4();
    let high_ndjson = format!(
        "{}\n",
        serde_json::json!({
            "kind": "entity",
            "id": high_id.to_string(),
            "namespace": "ns",
            "entity_kind": "concept",
            "entity_type": "term",
            "name": "HighVersion",
            "description": "imported directly",
            "properties": {"v": 5000},
            "tags": ["imported"],
            "created_at": 100,
            "updated_at": 5000,
            "version": 5000,
            "deleted_at": null,
            "merged_into": null,
            "merge_event_id": null,
            "content_ref": null
        })
    );
    let summary = import_ndjson(&mut store, &high_ndjson)
        .await
        .expect("import version 5000");
    assert_eq!(summary.entities, 1);

    {
        let tx = store.read_transaction().await.expect("read");
        let rows = tx
            .query_typed(
                &format!("SELECT version, ctid::text FROM {s}.entities WHERE id = '{high_id}'"),
                &[],
            )
            .await
            .expect("select imported row");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get::<_, i64>(0), 5000);
        assert_eq!(
            rows[0].get::<_, String>(1),
            "(0,1)",
            "row must land in one INSERT without stepping UPDATEs"
        );
        tx.commit().await.expect("commit");
    }

    // 3. The transaction-local setting never leaks: an ordinary insert at version 2 is still
    // refused in a later transaction on the same connection and on a separate connection.
    for (label, conn) in [
        ("same connection after import", &mut store),
        ("separate connection", &mut other_store),
    ] {
        let probe_id = Uuid::new_v4();
        let tx = conn.write_transaction("test_v2_refused").await.expect("tx");
        let outcome = tx
            .batch_execute(&format!(
                "INSERT INTO {s}.entities \
                   (id, namespace, kind, name, created_at, updated_at, version) \
                 VALUES ('{probe_id}', 'ns', 'concept', 'Leaked', 1, 1, 2)"
            ))
            .await;
        assert!(
            outcome.is_err(),
            "ordinary insert at version 2 must be refused on {label}"
        );
        drop(tx);
    }

    // 4. Subsequent normal writes still advance version by exactly 1 (5000 -> 5001).
    let stores = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
    );
    take_test_claim(&stores, "import-versions", "holder").await;
    let loaded = stores
        .get_entity(high_id)
        .await
        .expect("get")
        .expect("imported entity");
    assert_eq!(loaded.version, 5000);
    let mut updated = Entity::minimal(high_id, "ns", "concept", "HighVersion+1", 100, 5001);
    updated.version = 5000;
    stores.upsert_entity(updated).await.expect("upsert 5001");
    assert_eq!(
        stores
            .get_entity(high_id)
            .await
            .expect("get")
            .expect("updated entity")
            .version,
        5001
    );

    drop(stores);
    drop(other_store);
    drop_schema(&mut store).await;
}

#[tokio::test]
async fn schema_at_migration_001_upgrades_to_005_on_reopen() {
    use khive_db_postgres::{import_ndjson, NOTE_EXTERNAL_ID_INDEX};
    use khive_storage::{Note, NoteStore};
    use tokio_postgres::types::Type;

    let Some(url) = live_url() else { return };
    let target_schema = fresh_schema("upg_001");
    let witness_schema = fresh_schema("upg_witness");
    let mut witness = PostgresStore::open(&url, &witness_schema, OpenMode::ReadWrite)
        .await
        .expect("open witness");

    // 1. Bootstrap target_schema manually at migration 001 only.
    let m001 = MIGRATIONS
        .iter()
        .find(|m| m.version == 1)
        .expect("migration 001");
    let m001_checksum = m001.checksum();
    let s = format!("\"{target_schema}\"");
    {
        let tx = witness
            .write_transaction("bootstrap_001")
            .await
            .expect("tx");
        tx.batch_execute(&format!(
            "CREATE SCHEMA {s}; \
             CREATE TABLE {s}.{LEDGER_TABLE} ( \
                 version BIGINT PRIMARY KEY, \
                 name TEXT NOT NULL, \
                 checksum TEXT NOT NULL, \
                 applied_at TIMESTAMPTZ NOT NULL DEFAULT now() \
             );"
        ))
        .await
        .expect("create 001 schema and ledger");
        tx.batch_execute(&m001.render(&target_schema))
            .await
            .expect("apply 001 sql");
        tx.query_typed(
            &format!(
                "INSERT INTO {s}.{LEDGER_TABLE} (version, name, checksum) VALUES ($1, $2, $3)"
            ),
            &[
                (&m001.version, Type::INT8),
                (&m001.name, Type::TEXT),
                (&m001_checksum, Type::TEXT),
            ],
        )
        .await
        .expect("record 001");
        tx.commit().await.expect("commit 001");
    }

    // Confirm neither the 005 index nor the updated version-guard body exists yet.
    let index_regclass = format!("{s}.{NOTE_EXTERNAL_ID_INDEX}");
    let fn_sig = format!("{s}.entities_version_guard()");
    {
        let tx = witness.read_transaction().await.expect("read pre");
        let idx_rows = tx
            .query_typed(
                "SELECT to_regclass($1) IS NOT NULL",
                &[(&index_regclass, Type::TEXT)],
            )
            .await
            .expect("check pre index");
        assert!(
            !idx_rows[0].get::<_, bool>(0),
            "001-only schema must not have {NOTE_EXTERNAL_ID_INDEX} yet"
        );
        let fn_rows = tx
            .query_typed(
                "SELECT pg_get_functiondef($1::regprocedure)",
                &[(&fn_sig, Type::TEXT)],
            )
            .await
            .expect("check pre fn");
        let pre_def: String = fn_rows[0].get(0);
        assert!(
            !pre_def.contains("khive.import_versions"),
            "001-only function body must not yet check khive.import_versions: {pre_def}"
        );
        tx.commit().await.expect("commit pre");
    }

    // Read-only open refuses the 001-only schema until migrated.
    match PostgresStore::open(&url, &target_schema, OpenMode::ReadOnly).await {
        Err(StorageError::Conflict { message, .. }) => {
            assert!(message.contains("is not applied"), "{message}");
        }
        other => panic!("expected missing-migration conflict on read-only open, got {other:?}"),
    }

    // 2. Reopen read-write: migration 005 applies cleanly on top of 001.
    let mut upgraded = PostgresStore::open(&url, &target_schema, OpenMode::ReadWrite)
        .await
        .expect("reopen to upgrade");
    let held = upgraded.applied_migrations().await.expect("applied");
    let expected: Vec<(i64, String)> = MIGRATIONS
        .iter()
        .map(|migration| (migration.version, migration.checksum()))
        .collect();
    assert_eq!(held, expected);

    // Verify the index and the updated entities_version_guard() body are both present.
    {
        let tx = upgraded.read_transaction().await.expect("read post");
        let idx_rows = tx
            .query_typed(
                "SELECT to_regclass($1) IS NOT NULL",
                &[(&index_regclass, Type::TEXT)],
            )
            .await
            .expect("check post index");
        assert!(
            idx_rows[0].get::<_, bool>(0),
            "upgraded schema must contain {NOTE_EXTERNAL_ID_INDEX}"
        );
        let fn_rows = tx
            .query_typed(
                "SELECT pg_get_functiondef($1::regprocedure)",
                &[(&fn_sig, Type::TEXT)],
            )
            .await
            .expect("check post fn");
        let post_def: String = fn_rows[0].get(0);
        assert!(
            post_def.contains("khive.import_versions"),
            "upgraded function body must check khive.import_versions: {post_def}"
        );
        tx.commit().await.expect("commit post");
    }

    // Smoke-test both 005 capabilities on the upgraded schema.
    let high_id = Uuid::new_v4();
    let ndjson = format!(
        "{}\n",
        serde_json::json!({
            "kind": "entity",
            "id": high_id.to_string(),
            "namespace": "ns",
            "entity_kind": "concept",
            "entity_type": null,
            "name": "Upgraded",
            "description": null,
            "properties": null,
            "tags": [],
            "created_at": 1,
            "updated_at": 5000,
            "version": 5000,
            "deleted_at": null,
            "merged_into": null,
            "merge_event_id": null,
            "content_ref": null
        })
    );
    import_ndjson(&mut upgraded, &ndjson)
        .await
        .expect("import high version on upgraded schema");

    let stores = PostgresStores::new(
        PostgresStore::open(&url, &target_schema, OpenMode::ReadWrite)
            .await
            .expect("open upgraded stores"),
    );
    take_test_claim(&stores, "upgraded-schema", "holder").await;
    let mut n1 = Note::new("ns", "message", "first");
    n1.properties = Some(serde_json::json!({
        "external_id": "upg-ext-1",
        "channel_kind": "email",
        "channel_slug": "inbox"
    }));
    let mut n2 = Note::new("ns", "message", "second");
    n2.properties = Some(serde_json::json!({
        "external_id": "upg-ext-1",
        "channel_kind": "email",
        "channel_slug": "inbox"
    }));
    assert!(stores.try_insert_note(n1).await.expect("first note"));
    assert!(!stores.try_insert_note(n2).await.expect("dedup note"));

    drop(stores);
    drop_schema(&mut upgraded).await;
    drop_schema(&mut witness).await;
}

#[tokio::test]
async fn entities_version_guard_honours_import_versions_for_table_owner_only() {
    use khive_db_postgres::import_ndjson;

    let Some(url) = live_url() else { return };
    let schema = fresh_schema("vguard_role");
    let owner_dst_schema = fresh_schema("vguard_owner_dst");
    let writer_role = fresh_schema("vguard_writer");

    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open schema");
    let mut owner_dst = PostgresStore::open(&url, &owner_dst_schema, OpenMode::ReadWrite)
        .await
        .expect("open owner destination schema");

    {
        let tx = admin
            .write_transaction("create_vguard_writer_role")
            .await
            .expect("create role tx");
        tx.batch_execute(&format!(
            "CREATE ROLE \"{writer_role}\" NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT; \
             GRANT \"{writer_role}\" TO CURRENT_USER;"
        ))
        .await
        .expect("create writer role");
        tx.commit().await.expect("commit role creation");
    }

    let check: Result<(), String> = async {
        {
            let tx = admin
                .write_transaction("grant_vguard_writer_role")
                .await
                .map_err(|error| format!("grant tx: {error}"))?;
            tx.batch_execute(&format!(
                "GRANT USAGE ON SCHEMA \"{schema}\" TO \"{writer_role}\"; \
                 GRANT SELECT, INSERT ON ALL TABLES IN SCHEMA \"{schema}\" TO \"{writer_role}\"; \
                 GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA \"{schema}\" TO \"{writer_role}\";"
            ))
            .await
            .map_err(|error| format!("grant writer privileges: {error}"))?;
            tx.commit()
                .await
                .map_err(|error| format!("commit writer grants: {error}"))?;
        }

        // The writer role is taken with SET LOCAL ROLE inside the owner's transaction, so the
        // test needs no second login and runs the same on the server's port and through a
        // transaction pooler.
        // (a) Non-owner role with khive.import_versions = 'on' inserting version 7 is refused
        // with the version-1 message.
        let v7_id = Uuid::new_v4();
        {
            let tx = admin
                .write_transaction("writer_insert_v7")
                .await
                .map_err(|error| format!("writer v7 tx: {error}"))?;
            tx.batch_execute(&format!(
                "SET LOCAL ROLE \"{writer_role}\"; SET LOCAL khive.import_versions = 'on'"
            ))
            .await
            .map_err(|error| format!("set local role and import_versions: {error}"))?;
            let outcome = tx
                .batch_execute(&format!(
                    "INSERT INTO \"{schema}\".entities \
                       (id, namespace, kind, name, created_at, updated_at, version) \
                     VALUES ('{v7_id}', 'ns', 'concept', 'BypassAttempt', 10, 10, 7)"
                ))
                .await;
            match outcome {
                Err(error) => {
                    let message = error
                        .as_db_error()
                        .map(|db| db.message().to_owned())
                        .unwrap_or_else(|| error.to_string());
                    if message != "entity insert version must be 1" {
                        return Err(format!(
                            "expected version-1 refusal message, got {message:?}"
                        ));
                    }
                }
                Ok(()) => {
                    return Err(
                        "non-owner insert with version 7 and import_versions=on must be refused"
                            .to_owned(),
                    );
                }
            }
            drop(tx);
        }
        if count(
            &mut admin,
            &format!("SELECT count(*) FROM \"{schema}\".entities WHERE id = '{v7_id}'"),
        )
        .await
            != 0
        {
            return Err("refused version 7 entity must not exist".to_owned());
        }

        // (b) Same non-owner role with khive.import_versions = 'on' inserting version 1 succeeds.
        let v1_id = Uuid::new_v4();
        {
            let tx = admin
                .write_transaction("writer_insert_v1")
                .await
                .map_err(|error| format!("writer v1 tx: {error}"))?;
            tx.batch_execute(&format!(
                "SET LOCAL ROLE \"{writer_role}\"; SET LOCAL khive.import_versions = 'on'"
            ))
            .await
            .map_err(|error| format!("set local role and import_versions for v1: {error}"))?;
            tx.batch_execute(&format!(
                "INSERT INTO \"{schema}\".entities \
                   (id, namespace, kind, name, created_at, updated_at, version) \
                 VALUES ('{v1_id}', 'ns', 'concept', 'AllowedV1', 20, 20, 1)"
            ))
            .await
            .map_err(|error| format!("writer insert version 1 failed: {error}"))?;
            tx.commit()
                .await
                .map_err(|error| format!("commit writer v1: {error}"))?;
        }
        if count(
            &mut admin,
            &format!("SELECT version FROM \"{schema}\".entities WHERE id = '{v1_id}'"),
        )
        .await
            != 1
        {
            return Err(
                "version 1 entity inserted by writer role must be stored at version 1".to_owned(),
            );
        }
        // (c) The table owner importing through import_ndjson still preserves high versions.
        let owner_v7_id = Uuid::new_v4();
        let ndjson = format!(
            "{}\n",
            serde_json::json!({
                "kind": "entity",
                "id": owner_v7_id.to_string(),
                "namespace": "ns",
                "entity_kind": "concept",
                "entity_type": null,
                "name": "OwnerImportedV7",
                "description": null,
                "properties": null,
                "tags": [],
                "created_at": 30,
                "updated_at": 37,
                "version": 7,
                "deleted_at": null,
                "merged_into": null,
                "merge_event_id": null,
                "content_ref": null
            })
        );
        let summary = import_ndjson(&mut owner_dst, &ndjson)
            .await
            .map_err(|error| format!("owner import_ndjson failed: {error}"))?;
        if summary.entities != 1 {
            return Err(format!(
                "expected 1 imported entity, got {}",
                summary.entities
            ));
        }
        if count(
            &mut owner_dst,
            &format!(
                "SELECT version FROM \"{owner_dst_schema}\".entities WHERE id = '{owner_v7_id}'"
            ),
        )
        .await
            != 7
        {
            return Err("owner import_ndjson must preserve version 7".to_owned());
        }

        Ok(())
    }
    .await;

    // Always clean up schemas (removing all ACL grants on the role) and drop the role, even on
    // test failure.
    drop_schema(&mut owner_dst).await;
    drop_schema(&mut admin).await;
    {
        let tx = admin
            .write_transaction("drop_vguard_writer_role")
            .await
            .expect("drop role tx");
        tx.batch_execute(&format!("DROP ROLE IF EXISTS \"{writer_role}\""))
            .await
            .expect("drop writer role");
        tx.commit().await.expect("commit drop writer role");
    }

    check.expect("entities_version_guard owner-role assertions passed");
}

#[tokio::test]
async fn drop_schema_checked_drops_migrated_schema_and_refuses_bad_confirmation_or_read_only() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("drop_ok");
    let witness_schema = fresh_schema("drop_witness");

    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open target");
    let mut witness = PostgresStore::open(&url, &witness_schema, OpenMode::ReadWrite)
        .await
        .expect("open witness");

    {
        let tx = store.write_transaction("seed_drop_ok").await.expect("tx");
        tx.batch_execute(&format!(
            "INSERT INTO \"{schema}\".entities \
               (id, namespace, kind, name, created_at, updated_at) \
             VALUES ('e-keep', 'ns', 'concept', 'Keep', 1, 1)"
        ))
        .await
        .expect("seed entity");
        tx.commit().await.expect("commit seed");
    }

    // 1. Read-only store is refused before any change.
    let mut ro = PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
        .await
        .expect("open read-only");
    match ro.drop_schema_checked(&schema).await {
        Err(StorageError::Unsupported { operation, .. }) => {
            assert_eq!(operation, "drop_schema_checked");
        }
        other => panic!("expected read-only refusal, got {other:?}"),
    }
    drop(ro);
    assert_eq!(
        count(
            &mut witness,
            &format!("SELECT count(*) FROM pg_catalog.pg_namespace WHERE nspname = '{schema}'")
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &mut store,
            &format!("SELECT count(*) FROM \"{schema}\".entities")
        )
        .await,
        1
    );

    // 2. Wrong confirmation is refused and leaves the schema intact.
    for wrong in ["", "wrong_schema", &format!("{schema}_extra")] {
        match store.drop_schema_checked(wrong).await {
            Err(StorageError::InvalidInput { operation, .. }) => {
                assert_eq!(operation, "drop_schema_checked");
            }
            other => panic!("expected InvalidInput for confirmation {wrong:?}, got {other:?}"),
        }
    }
    assert_eq!(
        count(
            &mut witness,
            &format!("SELECT count(*) FROM pg_catalog.pg_namespace WHERE nspname = '{schema}'")
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &mut store,
            &format!("SELECT count(*) FROM \"{schema}\".entities")
        )
        .await,
        1
    );

    // 3. Exact confirmation drops the migrated schema and removes the namespace.
    store
        .drop_schema_checked(&schema)
        .await
        .expect("drop migrated schema");
    assert_eq!(
        count(
            &mut witness,
            &format!("SELECT count(*) FROM pg_catalog.pg_namespace WHERE nspname = '{schema}'")
        )
        .await,
        0,
        "dropped namespace must no longer exist"
    );

    // 4. Calling drop_schema_checked again on the now-absent schema refuses (no ledger).
    match store.drop_schema_checked(&schema).await {
        Err(StorageError::Conflict { operation, .. }) => {
            assert_eq!(operation, "drop_schema_checked");
        }
        other => panic!("expected missing-ledger refusal after drop, got {other:?}"),
    }

    witness
        .drop_schema_checked(&witness_schema)
        .await
        .expect("drop witness schema");
}

#[tokio::test]
async fn drop_schema_checked_refuses_schema_without_ledger() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("drop_noledger");

    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open target");

    let check: Result<(), String> = async {
        {
            let tx = store
                .write_transaction("strip_ledger")
                .await
                .map_err(|error| format!("strip ledger tx: {error}"))?;
            tx.batch_execute(&format!(
                "DROP TABLE \"{schema}\".{LEDGER_TABLE}; \
                 CREATE TABLE \"{schema}\".unrelated (id BIGINT PRIMARY KEY); \
                 INSERT INTO \"{schema}\".unrelated VALUES (99);"
            ))
            .await
            .map_err(|error| format!("strip ledger sql: {error}"))?;
            tx.commit()
                .await
                .map_err(|error| format!("commit strip ledger: {error}"))?;
        }

        match store.drop_schema_checked(&schema).await {
            Err(StorageError::Conflict {
                operation, message, ..
            }) => {
                if operation != "drop_schema_checked" {
                    return Err(format!("unexpected operation {operation:?}"));
                }
                if !message.contains(LEDGER_TABLE) {
                    return Err(format!("expected ledger name in message, got {message:?}"));
                }
            }
            other => {
                return Err(format!(
                    "expected Conflict refusal for schema without ledger, got {other:?}"
                ));
            }
        }

        if count(
            &mut store,
            &format!("SELECT count(*) FROM pg_catalog.pg_namespace WHERE nspname = '{schema}'"),
        )
        .await
            != 1
        {
            return Err("schema without ledger must remain intact".to_owned());
        }
        if count(
            &mut store,
            &format!("SELECT count(*) FROM \"{schema}\".unrelated"),
        )
        .await
            != 1
        {
            return Err("non-khive table must remain intact after refusal".to_owned());
        }
        Ok(())
    }
    .await;

    drop_schema(&mut store).await;
    check.expect("missing-ledger refusal assertions passed");
}

#[tokio::test]
async fn drop_schema_checked_refuses_external_dependents_and_keeps_both_schemas_intact() {
    let Some(url) = live_url() else { return };
    let target_schema = fresh_schema("drop_dep_tgt");
    let other_schema = fresh_schema("drop_dep_ext");

    let mut target = PostgresStore::open(&url, &target_schema, OpenMode::ReadWrite)
        .await
        .expect("open target");
    let mut other = PostgresStore::open(&url, &other_schema, OpenMode::ReadWrite)
        .await
        .expect("open other");

    let check: Result<(), String> = async {
        {
            let tx = target
                .write_transaction("seed_dep_target")
                .await
                .map_err(|error| format!("seed target tx: {error}"))?;
            tx.batch_execute(&format!(
                "INSERT INTO \"{target_schema}\".entities \
                   (id, namespace, kind, name, created_at, updated_at) \
                 VALUES ('e-parent', 'ns', 'concept', 'Parent', 1, 1)"
            ))
            .await
            .map_err(|error| format!("seed target entity: {error}"))?;
            tx.commit()
                .await
                .map_err(|error| format!("commit target seed: {error}"))?;
        }

        // 1. Foreign key from a table in the second schema referencing target.entities(id).
        {
            let tx = other
                .write_transaction("create_ext_fk")
                .await
                .map_err(|error| format!("create fk tx: {error}"))?;
            tx.batch_execute(&format!(
                "CREATE TABLE \"{other_schema}\".ext_child ( \
                     entity_id TEXT COLLATE \"C\" REFERENCES \"{target_schema}\".entities(id) \
                 ); \
                 INSERT INTO \"{other_schema}\".ext_child VALUES ('e-parent');"
            ))
            .await
            .map_err(|error| format!("create external fk: {error}"))?;
            tx.commit()
                .await
                .map_err(|error| format!("commit external fk: {error}"))?;
        }
        match target.drop_schema_checked(&target_schema).await {
            Err(StorageError::Conflict {
                operation, message, ..
            }) => {
                if operation != "drop_schema_checked" {
                    return Err(format!("unexpected operation {operation:?}"));
                }
                if !message.contains("external dependents") {
                    return Err(format!(
                        "expected external dependents message, got {message:?}"
                    ));
                }
            }
            other_res => {
                return Err(format!(
                    "expected Conflict refusal for external FK, got {other_res:?}"
                ));
            }
        }
        for (label, query, expected) in [
            (
                "target schema intact after FK refusal",
                format!(
                    "SELECT count(*) FROM pg_catalog.pg_namespace WHERE nspname = '{target_schema}'"
                ),
                1,
            ),
            (
                "other schema intact after FK refusal",
                format!(
                    "SELECT count(*) FROM pg_catalog.pg_namespace WHERE nspname = '{other_schema}'"
                ),
                1,
            ),
            (
                "target entity row intact",
                format!("SELECT count(*) FROM \"{target_schema}\".entities"),
                1,
            ),
            (
                "other child row intact",
                format!("SELECT count(*) FROM \"{other_schema}\".ext_child"),
                1,
            ),
        ] {
            if count(&mut other, &query).await != expected {
                return Err(format!("{label}: query {query} did not return {expected}"));
            }
        }
        {
            let tx = other
                .write_transaction("drop_ext_fk")
                .await
                .map_err(|error| format!("drop fk tx: {error}"))?;
            tx.batch_execute(&format!("DROP TABLE \"{other_schema}\".ext_child"))
                .await
                .map_err(|error| format!("drop ext_child: {error}"))?;
            tx.commit()
                .await
                .map_err(|error| format!("commit drop fk: {error}"))?;
        }

        // 2. View in the second schema selecting from target.entities.
        {
            let tx = other
                .write_transaction("create_ext_view")
                .await
                .map_err(|error| format!("create view tx: {error}"))?;
            tx.batch_execute(&format!(
                "CREATE VIEW \"{other_schema}\".ext_view AS \
                 SELECT id, name FROM \"{target_schema}\".entities"
            ))
            .await
            .map_err(|error| format!("create external view: {error}"))?;
            tx.commit()
                .await
                .map_err(|error| format!("commit external view: {error}"))?;
        }
        match target.drop_schema_checked(&target_schema).await {
            Err(StorageError::Conflict {
                operation, message, ..
            }) if operation == "drop_schema_checked" && message.contains("external dependents") => {
            }
            other_res => {
                return Err(format!(
                    "expected Conflict refusal for external view, got {other_res:?}"
                ));
            }
        }
        {
            let tx = other
                .write_transaction("drop_ext_view")
                .await
                .map_err(|error| format!("drop view tx: {error}"))?;
            tx.batch_execute(&format!("DROP VIEW \"{other_schema}\".ext_view"))
                .await
                .map_err(|error| format!("drop ext_view: {error}"))?;
            tx.commit()
                .await
                .map_err(|error| format!("commit drop view: {error}"))?;
        }

        // 3. SQL-standard function in the second schema referencing target.entities.
        {
            let tx = other
                .write_transaction("create_ext_fn")
                .await
                .map_err(|error| format!("create fn tx: {error}"))?;
            tx.batch_execute(&format!(
                "CREATE FUNCTION \"{other_schema}\".ext_count() RETURNS BIGINT \
                 LANGUAGE sql BEGIN ATOMIC \
                     SELECT count(*) FROM \"{target_schema}\".entities; \
                 END"
            ))
            .await
            .map_err(|error| format!("create external function: {error}"))?;
            tx.commit()
                .await
                .map_err(|error| format!("commit external function: {error}"))?;
        }
        match target.drop_schema_checked(&target_schema).await {
            Err(StorageError::Conflict {
                operation, message, ..
            }) if operation == "drop_schema_checked" && message.contains("external dependents") => {
            }
            other_res => {
                return Err(format!(
                    "expected Conflict refusal for external function, got {other_res:?}"
                ));
            }
        }
        {
            let tx = other
                .write_transaction("drop_ext_fn")
                .await
                .map_err(|error| format!("drop fn tx: {error}"))?;
            tx.batch_execute(&format!("DROP FUNCTION \"{other_schema}\".ext_count()"))
                .await
                .map_err(|error| format!("drop ext_count: {error}"))?;
            tx.commit()
                .await
                .map_err(|error| format!("commit drop fn: {error}"))?;
        }

        // 4. With all external dependents removed, drop_schema_checked succeeds and leaves the
        // second schema intact.
        target
            .drop_schema_checked(&target_schema)
            .await
            .map_err(|error| format!("drop target after clearing dependents: {error}"))?;
        if count(
            &mut other,
            &format!(
                "SELECT count(*) FROM pg_catalog.pg_namespace WHERE nspname = '{target_schema}'"
            ),
        )
        .await
            != 0
        {
            return Err("target schema must be gone after drop".to_owned());
        }
        if count(
            &mut other,
            &format!(
                "SELECT count(*) FROM pg_catalog.pg_namespace WHERE nspname = '{other_schema}'"
            ),
        )
        .await
            != 1
        {
            return Err("other schema must remain intact after dropping target".to_owned());
        }

        Ok(())
    }
    .await;

    // Clean up other_schema first (dropping any lingering external dependents), then target_schema.
    drop_schema(&mut other).await;
    drop_schema(&mut target).await;
    check.expect("external-dependent refusal assertions passed");
}

async fn is_drop_waiting_on_table_lock(
    observer: &mut PostgresStore,
    target_schema: &str,
    table_name: &str,
) -> Result<bool, String> {
    let tx = observer
        .read_transaction()
        .await
        .map_err(|error| format!("lock observer read tx: {error}"))?;
    let rows = tx
        .query_typed(
            "SELECT count(*) \
             FROM pg_catalog.pg_locks l \
             JOIN pg_catalog.pg_class c ON c.oid = l.relation \
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
             JOIN pg_catalog.pg_stat_activity a ON a.pid = l.pid \
             WHERE l.locktype = 'relation' \
               AND NOT l.granted \
               AND l.mode = 'AccessExclusiveLock' \
               AND n.nspname = $1 \
               AND c.relname = $2 \
               AND a.wait_event_type = 'Lock' \
               AND a.wait_event = 'relation' \
               AND a.query LIKE 'LOCK TABLE %'",
            &[
                (&target_schema, tokio_postgres::types::Type::TEXT),
                (&table_name, tokio_postgres::types::Type::TEXT),
            ],
        )
        .await
        .map_err(|error| format!("query pg_locks/pg_stat_activity: {error}"))?;
    let waiting: i64 = rows[0]
        .try_get(0)
        .map_err(|error| format!("read waiting count: {error}"))?;
    tx.commit()
        .await
        .map_err(|error| format!("commit lock observer tx: {error}"))?;
    Ok(waiting >= 1)
}

async fn run_drop_schema_checked_concurrent_view_race(commit: bool) {
    use std::time::{Duration, Instant};

    let Some(url) = live_url() else { return };
    let label = if commit {
        "drop_race_commit"
    } else {
        "drop_race_rollback"
    };
    let target_schema = fresh_schema(&format!("{label}_tgt"));
    let other_schema = fresh_schema(&format!("{label}_ext"));

    let mut target = PostgresStore::open(&url, &target_schema, OpenMode::ReadWrite)
        .await
        .expect("open target");
    let mut other = PostgresStore::open(&url, &other_schema, OpenMode::ReadWrite)
        .await
        .expect("open other");
    let mut observer = PostgresStore::open(&url, &other_schema, OpenMode::ReadWrite)
        .await
        .expect("open observer");

    let check: Result<(), String> = async {
        {
            let tx = target
                .write_transaction("seed_race_target")
                .await
                .map_err(|error| format!("seed target tx: {error}"))?;
            tx.batch_execute(&format!(
                "INSERT INTO \"{target_schema}\".entities \
                   (id, namespace, kind, name, created_at, updated_at) \
                 VALUES ('e-race', 'ns', 'concept', 'Race', 1, 1)"
            ))
            .await
            .map_err(|error| format!("seed target entity: {error}"))?;
            tx.commit()
                .await
                .map_err(|error| format!("commit target seed: {error}"))?;
        }

        // Session A: open a transaction and create an external view over target.entities
        // without committing, holding AccessShareLock on target.entities.
        let tx_a = other
            .write_transaction("race_create_view")
            .await
            .map_err(|error| format!("session A begin: {error}"))?;
        tx_a.batch_execute(&format!(
            "CREATE VIEW \"{other_schema}\".race_view AS \
             SELECT id, name FROM \"{target_schema}\".entities"
        ))
        .await
        .map_err(|error| format!("session A create view: {error}"))?;

        // Session B: start drop_schema_checked concurrently; it must block on the table lock.
        let target_schema_for_b = target_schema.clone();
        let mut drop_handle =
            tokio::spawn(async move { target.drop_schema_checked(&target_schema_for_b).await });

        let observe_result: Result<(), String> = async {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if drop_handle.is_finished() {
                    let early = (&mut drop_handle)
                        .await
                        .map_err(|error| format!("session B join error: {error}"))?;
                    return Err(format!(
                        "drop_schema_checked finished before waiting on table lock: {early:?}"
                    ));
                }
                if is_drop_waiting_on_table_lock(&mut observer, &target_schema, "entities").await? {
                    break;
                }
                if Instant::now() >= deadline {
                    return Err(
                        "timed out waiting for drop_schema_checked to block on entities lock"
                            .to_owned(),
                    );
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }

            // Confirm Session B does not complete after a short bounded wait and remains
            // blocked on the relation lock in pg_locks / pg_stat_activity.
            if let Ok(early) =
                tokio::time::timeout(Duration::from_millis(150), &mut drop_handle).await
            {
                let early = early.map_err(|error| format!("session B join error: {error}"))?;
                return Err(format!(
                    "drop_schema_checked completed while session A held the view transaction: \
                     {early:?}"
                ));
            }
            // The drop issues its LOCK TABLE once and never retries it, so it stays queued on
            // entities until session A ends. A single read of pg_stat_activity can still miss the
            // backend's wait for an instant, so the property is one waiting observation inside a
            // bounded window, and a finished drop is the failure.
            let recheck_deadline = Instant::now() + Duration::from_secs(2);
            loop {
                if drop_handle.is_finished() {
                    let early = (&mut drop_handle)
                        .await
                        .map_err(|error| format!("session B join error: {error}"))?;
                    return Err(format!(
                        "drop_schema_checked completed while session A held the view transaction: \
                         {early:?}"
                    ));
                }
                if is_drop_waiting_on_table_lock(&mut observer, &target_schema, "entities").await? {
                    break;
                }
                if Instant::now() >= recheck_deadline {
                    return Err(
                        "drop_schema_checked was no longer waiting on the entities AccessExclusiveLock"
                            .to_owned(),
                    );
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Ok(())
        }
        .await;

        if let Err(err) = observe_result {
            let _ = tx_a.rollback().await;
            // An early-failure path may already have awaited the handle to completion;
            // polling a completed JoinHandle again panics and hides `err`.
            if !drop_handle.is_finished() {
                let _ = tokio::time::timeout(Duration::from_secs(5), &mut drop_handle).await;
            }
            drop_handle.abort();
            return Err(err);
        }

        if commit {
            tx_a.commit()
                .await
                .map_err(|error| format!("session A commit: {error}"))?;
        } else {
            tx_a.rollback()
                .await
                .map_err(|error| format!("session A rollback: {error}"))?;
        }

        let drop_outcome = match tokio::time::timeout(Duration::from_secs(10), &mut drop_handle)
            .await
        {
            Ok(joined) => joined.map_err(|error| format!("session B join error: {error}"))?,
            Err(_) => {
                drop_handle.abort();
                return Err(
                    "timed out waiting for drop_schema_checked after session A finished".to_owned(),
                );
            }
        };

        if commit {
            match drop_outcome {
                Err(StorageError::Conflict {
                    operation, message, ..
                }) => {
                    if operation != "drop_schema_checked" {
                        return Err(format!("unexpected refusal operation {operation:?}"));
                    }
                    if !message.contains("external dependents") {
                        return Err(format!(
                            "expected external dependents refusal message, got {message:?}"
                        ));
                    }
                }
                other_res => {
                    return Err(format!(
                        "expected Conflict refusal after session A committed view, got {other_res:?}"
                    ));
                }
            }
            for (desc, query, expected) in [
                (
                    "target schema still exists",
                    format!(
                        "SELECT count(*) FROM pg_catalog.pg_namespace WHERE nspname = '{target_schema}'"
                    ),
                    1,
                ),
                (
                    "other schema still exists",
                    format!(
                        "SELECT count(*) FROM pg_catalog.pg_namespace WHERE nspname = '{other_schema}'"
                    ),
                    1,
                ),
                (
                    "external view still exists in pg_views",
                    format!(
                        "SELECT count(*) FROM pg_catalog.pg_views \
                         WHERE schemaname = '{other_schema}' AND viewname = 'race_view'"
                    ),
                    1,
                ),
                (
                    "external view still reads the target row",
                    format!("SELECT count(*) FROM \"{other_schema}\".race_view"),
                    1,
                ),
            ] {
                if count(&mut observer, &query).await != expected {
                    return Err(format!("{desc}: query {query} did not return {expected}"));
                }
            }
        } else {
            drop_outcome.map_err(|error| {
                format!(
                    "expected drop_schema_checked to succeed after session A rolled back, \
                     got {error:?}"
                )
            })?;
            for (desc, query, expected) in [
                (
                    "target schema was dropped",
                    format!(
                        "SELECT count(*) FROM pg_catalog.pg_namespace WHERE nspname = '{target_schema}'"
                    ),
                    0,
                ),
                (
                    "other schema remains intact",
                    format!(
                        "SELECT count(*) FROM pg_catalog.pg_namespace WHERE nspname = '{other_schema}'"
                    ),
                    1,
                ),
                (
                    "rolled-back view does not exist",
                    format!(
                        "SELECT count(*) FROM pg_catalog.pg_views \
                         WHERE schemaname = '{other_schema}' AND viewname = 'race_view'"
                    ),
                    0,
                ),
            ] {
                if count(&mut observer, &query).await != expected {
                    return Err(format!("{desc}: query {query} did not return {expected}"));
                }
            }
        }

        Ok(())
    }
    .await;

    // Drop session A's client so any uncommitted transaction closes before cleanup drops schemas.
    drop(other);

    // Clean up other_schema first (dropping any lingering external view), then target_schema.
    let cleanup_tx = observer
        .write_transaction("race_test_cleanup")
        .await
        .expect("cleanup tx");
    cleanup_tx
        .batch_execute(&format!(
            "DROP SCHEMA IF EXISTS \"{other_schema}\" CASCADE; \
             DROP SCHEMA IF EXISTS \"{target_schema}\" CASCADE;"
        ))
        .await
        .expect("drop test schemas");
    cleanup_tx.commit().await.expect("commit cleanup");

    check.expect("concurrent view drop_schema_checked race assertions passed");
}

#[tokio::test]
async fn drop_schema_checked_waits_for_concurrent_view_and_refuses_when_it_commits() {
    run_drop_schema_checked_concurrent_view_race(true).await;
}

#[tokio::test]
async fn drop_schema_checked_waits_for_concurrent_view_and_drops_when_it_rolls_back() {
    run_drop_schema_checked_concurrent_view_race(false).await;
}

#[tokio::test]
async fn drop_schema_checked_drops_schema_with_views_functions_types_sequences_and_triggers() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("drop_rich");
    let witness_schema = fresh_schema("drop_rich_witness");

    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open target");
    let mut witness = PostgresStore::open(&url, &witness_schema, OpenMode::ReadWrite)
        .await
        .expect("open witness");

    let check: Result<(), String> = async {
        {
            let tx = store
                .write_transaction("seed_drop_rich")
                .await
                .map_err(|error| format!("seed tx: {error}"))?;
            tx.batch_execute(&format!(
                "CREATE TYPE \"{schema}\".item_state AS ENUM ('draft', 'final'); \
                 CREATE SEQUENCE \"{schema}\".standalone_seq; \
                 CREATE FUNCTION \"{schema}\".double_val(x INTEGER) RETURNS INTEGER \
                 LANGUAGE sql AS 'SELECT x * 2'; \
                 CREATE VIEW \"{schema}\".live_entities AS \
                     SELECT id, name FROM \"{schema}\".entities WHERE deleted_at IS NULL; \
                 CREATE FUNCTION \"{schema}\".touch_entity_noop() RETURNS trigger \
                 LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END; $$; \
                 CREATE TRIGGER trg_touch_entity_noop \
                     BEFORE INSERT ON \"{schema}\".entities \
                     FOR EACH ROW EXECUTE FUNCTION \"{schema}\".touch_entity_noop(); \
                 CREATE TABLE \"{schema}\".part_parent (id INT PRIMARY KEY) \
                     PARTITION BY RANGE (id); \
                 CREATE TABLE \"{schema}\".part_child \
                     PARTITION OF \"{schema}\".part_parent FOR VALUES FROM (0) TO (10); \
                 INSERT INTO \"{schema}\".entities \
                     (id, namespace, kind, name, created_at, updated_at) \
                     VALUES ('e-rich', 'ns', 'concept', 'Rich', 1, 1);"
            ))
            .await
            .map_err(|error| format!("create extra objects: {error}"))?;
            tx.commit()
                .await
                .map_err(|error| format!("commit extra objects: {error}"))?;
        }

        store
            .drop_schema_checked(&schema)
            .await
            .map_err(|error| format!("drop_schema_checked failed: {error}"))?;

        if count(
            &mut witness,
            &format!("SELECT count(*) FROM pg_catalog.pg_namespace WHERE nspname = '{schema}'"),
        )
        .await
            != 0
        {
            return Err("dropped schema must no longer exist".to_owned());
        }
        Ok(())
    }
    .await;

    let cleanup_tx = witness
        .write_transaction("drop_rich_cleanup")
        .await
        .expect("cleanup tx");
    cleanup_tx
        .batch_execute(&format!(
            "DROP SCHEMA IF EXISTS \"{schema}\" CASCADE; \
             DROP SCHEMA IF EXISTS \"{witness_schema}\" CASCADE;"
        ))
        .await
        .expect("drop test schemas");
    cleanup_tx.commit().await.expect("commit cleanup");

    check.expect("rich schema drop assertions passed");
}

#[tokio::test]
async fn drop_schema_restrict_refuses_external_dependent_on_function_and_rolls_back() {
    let Some(url) = live_url() else { return };
    let target_schema = fresh_schema("drop_restrict_fn_tgt");
    let other_schema = fresh_schema("drop_restrict_fn_ext");

    let mut target = PostgresStore::open(&url, &target_schema, OpenMode::ReadWrite)
        .await
        .expect("open target");
    let mut other = PostgresStore::open(&url, &other_schema, OpenMode::ReadWrite)
        .await
        .expect("open other");

    let check: Result<(), String> = async {
        {
            let tx = target
                .write_transaction("seed_fn_target")
                .await
                .map_err(|error| format!("seed target tx: {error}"))?;
            tx.batch_execute(&format!(
                "INSERT INTO \"{target_schema}\".entities \
                     (id, namespace, kind, name, created_at, updated_at) \
                     VALUES ('e-fn', 'ns', 'concept', 'FnTarget', 1, 1); \
                 CREATE FUNCTION \"{target_schema}\".scale_val(x INTEGER) RETURNS INTEGER \
                     LANGUAGE sql AS 'SELECT x * 2';"
            ))
            .await
            .map_err(|error| format!("seed target function: {error}"))?;
            tx.commit()
                .await
                .map_err(|error| format!("commit target function: {error}"))?;
        }
        {
            let tx = other
                .write_transaction("create_ext_fn_view")
                .await
                .map_err(|error| format!("create view tx: {error}"))?;
            tx.batch_execute(&format!(
                "CREATE VIEW \"{other_schema}\".ext_fn_view AS \
                     SELECT \"{target_schema}\".scale_val(21) AS val;"
            ))
            .await
            .map_err(|error| format!("create external view over function: {error}"))?;
            tx.commit()
                .await
                .map_err(|error| format!("commit external view: {error}"))?;
        }

        match target
            .drop_schema_checked_skipping_dependents_check_for_tests(&target_schema)
            .await
        {
            Err(StorageError::Driver {
                operation, source, ..
            }) => {
                if operation != "drop_schema_checked" {
                    return Err(format!("unexpected operation {operation:?}"));
                }
                let pg_err = source
                    .downcast_ref::<tokio_postgres::Error>()
                    .and_then(|err| err.as_db_error())
                    .ok_or_else(|| format!("expected Postgres DbError, got {source}"))?;
                let detail = pg_err.detail().unwrap_or("");
                if *pg_err.code() != tokio_postgres::error::SqlState::DEPENDENT_OBJECTS_STILL_EXIST
                    || !pg_err.message().contains("other objects depend on")
                    || !detail.contains("ext_fn_view")
                    || !detail.contains("depends on function")
                    || !detail.contains("scale_val")
                {
                    return Err(format!(
                        "unexpected Postgres error: code={} message={:?} detail={:?}",
                        pg_err.code().code(),
                        pg_err.message(),
                        pg_err.detail()
                    ));
                }
            }
            other_res => {
                return Err(format!(
                    "expected Driver refusal from RESTRICT drop on function, got {other_res:?}"
                ));
            }
        }

        for (label, query, expected) in [
            (
                "target schema still exists",
                format!(
                    "SELECT count(*) FROM pg_catalog.pg_namespace WHERE nspname = '{target_schema}'"
                ),
                1,
            ),
            (
                "target entities table and row still exist",
                format!("SELECT count(*) FROM \"{target_schema}\".entities"),
                1,
            ),
            (
                "target ledger still exists",
                format!("SELECT count(*) FROM \"{target_schema}\".{LEDGER_TABLE}"),
                MIGRATIONS.len() as i64,
            ),
            (
                "target function still exists",
                format!(
                    "SELECT count(*) FROM pg_catalog.pg_proc p \
                     JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
                     WHERE n.nspname = '{target_schema}' AND p.proname = 'scale_val'"
                ),
                1,
            ),
            (
                "outside view still exists",
                format!(
                    "SELECT count(*) FROM pg_catalog.pg_views \
                     WHERE schemaname = '{other_schema}' AND viewname = 'ext_fn_view'"
                ),
                1,
            ),
            (
                "outside view still evaluates",
                format!("SELECT val::bigint FROM \"{other_schema}\".ext_fn_view"),
                42,
            ),
        ] {
            if count(&mut other, &query).await != expected {
                return Err(format!("{label}: query {query} did not return {expected}"));
            }
        }
        Ok(())
    }
    .await;

    let cleanup_tx = other
        .write_transaction("drop_restrict_fn_cleanup")
        .await
        .expect("cleanup tx");
    cleanup_tx
        .batch_execute(&format!(
            "DROP SCHEMA IF EXISTS \"{other_schema}\" CASCADE; \
             DROP SCHEMA IF EXISTS \"{target_schema}\" CASCADE;"
        ))
        .await
        .expect("drop test schemas");
    cleanup_tx.commit().await.expect("commit cleanup");

    check.expect("restrict drop function dependent assertions passed");
}

#[tokio::test]
async fn drop_schema_restrict_refuses_external_dependent_on_type_and_rolls_back() {
    let Some(url) = live_url() else { return };
    let target_schema = fresh_schema("drop_restrict_type_tgt");
    let other_schema = fresh_schema("drop_restrict_type_ext");

    let mut target = PostgresStore::open(&url, &target_schema, OpenMode::ReadWrite)
        .await
        .expect("open target");
    let mut other = PostgresStore::open(&url, &other_schema, OpenMode::ReadWrite)
        .await
        .expect("open other");

    let check: Result<(), String> = async {
        {
            let tx = target
                .write_transaction("seed_type_target")
                .await
                .map_err(|error| format!("seed target tx: {error}"))?;
            tx.batch_execute(&format!(
                "INSERT INTO \"{target_schema}\".entities \
                     (id, namespace, kind, name, created_at, updated_at) \
                     VALUES ('e-type', 'ns', 'concept', 'TypeTarget', 1, 1); \
                 CREATE TYPE \"{target_schema}\".item_state AS ENUM ('draft', 'final');"
            ))
            .await
            .map_err(|error| format!("seed target type: {error}"))?;
            tx.commit()
                .await
                .map_err(|error| format!("commit target type: {error}"))?;
        }
        {
            let tx = other
                .write_transaction("create_ext_type_table")
                .await
                .map_err(|error| format!("create table tx: {error}"))?;
            tx.batch_execute(&format!(
                "CREATE TABLE \"{other_schema}\".ext_typed ( \
                     state \"{target_schema}\".item_state NOT NULL \
                 ); \
                 INSERT INTO \"{other_schema}\".ext_typed VALUES ('draft');"
            ))
            .await
            .map_err(|error| format!("create external table using type: {error}"))?;
            tx.commit()
                .await
                .map_err(|error| format!("commit external table: {error}"))?;
        }

        match target
            .drop_schema_checked_skipping_dependents_check_for_tests(&target_schema)
            .await
        {
            Err(StorageError::Driver {
                operation, source, ..
            }) => {
                if operation != "drop_schema_checked" {
                    return Err(format!("unexpected operation {operation:?}"));
                }
                let pg_err = source
                    .downcast_ref::<tokio_postgres::Error>()
                    .and_then(|err| err.as_db_error())
                    .ok_or_else(|| format!("expected Postgres DbError, got {source}"))?;
                let detail = pg_err.detail().unwrap_or("");
                if *pg_err.code() != tokio_postgres::error::SqlState::DEPENDENT_OBJECTS_STILL_EXIST
                    || !pg_err.message().contains("other objects depend on")
                    || !detail.contains("ext_typed")
                    || !detail.contains("depends on type")
                    || !detail.contains("item_state")
                {
                    return Err(format!(
                        "unexpected Postgres error: code={} message={:?} detail={:?}",
                        pg_err.code().code(),
                        pg_err.message(),
                        pg_err.detail()
                    ));
                }
            }
            other_res => {
                return Err(format!(
                    "expected Driver refusal from RESTRICT drop on type, got {other_res:?}"
                ));
            }
        }

        for (label, query, expected) in [
            (
                "target schema still exists",
                format!(
                    "SELECT count(*) FROM pg_catalog.pg_namespace WHERE nspname = '{target_schema}'"
                ),
                1,
            ),
            (
                "target entities table and row still exist",
                format!("SELECT count(*) FROM \"{target_schema}\".entities"),
                1,
            ),
            (
                "target enum type still exists",
                format!(
                    "SELECT count(*) FROM pg_catalog.pg_type t \
                     JOIN pg_catalog.pg_namespace n ON n.oid = t.typnamespace \
                     WHERE n.nspname = '{target_schema}' AND t.typname = 'item_state'"
                ),
                1,
            ),
            (
                "outside table and row still exist",
                format!("SELECT count(*) FROM \"{other_schema}\".ext_typed"),
                1,
            ),
        ] {
            if count(&mut other, &query).await != expected {
                return Err(format!("{label}: query {query} did not return {expected}"));
            }
        }
        Ok(())
    }
    .await;

    let cleanup_tx = other
        .write_transaction("drop_restrict_type_cleanup")
        .await
        .expect("cleanup tx");
    cleanup_tx
        .batch_execute(&format!(
            "DROP SCHEMA IF EXISTS \"{other_schema}\" CASCADE; \
             DROP SCHEMA IF EXISTS \"{target_schema}\" CASCADE;"
        ))
        .await
        .expect("drop test schemas");
    cleanup_tx.commit().await.expect("commit cleanup");

    check.expect("restrict drop type dependent assertions passed");
}

#[tokio::test]
async fn drop_schema_restrict_refuses_external_dependent_on_sequence_and_rolls_back() {
    let Some(url) = live_url() else { return };
    let target_schema = fresh_schema("drop_restrict_seq_tgt");
    let other_schema = fresh_schema("drop_restrict_seq_ext");

    let mut target = PostgresStore::open(&url, &target_schema, OpenMode::ReadWrite)
        .await
        .expect("open target");
    let mut other = PostgresStore::open(&url, &other_schema, OpenMode::ReadWrite)
        .await
        .expect("open other");

    let check: Result<(), String> = async {
        {
            let tx = target
                .write_transaction("seed_seq_target")
                .await
                .map_err(|error| format!("seed target tx: {error}"))?;
            tx.batch_execute(&format!(
                "INSERT INTO \"{target_schema}\".entities \
                     (id, namespace, kind, name, created_at, updated_at) \
                     VALUES ('e-seq', 'ns', 'concept', 'SeqTarget', 1, 1); \
                 CREATE SEQUENCE \"{target_schema}\".standalone_seq;"
            ))
            .await
            .map_err(|error| format!("seed target sequence: {error}"))?;
            tx.commit()
                .await
                .map_err(|error| format!("commit target sequence: {error}"))?;
        }
        {
            let tx = other
                .write_transaction("create_ext_seq_table")
                .await
                .map_err(|error| format!("create table tx: {error}"))?;
            tx.batch_execute(&format!(
                "CREATE TABLE \"{other_schema}\".ext_seq_holder ( \
                     id BIGINT NOT NULL DEFAULT nextval('\"{target_schema}\".standalone_seq') \
                 ); \
                 INSERT INTO \"{other_schema}\".ext_seq_holder DEFAULT VALUES;"
            ))
            .await
            .map_err(|error| format!("create external table using sequence: {error}"))?;
            tx.commit()
                .await
                .map_err(|error| format!("commit external table: {error}"))?;
        }

        match target
            .drop_schema_checked_skipping_dependents_check_for_tests(&target_schema)
            .await
        {
            Err(StorageError::Driver {
                operation, source, ..
            }) => {
                if operation != "drop_schema_checked" {
                    return Err(format!("unexpected operation {operation:?}"));
                }
                let pg_err = source
                    .downcast_ref::<tokio_postgres::Error>()
                    .and_then(|err| err.as_db_error())
                    .ok_or_else(|| format!("expected Postgres DbError, got {source}"))?;
                let detail = pg_err.detail().unwrap_or("");
                if *pg_err.code() != tokio_postgres::error::SqlState::DEPENDENT_OBJECTS_STILL_EXIST
                    || !pg_err.message().contains("other objects depend on")
                    || !detail.contains("ext_seq_holder")
                    || !detail.contains("depends on sequence")
                    || !detail.contains("standalone_seq")
                {
                    return Err(format!(
                        "unexpected Postgres error: code={} message={:?} detail={:?}",
                        pg_err.code().code(),
                        pg_err.message(),
                        pg_err.detail()
                    ));
                }
            }
            other_res => {
                return Err(format!(
                    "expected Driver refusal from RESTRICT drop on sequence, got {other_res:?}"
                ));
            }
        }

        for (label, query, expected) in [
            (
                "target schema still exists",
                format!(
                    "SELECT count(*) FROM pg_catalog.pg_namespace WHERE nspname = '{target_schema}'"
                ),
                1,
            ),
            (
                "target entities table and row still exist",
                format!("SELECT count(*) FROM \"{target_schema}\".entities"),
                1,
            ),
            (
                "target standalone sequence still exists",
                format!(
                    "SELECT count(*) FROM pg_catalog.pg_class c \
                     JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                     WHERE n.nspname = '{target_schema}' \
                       AND c.relname = 'standalone_seq' \
                       AND c.relkind = 'S'"
                ),
                1,
            ),
            (
                "outside table and row still exist",
                format!("SELECT count(*) FROM \"{other_schema}\".ext_seq_holder"),
                1,
            ),
        ] {
            if count(&mut other, &query).await != expected {
                return Err(format!("{label}: query {query} did not return {expected}"));
            }
        }
        Ok(())
    }
    .await;

    let cleanup_tx = other
        .write_transaction("drop_restrict_seq_cleanup")
        .await
        .expect("cleanup tx");
    cleanup_tx
        .batch_execute(&format!(
            "DROP SCHEMA IF EXISTS \"{other_schema}\" CASCADE; \
             DROP SCHEMA IF EXISTS \"{target_schema}\" CASCADE;"
        ))
        .await
        .expect("drop test schemas");
    cleanup_tx.commit().await.expect("commit cleanup");

    check.expect("restrict drop sequence dependent assertions passed");
}

async fn run_drop_schema_checked_cross_kind_case(
    label: &str,
    build_setup_sql: impl FnOnce(&str) -> String,
) {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema(label);
    let witness_schema = fresh_schema(&format!("{label}_witness"));

    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open target");
    let mut witness = PostgresStore::open(&url, &witness_schema, OpenMode::ReadWrite)
        .await
        .expect("open witness");

    let check: Result<(), String> = async {
        {
            let tx = store
                .write_transaction("seed_cross_kind_drop")
                .await
                .map_err(|error| format!("seed tx: {error}"))?;
            tx.batch_execute(&build_setup_sql(&schema))
                .await
                .map_err(|error| format!("create schema objects: {error}"))?;
            tx.commit()
                .await
                .map_err(|error| format!("commit schema objects: {error}"))?;
        }

        store
            .drop_schema_checked(&schema)
            .await
            .map_err(|error| format!("drop_schema_checked failed: {error}"))?;

        if count(
            &mut witness,
            &format!("SELECT count(*) FROM pg_catalog.pg_namespace WHERE nspname = '{schema}'"),
        )
        .await
            != 0
        {
            return Err("dropped schema must no longer exist".to_owned());
        }
        Ok(())
    }
    .await;

    let cleanup_tx = witness
        .write_transaction("cross_kind_drop_cleanup")
        .await
        .expect("cleanup tx");
    cleanup_tx
        .batch_execute(&format!(
            "DROP SCHEMA IF EXISTS \"{schema}\" CASCADE; \
             DROP SCHEMA IF EXISTS \"{witness_schema}\" CASCADE;"
        ))
        .await
        .expect("drop test schemas");
    cleanup_tx.commit().await.expect("commit cleanup");

    check.unwrap_or_else(|err| panic!("{label} assertions failed: {err}"));
}

async fn query_text(store: &mut PostgresStore, query: &str) -> Result<String, String> {
    let tx = store
        .read_transaction()
        .await
        .map_err(|error| format!("read tx: {error}"))?;
    let rows = tx
        .query_typed(query, &[])
        .await
        .map_err(|error| format!("query {query}: {error}"))?;
    let value: String = rows
        .first()
        .ok_or_else(|| format!("query {query} returned no rows"))?
        .try_get(0)
        .map_err(|error| format!("read text column from {query}: {error}"))?;
    tx.commit()
        .await
        .map_err(|error| format!("commit read tx: {error}"))?;
    Ok(value)
}

#[tokio::test]
async fn drop_schema_checked_drops_function_using_table_row_type() {
    run_drop_schema_checked_cross_kind_case("drop_fn_rowtype", |schema| {
        format!(
            "CREATE TABLE \"{schema}\".items ( \
                 id INT PRIMARY KEY, \
                 label TEXT NOT NULL \
             ); \
             INSERT INTO \"{schema}\".items VALUES (1, 'widget'); \
             CREATE FUNCTION \"{schema}\".describe_item(r \"{schema}\".items) RETURNS TEXT \
                 LANGUAGE sql IMMUTABLE AS 'SELECT r.id::text || '':'' || r.label'; \
             CREATE FUNCTION \"{schema}\".first_item() RETURNS \"{schema}\".items \
                 LANGUAGE sql AS 'SELECT * FROM \"{schema}\".items ORDER BY id LIMIT 1';"
        )
    })
    .await;
}

#[tokio::test]
async fn drop_schema_checked_drops_views_and_materialized_views_in_either_dependency_order() {
    run_drop_schema_checked_cross_kind_case("drop_view_mv_both", |schema| {
        format!(
            "INSERT INTO \"{schema}\".entities \
                 (id, namespace, kind, name, created_at, updated_at) \
                 VALUES ('e-vmv', 'ns', 'concept', 'ViewMatview', 1, 1); \
             CREATE VIEW \"{schema}\".v_base AS \
                 SELECT id, name FROM \"{schema}\".entities; \
             CREATE MATERIALIZED VIEW \"{schema}\".mv_over_v AS \
                 SELECT id, name FROM \"{schema}\".v_base; \
             CREATE MATERIALIZED VIEW \"{schema}\".mv_base AS \
                 SELECT id, name FROM \"{schema}\".entities; \
             CREATE VIEW \"{schema}\".v_over_mv AS \
                 SELECT id, name FROM \"{schema}\".mv_base;"
        )
    })
    .await;
}

#[tokio::test]
async fn drop_schema_checked_drops_table_column_with_domain_over_enum() {
    run_drop_schema_checked_cross_kind_case("drop_dom_enum", |schema| {
        format!(
            "CREATE TYPE \"{schema}\".a_status AS ENUM ('open', 'closed'); \
             CREATE DOMAIN \"{schema}\".z_status_domain AS \"{schema}\".a_status NOT NULL; \
             CREATE TABLE \"{schema}\".tickets ( \
                 id INT PRIMARY KEY, \
                 status \"{schema}\".z_status_domain \
             ); \
             INSERT INTO \"{schema}\".tickets VALUES (1, 'open');"
        )
    })
    .await;
}

#[tokio::test]
async fn drop_schema_checked_drops_view_and_table_default_calling_schema_functions() {
    run_drop_schema_checked_cross_kind_case("drop_fn_view_def", |schema| {
        format!(
            "INSERT INTO \"{schema}\".entities \
                 (id, namespace, kind, name, created_at, updated_at) \
                 VALUES ('e-fnv', 'ns', 'concept', 'FuncView', 1, 1); \
             CREATE FUNCTION \"{schema}\".format_label(val TEXT) RETURNS TEXT \
                 LANGUAGE sql IMMUTABLE AS 'SELECT upper(val)'; \
             CREATE VIEW \"{schema}\".formatted_entities AS \
                 SELECT id, \"{schema}\".format_label(name) AS upper_name \
                 FROM \"{schema}\".entities; \
             CREATE FUNCTION \"{schema}\".default_tag() RETURNS TEXT \
                 LANGUAGE sql AS 'SELECT ''default''::text'; \
             CREATE TABLE \"{schema}\".tagged_items ( \
                 id INT PRIMARY KEY, \
                 tag TEXT NOT NULL DEFAULT \"{schema}\".default_tag() \
             ); \
             INSERT INTO \"{schema}\".tagged_items (id) VALUES (1);"
        )
    })
    .await;
}

#[tokio::test]
async fn drop_schema_checked_drops_three_deep_cross_kind_dependency_chain() {
    run_drop_schema_checked_cross_kind_case("drop_chain_3", |schema| {
        format!(
            "CREATE TABLE \"{schema}\".records ( \
                 id INT PRIMARY KEY, \
                 body TEXT NOT NULL \
             ); \
             INSERT INTO \"{schema}\".records VALUES (1, 'hello'); \
             CREATE FUNCTION \"{schema}\".record_summary(r \"{schema}\".records) RETURNS TEXT \
                 LANGUAGE sql IMMUTABLE AS 'SELECT r.id::text || '':'' || r.body'; \
             CREATE VIEW \"{schema}\".record_summaries AS \
                 SELECT \"{schema}\".record_summary(r) AS summary \
                 FROM \"{schema}\".records r; \
             CREATE MATERIALIZED VIEW \"{schema}\".record_summaries_mv AS \
                 SELECT summary FROM \"{schema}\".record_summaries;"
        )
    })
    .await;
}

#[tokio::test]
async fn drop_schema_checked_drops_tables_with_mutual_foreign_keys() {
    run_drop_schema_checked_cross_kind_case("drop_mutual_fk", |schema| {
        format!(
            "CREATE TYPE \"{schema}\".pair_kind AS ENUM ('left', 'right'); \
             CREATE TABLE \"{schema}\".alpha ( \
                 id INT PRIMARY KEY, \
                 kind \"{schema}\".pair_kind NOT NULL, \
                 beta_id INT \
             ); \
             CREATE TABLE \"{schema}\".beta ( \
                 id INT PRIMARY KEY, \
                 alpha_id INT REFERENCES \"{schema}\".alpha(id) \
             ); \
             ALTER TABLE \"{schema}\".alpha \
                 ADD CONSTRAINT alpha_beta_fk FOREIGN KEY (beta_id) \
                 REFERENCES \"{schema}\".beta(id); \
             CREATE VIEW \"{schema}\".alpha_view AS \
                 SELECT id, kind FROM \"{schema}\".alpha;"
        )
    })
    .await;
}

#[tokio::test]
async fn drop_schema_restrict_refuses_external_view_over_table_and_rolls_back() {
    let Some(url) = live_url() else { return };
    let target_schema = fresh_schema("drop_ext_v_tgt");
    let other_schema = fresh_schema("drop_ext_v_ext");

    let mut target = PostgresStore::open(&url, &target_schema, OpenMode::ReadWrite)
        .await
        .expect("open target");
    let mut other = PostgresStore::open(&url, &other_schema, OpenMode::ReadWrite)
        .await
        .expect("open other");

    let check: Result<(), String> = async {
        {
            let tx = target
                .write_transaction("seed_ext_view_target")
                .await
                .map_err(|error| format!("seed target tx: {error}"))?;
            tx.batch_execute(&format!(
                "CREATE TABLE \"{target_schema}\".records ( \
                     id INT PRIMARY KEY, \
                     body TEXT NOT NULL \
                 ); \
                 INSERT INTO \"{target_schema}\".records VALUES (1, 'alpha'); \
                 CREATE FUNCTION \"{target_schema}\".record_label(r \"{target_schema}\".records) \
                     RETURNS TEXT LANGUAGE sql IMMUTABLE AS 'SELECT r.body || ''!'''; \
                 CREATE VIEW \"{target_schema}\".local_view AS \
                     SELECT \"{target_schema}\".record_label(r) AS label \
                     FROM \"{target_schema}\".records r;"
            ))
            .await
            .map_err(|error| format!("seed target objects: {error}"))?;
            tx.commit()
                .await
                .map_err(|error| format!("commit target objects: {error}"))?;
        }
        {
            let tx = other
                .write_transaction("create_ext_table_view")
                .await
                .map_err(|error| format!("create view tx: {error}"))?;
            tx.batch_execute(&format!(
                "CREATE VIEW \"{other_schema}\".ext_records_view AS \
                     SELECT id, body FROM \"{target_schema}\".records;"
            ))
            .await
            .map_err(|error| format!("create external view over table: {error}"))?;
            tx.commit()
                .await
                .map_err(|error| format!("commit external view: {error}"))?;
        }

        match target
            .drop_schema_checked_skipping_dependents_check_for_tests(&target_schema)
            .await
        {
            Err(StorageError::Driver {
                operation, source, ..
            }) => {
                if operation != "drop_schema_checked" {
                    return Err(format!("unexpected operation {operation:?}"));
                }
                let pg_err = source
                    .downcast_ref::<tokio_postgres::Error>()
                    .and_then(|err| err.as_db_error())
                    .ok_or_else(|| format!("expected Postgres DbError, got {source}"))?;
                let detail = pg_err.detail().unwrap_or("");
                if *pg_err.code() != tokio_postgres::error::SqlState::DEPENDENT_OBJECTS_STILL_EXIST
                    || !pg_err.message().contains("records")
                    || !pg_err.message().contains("other objects depend on")
                    || !detail.contains("ext_records_view")
                    || !detail.contains("records")
                {
                    return Err(format!(
                        "unexpected Postgres error: code={} message={:?} detail={:?}",
                        pg_err.code().code(),
                        pg_err.message(),
                        pg_err.detail()
                    ));
                }
            }
            other_res => {
                return Err(format!(
                    "expected Driver refusal from RESTRICT drop on table with external view, \
                     got {other_res:?}"
                ));
            }
        }

        if query_text(
            &mut target,
            &format!("SELECT body FROM \"{target_schema}\".records WHERE id = 1"),
        )
        .await?
            != "alpha"
        {
            return Err("target records table row must remain selectable".to_owned());
        }
        if query_text(
            &mut target,
            &format!(
                "SELECT \"{target_schema}\".record_label(r) \
                 FROM \"{target_schema}\".records r WHERE r.id = 1"
            ),
        )
        .await?
            != "alpha!"
        {
            return Err("target record_label function must remain callable".to_owned());
        }
        if query_text(
            &mut target,
            &format!("SELECT label FROM \"{target_schema}\".local_view"),
        )
        .await?
            != "alpha!"
        {
            return Err("target local_view must be restored after rollback".to_owned());
        }
        if count(
            &mut other,
            &format!("SELECT count(*) FROM \"{target_schema}\".{LEDGER_TABLE}"),
        )
        .await
            != MIGRATIONS.len() as i64
        {
            return Err("target migration ledger must be restored after rollback".to_owned());
        }
        if count(
            &mut other,
            &format!("SELECT count(*) FROM \"{other_schema}\".ext_records_view"),
        )
        .await
            != 1
        {
            return Err("external view must still evaluate".to_owned());
        }
        Ok(())
    }
    .await;

    let cleanup_tx = other
        .write_transaction("drop_ext_view_cleanup")
        .await
        .expect("cleanup tx");
    cleanup_tx
        .batch_execute(&format!(
            "DROP SCHEMA IF EXISTS \"{other_schema}\" CASCADE; \
             DROP SCHEMA IF EXISTS \"{target_schema}\" CASCADE;"
        ))
        .await
        .expect("drop test schemas");
    cleanup_tx.commit().await.expect("commit cleanup");

    check.expect("restrict drop external view over table assertions passed");
}

#[tokio::test]
async fn drop_schema_restrict_refuses_external_function_over_row_type_and_rolls_back() {
    let Some(url) = live_url() else { return };
    let target_schema = fresh_schema("drop_ext_rt_tgt");
    let other_schema = fresh_schema("drop_ext_rt_ext");

    let mut target = PostgresStore::open(&url, &target_schema, OpenMode::ReadWrite)
        .await
        .expect("open target");
    let mut other = PostgresStore::open(&url, &other_schema, OpenMode::ReadWrite)
        .await
        .expect("open other");

    let check: Result<(), String> = async {
        {
            let tx = target
                .write_transaction("seed_ext_rowtype_target")
                .await
                .map_err(|error| format!("seed target tx: {error}"))?;
            tx.batch_execute(&format!(
                "CREATE TABLE \"{target_schema}\".records ( \
                     id INT PRIMARY KEY, \
                     body TEXT NOT NULL \
                 ); \
                 INSERT INTO \"{target_schema}\".records VALUES (7, 'beta'); \
                 CREATE FUNCTION \"{target_schema}\".record_label(r \"{target_schema}\".records) \
                     RETURNS TEXT LANGUAGE sql IMMUTABLE AS 'SELECT r.body || ''!''';"
            ))
            .await
            .map_err(|error| format!("seed target objects: {error}"))?;
            tx.commit()
                .await
                .map_err(|error| format!("commit target objects: {error}"))?;
        }
        {
            let tx = other
                .write_transaction("create_ext_rowtype_fn")
                .await
                .map_err(|error| format!("create fn tx: {error}"))?;
            tx.batch_execute(&format!(
                "CREATE FUNCTION \"{other_schema}\".ext_inspect(r \"{target_schema}\".records) \
                     RETURNS INT LANGUAGE sql IMMUTABLE AS 'SELECT r.id';"
            ))
            .await
            .map_err(|error| format!("create external function over row type: {error}"))?;
            tx.commit()
                .await
                .map_err(|error| format!("commit external function: {error}"))?;
        }

        match target.drop_schema_checked(&target_schema).await {
            Err(StorageError::Conflict {
                operation, message, ..
            }) if operation == "drop_schema_checked" && message.contains("external dependents") => {
            }
            other_res => {
                return Err(format!(
                    "expected Conflict refusal from drop_schema_checked for external row-type \
                     function, got {other_res:?}"
                ));
            }
        }

        match target
            .drop_schema_checked_skipping_dependents_check_for_tests(&target_schema)
            .await
        {
            Err(StorageError::Driver {
                operation, source, ..
            }) => {
                if operation != "drop_schema_checked" {
                    return Err(format!("unexpected operation {operation:?}"));
                }
                let pg_err = source
                    .downcast_ref::<tokio_postgres::Error>()
                    .and_then(|err| err.as_db_error())
                    .ok_or_else(|| format!("expected Postgres DbError, got {source}"))?;
                let detail = pg_err.detail().unwrap_or("");
                if *pg_err.code() != tokio_postgres::error::SqlState::DEPENDENT_OBJECTS_STILL_EXIST
                    || !pg_err.message().contains("records")
                    || !pg_err.message().contains("other objects depend on")
                    || !detail.contains("ext_inspect")
                    || !detail.contains("records")
                {
                    return Err(format!(
                        "unexpected Postgres error: code={} message={:?} detail={:?}",
                        pg_err.code().code(),
                        pg_err.message(),
                        pg_err.detail()
                    ));
                }
            }
            other_res => {
                return Err(format!(
                    "expected Driver refusal from RESTRICT drop on table with external row-type \
                     function, got {other_res:?}"
                ));
            }
        }

        if query_text(
            &mut target,
            &format!("SELECT body FROM \"{target_schema}\".records WHERE id = 7"),
        )
        .await?
            != "beta"
        {
            return Err("target records table row must remain selectable".to_owned());
        }
        if query_text(
            &mut target,
            &format!(
                "SELECT \"{target_schema}\".record_label(r) \
                 FROM \"{target_schema}\".records r WHERE r.id = 7"
            ),
        )
        .await?
            != "beta!"
        {
            return Err("target record_label function must remain callable".to_owned());
        }
        if count(
            &mut other,
            &format!("SELECT count(*) FROM \"{target_schema}\".{LEDGER_TABLE}"),
        )
        .await
            != MIGRATIONS.len() as i64
        {
            return Err("target migration ledger must be restored after rollback".to_owned());
        }
        if count(
            &mut other,
            &format!(
                "SELECT \"{other_schema}\".ext_inspect(r)::bigint \
                 FROM \"{target_schema}\".records r WHERE r.id = 7"
            ),
        )
        .await
            != 7
        {
            return Err("external function over target row type must still evaluate".to_owned());
        }
        Ok(())
    }
    .await;

    let cleanup_tx = other
        .write_transaction("drop_ext_rowtype_cleanup")
        .await
        .expect("cleanup tx");
    cleanup_tx
        .batch_execute(&format!(
            "DROP SCHEMA IF EXISTS \"{other_schema}\" CASCADE; \
             DROP SCHEMA IF EXISTS \"{target_schema}\" CASCADE;"
        ))
        .await
        .expect("drop test schemas");
    cleanup_tx.commit().await.expect("commit cleanup");

    check.expect("restrict drop external function over row type assertions passed");
}

#[tokio::test]
async fn every_text_column_in_the_core_schema_uses_c_collation() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("collation");
    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("migrate");
    let rows = {
        let transaction = store.read_transaction().await.expect("read");
        let rows = transaction
            .query_typed(
                "SELECT table_name::text, column_name::text, data_type::text, collation_name::text \
                 FROM information_schema.columns \
                 WHERE table_schema = $1 \
                   AND data_type IN ('text', 'character varying', 'character') \
                 ORDER BY table_name, ordinal_position",
                &[(&schema, tokio_postgres::types::Type::TEXT)],
            )
            .await
            .expect("query information_schema.columns");
        let columns: Vec<(String, String, String, Option<String>)> = rows
            .into_iter()
            .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3)))
            .collect();
        transaction.commit().await.expect("commit");
        columns
    };
    drop_schema(&mut store).await;
    assert!(
        !rows.is_empty(),
        "expected at least one text column in schema {schema}"
    );
    let non_c: Vec<String> = rows
        .iter()
        .filter(|(_, _, _, collation)| collation.as_deref() != Some("C"))
        .map(|(table, column, data_type, collation)| {
            format!(
                "{table}.{column} ({data_type}): collation={}",
                collation.as_deref().unwrap_or("<default/null>")
            )
        })
        .collect();
    assert!(
        non_c.is_empty(),
        "text columns without C collation:\n{}",
        non_c.join("\n")
    );
}

async fn dump_sqlite_core_tables(backend: &khive_db::StorageBackend) -> Vec<Vec<String>> {
    use khive_storage::SqlStatement;

    let sql = backend.sql();
    let mut reader = sql.reader().await.expect("sqlite reader");
    let queries = [
        "SELECT id, namespace, kind, entity_type, name, description, properties, tags, \
                created_at, updated_at, version, deleted_at, merged_into, merge_event_id, \
                (SELECT a.content_ref FROM attachments a \
                 WHERE a.record_uuid = entities.id AND a.substrate = 'entity' AND a.role = 'content') AS content_ref \
         FROM entities ORDER BY id ASC",
        "SELECT namespace, kind, key, entity_id, created_at, released_at \
         FROM entity_keys ORDER BY namespace ASC, entity_id ASC, kind ASC, key ASC",
        "SELECT namespace, entity_id, alias, origin, created_at \
         FROM entity_aliases ORDER BY namespace ASC, entity_id ASC, alias ASC",
        "SELECT namespace, id, source_id, target_id, relation, weight, \
                created_at, updated_at, deleted_at, metadata, target_backend \
         FROM graph_edges ORDER BY namespace ASC, id ASC",
        "SELECT id, namespace, kind, status, name, content, salience, decay_factor, \
                expires_at, properties, created_at, updated_at, deleted_at, key, \
                version, hex(strict_due_key) AS strict_due_key, due_source \
         FROM notes ORDER BY id ASC",
        "SELECT id, namespace, verb, substrate, actor, kind, outcome, payload, \
                payload_schema_version, profile_state_version, duration_us, target_id, \
                session_id, aggregate_kind, aggregate_id, created_at, op_index, ref_resolution \
         FROM events ORDER BY created_at ASC, id ASC",
        "SELECT event_id, entity_id, referent_kind, role, position \
         FROM event_observations ORDER BY event_id ASC, role ASC, position ASC",
        "SELECT record_uuid, substrate, role, content_ref, media_type, size_bytes, created_at \
         FROM attachments ORDER BY record_uuid ASC, role ASC",
    ];
    let mut tables = Vec::with_capacity(queries.len());
    for query in queries {
        let rows = reader
            .query_all(SqlStatement::new(query, Vec::new()))
            .await
            .expect("dump sqlite table");
        tables.push(
            rows.into_iter()
                .map(|row| serde_json::to_string(&row).expect("serialize sql row"))
                .collect(),
        );
    }
    tables
}

async fn dump_postgres_core_tables(store: &mut PostgresStore) -> Vec<Vec<String>> {
    let s = format!("\"{}\"", store.schema());
    let tx = store.read_transaction().await.expect("read tx");
    let mut out = Vec::with_capacity(8);

    // 1. Entities
    let rows = tx
        .query_typed(
            &format!(
                "SELECT id, namespace, kind, entity_type, name, description, properties, tags, \
                        created_at, updated_at, version, deleted_at, merged_into, \
                        merge_event_id, content_ref \
                 FROM {s}.entities ORDER BY id ASC"
            ),
            &[],
        )
        .await
        .expect("dump entities");
    out.push(
        rows.into_iter()
            .map(|r| {
                let props = r
                    .get::<_, Option<String>>(6)
                    .map(|text| serde_json::from_str::<serde_json::Value>(&text).expect("json"));
                let tags = serde_json::from_str::<serde_json::Value>(&r.get::<_, String>(7))
                    .expect("tags json");
                serde_json::json!([
                    r.get::<_, String>(0),
                    r.get::<_, String>(1),
                    r.get::<_, String>(2),
                    r.get::<_, Option<String>>(3),
                    r.get::<_, String>(4),
                    r.get::<_, Option<String>>(5),
                    props,
                    tags,
                    r.get::<_, i64>(8),
                    r.get::<_, i64>(9),
                    r.get::<_, i64>(10),
                    r.get::<_, Option<i64>>(11),
                    r.get::<_, Option<String>>(12),
                    r.get::<_, Option<String>>(13),
                    r.get::<_, Option<String>>(14),
                ])
                .to_string()
            })
            .collect(),
    );

    // 2. Entity keys
    let rows = tx
        .query_typed(
            &format!(
                "SELECT namespace, kind, key, entity_id, created_at, released_at \
                 FROM {s}.entity_keys \
                 ORDER BY namespace ASC, entity_id ASC, kind ASC, key ASC"
            ),
            &[],
        )
        .await
        .expect("dump keys");
    out.push(
        rows.into_iter()
            .map(|r| {
                serde_json::json!([
                    r.get::<_, String>(0),
                    r.get::<_, String>(1),
                    r.get::<_, String>(2),
                    r.get::<_, String>(3),
                    r.get::<_, i64>(4),
                    r.get::<_, Option<i64>>(5),
                ])
                .to_string()
            })
            .collect(),
    );

    // 3. Entity aliases
    let rows = tx
        .query_typed(
            &format!(
                "SELECT namespace, entity_id, alias, origin, created_at \
                 FROM {s}.entity_aliases \
                 ORDER BY namespace ASC, entity_id ASC, alias ASC"
            ),
            &[],
        )
        .await
        .expect("dump aliases");
    out.push(
        rows.into_iter()
            .map(|r| {
                serde_json::json!([
                    r.get::<_, String>(0),
                    r.get::<_, String>(1),
                    r.get::<_, String>(2),
                    r.get::<_, String>(3),
                    r.get::<_, i64>(4),
                ])
                .to_string()
            })
            .collect(),
    );

    // 4. Graph edges
    let rows = tx
        .query_typed(
            &format!(
                "SELECT namespace, id, source_id, target_id, relation, weight, \
                        created_at, updated_at, deleted_at, metadata, target_backend \
                 FROM {s}.graph_edges ORDER BY namespace ASC, id ASC"
            ),
            &[],
        )
        .await
        .expect("dump edges");
    out.push(
        rows.into_iter()
            .map(|r| {
                let metadata = r
                    .get::<_, Option<String>>(9)
                    .map(|text| serde_json::from_str::<serde_json::Value>(&text).expect("json"));
                serde_json::json!([
                    r.get::<_, String>(0),
                    r.get::<_, String>(1),
                    r.get::<_, String>(2),
                    r.get::<_, String>(3),
                    r.get::<_, String>(4),
                    r.get::<_, f64>(5),
                    r.get::<_, i64>(6),
                    r.get::<_, i64>(7),
                    r.get::<_, Option<i64>>(8),
                    metadata,
                    r.get::<_, Option<String>>(10),
                ])
                .to_string()
            })
            .collect(),
    );

    // 5. Notes
    let rows = tx
        .query_typed(
            &format!(
                "SELECT id, namespace, kind, status, name, content, salience, decay_factor, \
                        expires_at, properties, created_at, updated_at, deleted_at, key, \
                        version, strict_due_key, due_source \
                 FROM {s}.notes ORDER BY id ASC"
            ),
            &[],
        )
        .await
        .expect("dump notes");
    out.push(
        rows.into_iter()
            .map(|r| {
                let props = r
                    .get::<_, Option<String>>(9)
                    .map(|text| serde_json::from_str::<serde_json::Value>(&text).expect("json"));
                serde_json::json!([
                    r.get::<_, String>(0),
                    r.get::<_, String>(1),
                    r.get::<_, String>(2),
                    r.get::<_, String>(3),
                    r.get::<_, Option<String>>(4),
                    r.get::<_, String>(5),
                    r.get::<_, Option<f64>>(6),
                    r.get::<_, Option<f64>>(7),
                    r.get::<_, Option<i64>>(8),
                    props,
                    r.get::<_, i64>(10),
                    r.get::<_, i64>(11),
                    r.get::<_, Option<i64>>(12),
                    r.get::<_, Option<String>>(13),
                    r.get::<_, i64>(14),
                    r.get::<_, Option<Vec<u8>>>(15),
                    r.get::<_, Option<String>>(16),
                ])
                .to_string()
            })
            .collect(),
    );

    // 6. Events
    let rows = tx
        .query_typed(
            &format!(
                "SELECT id, namespace, verb, substrate, actor, kind, outcome, payload, \
                        payload_schema_version, profile_state_version, duration_us, target_id, \
                        session_id, aggregate_kind, aggregate_id, created_at, op_index, \
                        ref_resolution \
                 FROM {s}.events ORDER BY created_at ASC, id ASC"
            ),
            &[],
        )
        .await
        .expect("dump events");
    out.push(
        rows.into_iter()
            .map(|r| {
                let payload = serde_json::from_str::<serde_json::Value>(&r.get::<_, String>(7))
                    .expect("payload json");
                serde_json::json!([
                    r.get::<_, String>(0),
                    r.get::<_, String>(1),
                    r.get::<_, String>(2),
                    r.get::<_, String>(3),
                    r.get::<_, String>(4),
                    r.get::<_, String>(5),
                    r.get::<_, String>(6),
                    payload,
                    r.get::<_, i64>(8),
                    r.get::<_, Option<i64>>(9),
                    r.get::<_, i64>(10),
                    r.get::<_, Option<String>>(11),
                    r.get::<_, Option<String>>(12),
                    r.get::<_, Option<String>>(13),
                    r.get::<_, Option<String>>(14),
                    r.get::<_, i64>(15),
                    r.get::<_, Option<i64>>(16),
                    r.get::<_, Option<String>>(17),
                ])
                .to_string()
            })
            .collect(),
    );

    // 7. Event observations
    let rows = tx
        .query_typed(
            &format!(
                "SELECT event_id, entity_id, referent_kind, role, position \
                 FROM {s}.event_observations \
                 ORDER BY event_id ASC, role ASC, position ASC"
            ),
            &[],
        )
        .await
        .expect("dump event_observations");
    out.push(
        rows.into_iter()
            .map(|r| {
                serde_json::json!([
                    r.get::<_, String>(0),
                    r.get::<_, String>(1),
                    r.get::<_, String>(2),
                    r.get::<_, String>(3),
                    r.get::<_, i64>(4),
                ])
                .to_string()
            })
            .collect(),
    );

    // 8. Attachments
    let rows = tx
        .query_typed(
            &format!(
                "SELECT record_uuid, substrate, role, content_ref, media_type, size_bytes, \
                        created_at \
                 FROM {s}.attachments \
                 ORDER BY record_uuid ASC, role ASC"
            ),
            &[],
        )
        .await
        .expect("dump attachments");
    out.push(
        rows.into_iter()
            .map(|r| {
                serde_json::json!([
                    r.get::<_, String>(0),
                    r.get::<_, String>(1),
                    r.get::<_, String>(2),
                    r.get::<_, String>(3),
                    r.get::<_, Option<String>>(4),
                    r.get::<_, Option<i64>>(5),
                    r.get::<_, i64>(6),
                ])
                .to_string()
            })
            .collect(),
    );

    tx.commit().await.expect("commit dump");
    out
}

#[tokio::test]
async fn sqlite_to_postgres_to_sqlite_round_trip_preserves_rows_and_parity() {
    use chrono::{TimeZone, Utc};
    use khive_db::StorageBackend;
    use khive_storage::{
        parity_report, Attachment, AttachmentSubstrate, ContentRef, DeleteMode, Edge, EdgeRelation,
        Entity, Event, EventOutcome, LinkId, Note, NoteStore, SubstrateKind, TransferStore,
        TransferTable,
    };
    use khive_types::{EventKind, RefResolution};

    let Some(url) = live_url() else { return };
    let pg_schema = fresh_schema("sq_pg_sq");

    let sqlite_a = StorageBackend::memory().expect("open sqlite_a");
    sqlite_a.prepare_core_schema().expect("migrate sqlite_a");
    let sqlite_b = StorageBackend::memory().expect("open sqlite_b");
    sqlite_b.prepare_core_schema().expect("migrate sqlite_b");

    let entities = sqlite_a
        .entities_for_namespace("ns_alpha")
        .expect("entities");
    let graph = sqlite_a.graph_for_namespace("ns_alpha").expect("graph");
    let notes = sqlite_a.notes_for_namespace("ns_alpha").expect("notes");
    let events = sqlite_a.events_for_namespace("ns_alpha").expect("events");

    // 1. Entity updated three times (version 4), non-ASCII + embedded newline + canonical content_ref.
    let e_v4_id = Uuid::new_v4();
    let content_ref = ContentRef::from_hex("cd".repeat(32)).expect("content_ref");
    let e_v4 = Entity::minimal(e_v4_id, "ns_alpha", "concept", "Alpha — 日本語", 100, 110)
        .with_entity_type(Some("term"))
        .with_description("first line\nsecond line with café")
        .with_properties(serde_json::json!({
            "nested": {"x": 1, "label": "αβγ"},
            "flag": true
        }))
        .with_tags(vec!["tag-1".to_owned(), "tag-2".to_owned()]);
    entities
        .upsert_entity_with_attachments(
            e_v4.clone(),
            vec![Attachment {
                record_uuid: e_v4_id,
                substrate: AttachmentSubstrate::Entity,
                role: "content".to_owned(),
                content_ref,
                media_type: None,
                size_bytes: None,
                created_at: 100,
            }],
        )
        .await
        .expect("insert v1");
    for (step, ts) in [(2, 120), (3, 130), (4, 140)] {
        let mut updated = e_v4.clone();
        updated.name = format!("Alpha v{step} — 日本語");
        updated.updated_at = ts;
        entities
            .upsert_entity(updated)
            .await
            .expect("update entity");
    }

    // 2. Soft-deleted entity in ns_alpha.
    let e_dead_id = Uuid::new_v4();
    entities
        .upsert_entity(Entity::minimal(
            e_dead_id, "ns_alpha", "concept", "Gone", 200, 210,
        ))
        .await
        .expect("insert dead");

    // 3. Target + merged entity in ns_beta.
    let e_target_id = Uuid::new_v4();
    entities
        .upsert_entity(Entity::minimal(
            e_target_id,
            "ns_beta",
            "concept",
            "Target",
            300,
            310,
        ))
        .await
        .expect("insert target");
    let e_merged_id = Uuid::new_v4();
    let merge_event_id = Uuid::new_v4();
    let mut e_merged = Entity::minimal(e_merged_id, "ns_beta", "concept", "Merged", 320, 330);
    e_merged.merged_into = Some(e_target_id);
    e_merged.merge_event_id = Some(merge_event_id);
    entities
        .upsert_entity(e_merged)
        .await
        .expect("insert merged");
    assert!(entities
        .delete_entity(e_merged_id, DeleteMode::Soft)
        .await
        .expect("soft delete merged"));

    // Keys and aliases across both namespaces.
    {
        let mut writer = sqlite_a.sql().writer().await.expect("sqlite writer");
        writer
            .execute_script(format!(
                "INSERT INTO entity_keys (namespace, kind, key, entity_id, created_at) \
                 VALUES ('ns_alpha', 'concept', 'k-live', '{e_v4_id}', 101), \
                        ('ns_alpha', 'concept', 'k-dead', '{e_dead_id}', 201), \
                        ('ns_beta', 'concept', 'k-target', '{e_target_id}', 301); \
                 INSERT INTO entity_aliases (namespace, entity_id, alias, origin, created_at) \
                 VALUES ('ns_alpha', '{e_v4_id}', 'alpha', 'caller', 102), \
                        ('ns_alpha', '{e_v4_id}', 'Alpha — 日本語', 'rename', 121), \
                        ('ns_beta', '{e_target_id}', 'Merged', 'merge', 340);"
            ))
            .await
            .expect("seed sqlite keys and aliases");
    }
    assert!(entities
        .delete_entity(e_dead_id, DeleteMode::Soft)
        .await
        .expect("soft delete e_dead"));

    // Notes with nested JSON properties, external_id, non-ASCII, embedded newline, and tombstone.
    let n_alpha_id = Uuid::new_v4();
    let mut n_alpha = Note::new("ns_alpha", "message", "Hello café\nSecond line — テスト")
        .with_name("Note Alpha");
    n_alpha.id = n_alpha_id;
    n_alpha.created_at = 500;
    n_alpha.updated_at = 510;
    n_alpha.salience = Some(0.875);
    n_alpha.decay_factor = Some(0.25);
    n_alpha.expires_at = Some(9999);
    n_alpha.key = Some("nk-alpha".to_owned());
    n_alpha.properties = Some(serde_json::json!({
        "external_id": "ext-sq-pg-001",
        "channel_kind": "email",
        "channel_slug": "inbox",
        "next_attempt_at": "2026-12-11T12:30:00Z",
        "meta": {"author": "José", "tags": ["a", "b"], "depth": 2}
    }));
    notes.upsert_note(n_alpha).await.expect("upsert n_alpha");
    assert!(notes
        .set_note_property(n_alpha_id, "reviewed", serde_json::json!(true), 520)
        .await
        .expect("patch n_alpha"));

    let n_beta_id = Uuid::new_v4();
    let mut n_beta = Note::new("ns_beta", "observation", "Beta note");
    n_beta.id = n_beta_id;
    n_beta.created_at = 600;
    n_beta.updated_at = 600;
    notes.upsert_note(n_beta).await.expect("upsert n_beta");
    assert!(notes
        .delete_note(n_beta_id, DeleteMode::Soft)
        .await
        .expect("soft delete n_beta"));

    // Edges with weights, metadata, target_backend, and tombstone.
    let t1 = Utc.timestamp_micros(700).unwrap();
    let t2 = Utc.timestamp_micros(750).unwrap();
    let edge_alpha_id = LinkId::from(Uuid::new_v4());
    let edge_alpha = Edge {
        id: edge_alpha_id,
        namespace: "ns_alpha".to_owned(),
        source_id: e_v4_id,
        target_id: n_alpha_id,
        relation: EdgeRelation::Supports,
        weight: 0.625,
        created_at: t1,
        updated_at: t2,
        deleted_at: None,
        metadata: Some(serde_json::json!({
            "reason": "linked\nwith detail",
            "nested": {"confidence": 0.9}
        })),
        target_backend: Some("primary".to_owned()),
    };
    let edge_beta_id = LinkId::from(Uuid::new_v4());
    let edge_beta = Edge {
        id: edge_beta_id,
        namespace: "ns_beta".to_owned(),
        source_id: e_merged_id,
        target_id: e_target_id,
        relation: EdgeRelation::DerivedFrom,
        weight: 0.5,
        created_at: t1,
        updated_at: t1,
        deleted_at: None,
        metadata: None,
        target_backend: None,
    };
    graph
        .upsert_edges(vec![edge_alpha, edge_beta])
        .await
        .expect("upsert edges");
    assert!(graph
        .delete_edge(edge_beta_id, DeleteMode::Soft)
        .await
        .expect("soft delete edge_beta"));

    // Events with observations and attribution.
    let mut ev1 = Event::new(
        "ns_alpha",
        "create",
        EventKind::EntityCreated,
        SubstrateKind::Entity,
        "tester",
    )
    .with_outcome(EventOutcome::Success)
    .with_target(e_v4_id)
    .with_payload(serde_json::json!({"name": "Alpha — 日本語\nv1"}));
    ev1.created_at = 800;
    ev1.op_index = Some(0);
    ev1.ref_resolution = Some(RefResolution::Literal);

    let mut ev2 = Event::new(
        "ns_beta",
        "link",
        EventKind::LinkCreated,
        SubstrateKind::Entity,
        "tester",
    )
    .with_outcome(EventOutcome::Success)
    .with_target(Uuid::from(edge_beta_id))
    .with_profile_state_version(3)
    .with_session_id(Uuid::new_v4())
    .with_aggregate("kg", e_target_id)
    .with_payload(serde_json::json!({
        "source_id": e_merged_id.to_string(),
        "target_id": e_target_id.to_string(),
        "source_kind": "entity",
        "target_kind": "entity"
    }));
    ev2.created_at = 810;
    events
        .append_events(vec![ev1, ev2])
        .await
        .expect("append events");

    // SQLite A -> NDJSON -> Postgres -> NDJSON -> SQLite B.
    let ndjson_1 = TransferStore::export_ndjson(&sqlite_a)
        .await
        .expect("export sqlite_a");
    let report_sqlite_a = parity_report(&sqlite_a).await.expect("parity sqlite_a");

    let pg_stores = PostgresStores::new(
        PostgresStore::open(&url, &pg_schema, OpenMode::ReadWrite)
            .await
            .expect("open pg"),
    );
    take_test_claim(&pg_stores, "xfer-sqlite-pg", "holder").await;
    TransferStore::import_ndjson(&pg_stores, &ndjson_1)
        .await
        .expect("import pg");
    let report_pg = parity_report(&pg_stores).await.expect("parity pg");
    assert_eq!(
        report_sqlite_a, report_pg,
        "parity report must match across SQLite and Postgres"
    );

    let ndjson_2 = TransferStore::export_ndjson(&pg_stores)
        .await
        .expect("export pg");
    assert_eq!(
        ndjson_1, ndjson_2,
        "NDJSON exported from Postgres must be byte-identical to SQLite export"
    );

    TransferStore::import_ndjson(&sqlite_b, &ndjson_2)
        .await
        .expect("import sqlite_b");
    let report_sqlite_b = parity_report(&sqlite_b).await.expect("parity sqlite_b");
    assert_eq!(report_sqlite_a, report_sqlite_b);

    assert_eq!(
        dump_sqlite_core_tables(&sqlite_a).await,
        dump_sqlite_core_tables(&sqlite_b).await,
        "first and last SQLite stores must match row for row in all six tables"
    );

    // Mutate one field in one row on Postgres and verify parity report differs
    // in exactly that namespace and table.
    assert!(pg_stores
        .set_note_property(n_alpha_id, "drift", serde_json::json!("changed"), 950)
        .await
        .expect("mutate pg note"));
    let report_pg_mutated = parity_report(&pg_stores).await.expect("parity pg mutated");
    assert_eq!(
        report_sqlite_a.differences(&report_pg_mutated),
        vec![("ns_alpha".to_owned(), TransferTable::Notes)]
    );

    drop(pg_stores);
    let mut admin = PostgresStore::open(&url, &pg_schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn postgres_to_sqlite_to_postgres_round_trip_preserves_rows_and_parity() {
    use chrono::{TimeZone, Utc};
    use khive_db::StorageBackend;
    use khive_storage::{
        parity_report, Attachment, AttachmentSubstrate, ContentRef, DeleteMode, Edge, EdgeRelation,
        Entity, Event, EventOutcome, EventStore, GraphStore, LinkId, Note, NoteStore,
        SubstrateKind, TransferStore, TransferTable,
    };
    use khive_types::{EventKind, RefResolution};

    let Some(url) = live_url() else { return };
    let schema_a = fresh_schema("pg_sq_pg_a");
    let schema_b = fresh_schema("pg_sq_pg_b");

    let mut raw_a = PostgresStore::open(&url, &schema_a, OpenMode::ReadWrite)
        .await
        .expect("open raw_a");
    let mut raw_b = PostgresStore::open(&url, &schema_b, OpenMode::ReadWrite)
        .await
        .expect("open raw_b");

    let pg_a = PostgresStores::new(
        PostgresStore::open(&url, &schema_a, OpenMode::ReadWrite)
            .await
            .expect("open pg_a"),
    );
    let pg_b = PostgresStores::new(
        PostgresStore::open(&url, &schema_b, OpenMode::ReadWrite)
            .await
            .expect("open pg_b"),
    );
    take_test_claim(&pg_a, "xfer-pg-a", "holder").await;
    take_test_claim(&pg_b, "xfer-pg-b", "holder").await;

    // 1. Entity updated three times (version 4) with non-ASCII, newline, and canonical content_ref.
    let e_v4_id = Uuid::new_v4();
    let content_ref_hex = "ef".repeat(32);
    let e_v4 = Entity::minimal(e_v4_id, "ns_alpha", "concept", "Alpha — 日本語", 100, 110)
        .with_entity_type(Some("term"))
        .with_description("first line\nsecond line with café")
        .with_properties(serde_json::json!({
            "nested": {"x": 1, "label": "αβγ"},
            "flag": true
        }))
        .with_tags(vec!["tag-1".to_owned(), "tag-2".to_owned()]);
    pg_a.upsert_entity(e_v4.clone()).await.expect("insert v1");
    let mut e_v2 = e_v4.clone();
    e_v2.name = "Alpha v2 — 日本語".to_owned();
    e_v2.updated_at = 120;
    pg_a.upsert_entity(e_v2).await.expect("update v2");
    let mut e_v3 = e_v4.clone();
    e_v3.name = "Alpha v3 — 日本語".to_owned();
    e_v3.updated_at = 130;
    pg_a.upsert_entity(e_v3).await.expect("update v3");

    // 2. Soft-deleted entity in ns_alpha.
    let e_dead_id = Uuid::new_v4();
    pg_a.upsert_entity(Entity::minimal(
        e_dead_id, "ns_alpha", "concept", "Gone", 200, 210,
    ))
    .await
    .expect("insert dead");

    // 3. Target + merged entity in ns_beta.
    let e_target_id = Uuid::new_v4();
    pg_a.upsert_entity(Entity::minimal(
        e_target_id,
        "ns_beta",
        "concept",
        "Target",
        300,
        310,
    ))
    .await
    .expect("insert target");
    let e_merged_id = Uuid::new_v4();
    let merge_event_id = Uuid::new_v4();
    let mut e_merged = Entity::minimal(e_merged_id, "ns_beta", "concept", "Merged", 320, 330);
    e_merged.merged_into = Some(e_target_id);
    e_merged.merge_event_id = Some(merge_event_id);
    pg_a.upsert_entity(e_merged).await.expect("insert merged");
    assert!(pg_a
        .delete_entity(e_merged_id, DeleteMode::Soft)
        .await
        .expect("soft delete merged"));

    // Advance e_v4 to version 4 with canonical content_ref and seed keys & aliases.
    pg_a.insert_attachment(Attachment {
        record_uuid: e_v4_id,
        substrate: AttachmentSubstrate::Entity,
        role: "content".to_owned(),
        content_ref: ContentRef::from_hex(content_ref_hex.clone()).expect("valid content_ref"),
        media_type: None,
        size_bytes: None,
        created_at: 100,
    })
    .await
    .expect("seed pg content attachment");
    {
        let tx = raw_a
            .write_transaction("seed_pg_fixture")
            .await
            .expect("tx");
        tx.batch_execute(&format!(
            "UPDATE \"{schema_a}\".entities \
             SET content_ref = '{content_ref_hex}', updated_at = 140, version = 4 \
             WHERE id = '{e_v4_id}'; \
             INSERT INTO \"{schema_a}\".entity_keys (namespace, kind, key, entity_id, created_at) \
             VALUES ('ns_alpha', 'concept', 'k-live', '{e_v4_id}', 101), \
                    ('ns_alpha', 'concept', 'k-dead', '{e_dead_id}', 201), \
                    ('ns_beta', 'concept', 'k-target', '{e_target_id}', 301); \
             INSERT INTO \"{schema_a}\".entity_aliases (namespace, entity_id, alias, origin, created_at) \
             VALUES ('ns_alpha', '{e_v4_id}', 'alpha', 'caller', 102), \
                    ('ns_alpha', '{e_v4_id}', 'Alpha — 日本語', 'rename', 121), \
                    ('ns_beta', '{e_target_id}', 'Merged', 'merge', 340);"
        ))
        .await
        .expect("seed pg keys and aliases");
        tx.commit().await.expect("commit seed");
    }
    assert!(pg_a
        .delete_entity(e_dead_id, DeleteMode::Soft)
        .await
        .expect("soft delete e_dead"));

    // Notes with nested JSON properties, external_id, non-ASCII, embedded newline, and tombstone.
    let n_alpha_id = Uuid::new_v4();
    let mut n_alpha = Note::new("ns_alpha", "message", "Hello café\nSecond line — テスト")
        .with_name("Note Alpha");
    n_alpha.id = n_alpha_id;
    n_alpha.created_at = 500;
    n_alpha.updated_at = 510;
    n_alpha.salience = Some(0.875);
    n_alpha.decay_factor = Some(0.25);
    n_alpha.expires_at = Some(9999);
    n_alpha.key = Some("nk-alpha".to_owned());
    n_alpha.properties = Some(serde_json::json!({
        "external_id": "ext-pg-sq-001",
        "channel_kind": "email",
        "channel_slug": "inbox",
        "next_attempt_at": "2026-12-11T12:30:00Z",
        "meta": {"author": "José", "tags": ["a", "b"], "depth": 2}
    }));
    pg_a.upsert_note(n_alpha).await.expect("upsert n_alpha");
    assert!(pg_a
        .set_note_property(n_alpha_id, "reviewed", serde_json::json!(true), 520)
        .await
        .expect("patch n_alpha"));

    let n_beta_id = Uuid::new_v4();
    let mut n_beta = Note::new("ns_beta", "observation", "Beta note");
    n_beta.id = n_beta_id;
    n_beta.created_at = 600;
    n_beta.updated_at = 600;
    pg_a.upsert_note(n_beta).await.expect("upsert n_beta");
    assert!(pg_a
        .delete_note(n_beta_id, DeleteMode::Soft)
        .await
        .expect("soft delete n_beta"));

    // Edges with weights, metadata, target_backend, and tombstone.
    let t1 = Utc.timestamp_micros(700).unwrap();
    let t2 = Utc.timestamp_micros(750).unwrap();
    let edge_alpha_id = LinkId::from(Uuid::new_v4());
    let edge_alpha = Edge {
        id: edge_alpha_id,
        namespace: "ns_alpha".to_owned(),
        source_id: e_v4_id,
        target_id: n_alpha_id,
        relation: EdgeRelation::Supports,
        weight: 0.625,
        created_at: t1,
        updated_at: t2,
        deleted_at: None,
        metadata: Some(serde_json::json!({
            "reason": "linked\nwith detail",
            "nested": {"confidence": 0.9}
        })),
        target_backend: Some("primary".to_owned()),
    };
    let edge_beta_id = LinkId::from(Uuid::new_v4());
    let edge_beta = Edge {
        id: edge_beta_id,
        namespace: "ns_beta".to_owned(),
        source_id: e_merged_id,
        target_id: e_target_id,
        relation: EdgeRelation::DerivedFrom,
        weight: 0.5,
        created_at: t1,
        updated_at: t1,
        deleted_at: None,
        metadata: None,
        target_backend: None,
    };
    pg_a.upsert_edges(vec![edge_alpha, edge_beta])
        .await
        .expect("upsert edges");
    assert!(pg_a
        .delete_edge(edge_beta_id, DeleteMode::Soft)
        .await
        .expect("soft delete edge_beta"));

    // Events with observations and attribution.
    let mut ev1 = Event::new(
        "ns_alpha",
        "create",
        EventKind::EntityCreated,
        SubstrateKind::Entity,
        "tester",
    )
    .with_outcome(EventOutcome::Success)
    .with_target(e_v4_id)
    .with_payload(serde_json::json!({"name": "Alpha — 日本語\nv1"}));
    ev1.created_at = 800;
    ev1.op_index = Some(0);
    ev1.ref_resolution = Some(RefResolution::Literal);

    let mut ev2 = Event::new(
        "ns_beta",
        "link",
        EventKind::LinkCreated,
        SubstrateKind::Entity,
        "tester",
    )
    .with_outcome(EventOutcome::Success)
    .with_target(Uuid::from(edge_beta_id))
    .with_profile_state_version(3)
    .with_session_id(Uuid::new_v4())
    .with_aggregate("kg", e_target_id)
    .with_payload(serde_json::json!({
        "source_id": e_merged_id.to_string(),
        "target_id": e_target_id.to_string(),
        "source_kind": "entity",
        "target_kind": "entity"
    }));
    ev2.created_at = 810;
    pg_a.append_events(vec![ev1, ev2])
        .await
        .expect("append events");

    // Postgres A -> NDJSON -> SQLite -> NDJSON -> Postgres B.
    let ndjson_1 = TransferStore::export_ndjson(&pg_a)
        .await
        .expect("export pg_a");
    let report_pg_a = parity_report(&pg_a).await.expect("parity pg_a");

    let sqlite_mid = StorageBackend::memory().expect("open sqlite_mid");
    sqlite_mid
        .prepare_core_schema()
        .expect("migrate sqlite_mid");
    TransferStore::import_ndjson(&sqlite_mid, &ndjson_1)
        .await
        .expect("import sqlite_mid");
    let report_sqlite = parity_report(&sqlite_mid).await.expect("parity sqlite_mid");
    assert_eq!(
        report_pg_a, report_sqlite,
        "parity report must match across Postgres and SQLite"
    );

    let ndjson_2 = TransferStore::export_ndjson(&sqlite_mid)
        .await
        .expect("export sqlite_mid");
    assert_eq!(
        ndjson_1, ndjson_2,
        "NDJSON exported from SQLite must be byte-identical to Postgres export"
    );

    TransferStore::import_ndjson(&pg_b, &ndjson_2)
        .await
        .expect("import pg_b");
    let report_pg_b = parity_report(&pg_b).await.expect("parity pg_b");
    assert_eq!(report_pg_a, report_pg_b);

    assert_eq!(
        dump_postgres_core_tables(&mut raw_a).await,
        dump_postgres_core_tables(&mut raw_b).await,
        "first and last Postgres schemas must match row for row in all six tables"
    );

    // Mutate one field in one row on SQLite and verify parity report differs
    // in exactly that namespace and table.
    let mid_entities = sqlite_mid
        .entities_for_namespace("ns_beta")
        .expect("entities");
    let mut mutated_target = mid_entities
        .get_entity(e_target_id)
        .await
        .expect("get target")
        .expect("present");
    mutated_target.description = Some("changed one field".to_owned());
    mutated_target.updated_at = 999;
    mid_entities
        .upsert_entity(mutated_target)
        .await
        .expect("update target");
    let report_sqlite_mutated = parity_report(&sqlite_mid)
        .await
        .expect("parity sqlite mutated");
    assert_eq!(
        report_pg_a.differences(&report_sqlite_mutated),
        vec![("ns_beta".to_owned(), TransferTable::Entities)]
    );

    drop(pg_b);
    drop(pg_a);
    drop_schema(&mut raw_b).await;
    drop_schema(&mut raw_a).await;
}

#[tokio::test]
async fn write_unit_commit_and_pooled_tx_dropped_after_one_poll_heal_and_recover() {
    use khive_db_postgres::PoolStatus;
    use khive_storage::Entity;

    let Some(url) = live_url() else { return };
    let schema = fresh_schema("live_cancel_heal");
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open admin");

    let stores = PostgresStores::with_pool_cap(
        PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open stores"),
        1,
    );
    take_test_claim(&stores, "live-cancel-heal", "holder").await;

    async fn poll_once_and_drop<F: std::future::Future>(fut: F) {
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
            "future must suspend at its network await on first poll"
        );
    }

    let make_entity = |name: &str| Entity {
        id: Uuid::new_v4(),
        namespace: "default".to_owned(),
        kind: "concept".to_owned(),
        entity_type: None,
        name: name.to_owned(),
        description: None,
        properties: None,
        tags: Vec::new(),
        created_at: 1_000,
        updated_at: 1_000,
        version: 1,
        deleted_at: None,
        merged_into: None,
        merge_event_id: None,
        content_ref: None,
        aliases: Vec::new(),
    };

    // 1. PgWriteUnit::commit polled once and dropped: fresh write succeeds, dropped row is
    // atomically present or absent across independent connections.
    let dropped_entity = make_entity("live-dropped-commit");
    let dropped_id = dropped_entity.id;
    let unit = stores.write_unit().await.expect("open unit");
    unit.upsert_entity(dropped_entity)
        .await
        .expect("upsert in unit");
    poll_once_and_drop(unit.commit()).await;

    let fresh = make_entity("live-fresh-after-commit-drop");
    let fresh_id = fresh.id;
    stores
        .upsert_entity(fresh)
        .await
        .expect("fresh write after dropped commit");
    assert_eq!(
        count(
            &mut admin,
            &format!("SELECT count(*) FROM \"{schema}\".entities WHERE id = '{fresh_id}'")
        )
        .await,
        1
    );
    let dropped_on_admin = count(
        &mut admin,
        &format!("SELECT count(*) FROM \"{schema}\".entities WHERE id = '{dropped_id}'"),
    )
    .await
        == 1;
    let dropped_on_stores = stores
        .get_entity(dropped_id)
        .await
        .expect("read dropped entity")
        .is_some();
    assert_eq!(dropped_on_admin, dropped_on_stores);

    // 2. Dropping PgWriteUnit::commit marks the connection so the next checkout enters HealingSlot
    // (dropping that checkout mid-heal discards the connection to open=0).
    let unit2 = stores.write_unit().await.expect("open second unit");
    unit2
        .upsert_entity(make_entity("live-dropped-commit-heal-check"))
        .await
        .expect("upsert in second unit");
    poll_once_and_drop(unit2.commit()).await;
    poll_once_and_drop(stores.get_entity(Uuid::new_v4())).await;
    assert_eq!(
        stores.pool_status(),
        PoolStatus {
            open: 0,
            idle: 0,
            cap: 1,
        }
    );

    // Replacement connection opens cleanly and serves writes.
    let recovered = make_entity("live-recovered-write");
    let recovered_id = recovered.id;
    stores
        .upsert_entity(recovered)
        .await
        .expect("write after healing discard");
    assert_eq!(
        count(
            &mut admin,
            &format!("SELECT count(*) FROM \"{schema}\".entities WHERE id = '{recovered_id}'")
        )
        .await,
        1
    );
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
async fn schema_at_migration_006_upgrades_to_007_and_read_only_refuses_while_pending() {
    use tokio_postgres::types::Type;

    let Some(url) = live_url() else { return };
    let target_schema = fresh_schema("upg_006_007");
    let witness_schema = fresh_schema("upg_007_wit");
    let mut witness = PostgresStore::open(&url, &witness_schema, OpenMode::ReadWrite)
        .await
        .expect("open witness");

    let s = format!("\"{target_schema}\"");
    let mut applied_versions = Vec::new();
    {
        let tx = witness
            .write_transaction("bootstrap_006")
            .await
            .expect("tx");
        tx.batch_execute(&format!(
            "CREATE SCHEMA {s}; \
             CREATE TABLE {s}.{LEDGER_TABLE} ( \
                 version BIGINT PRIMARY KEY, \
                 name TEXT NOT NULL, \
                 checksum TEXT NOT NULL, \
                 applied_at TIMESTAMPTZ NOT NULL DEFAULT now() \
             );"
        ))
        .await
        .expect("create schema and ledger");
        for migration in MIGRATIONS.iter().filter(|m| m.version < 7) {
            let checksum = migration.checksum();
            tx.batch_execute(&migration.render(&target_schema))
                .await
                .expect("apply pre-007 migration");
            tx.query_typed(
                &format!(
                    "INSERT INTO {s}.{LEDGER_TABLE} (version, name, checksum) VALUES ($1, $2, $3)"
                ),
                &[
                    (&migration.version, Type::INT8),
                    (&migration.name, Type::TEXT),
                    (&checksum, Type::TEXT),
                ],
            )
            .await
            .expect("record pre-007 migration");
            applied_versions.push(migration.version);
        }
        tx.commit().await.expect("commit bootstrap");
    }
    assert_eq!(applied_versions, vec![1, 2, 4, 5, 6]);

    // Read-only open refuses a schema at versions 1, 2, 4, 5, 6 while migration 7 is pending.
    match PostgresStore::open(&url, &target_schema, OpenMode::ReadOnly).await {
        Err(StorageError::Conflict {
            operation, message, ..
        }) => {
            assert_eq!(operation, "postgres_schema_version");
            assert!(message.contains("migration 7 (attachments)"), "{message}");
            assert!(message.contains("is not applied"), "{message}");
        }
        other => panic!("expected missing-migration Conflict on read-only open, got {other:?}"),
    }

    // Read-write open applies migration 7 cleanly, and a second open is idempotent.
    let mut upgraded = PostgresStore::open(&url, &target_schema, OpenMode::ReadWrite)
        .await
        .expect("upgrade to 007");
    let again = PostgresStore::open(&url, &target_schema, OpenMode::ReadWrite)
        .await
        .expect("idempotent reopen");
    drop(again);

    let held = upgraded.applied_migrations().await.expect("applied");
    let expected: Vec<(i64, String)> = MIGRATIONS
        .iter()
        .map(|m| (m.version, m.checksum()))
        .collect();
    assert_eq!(held, expected);

    // Verify attachments table, content_ref index, and untouched entities.content_ref column.
    {
        let tx = upgraded.read_transaction().await.expect("read");
        let att_regclass = format!("{s}.attachments");
        let idx_regclass = format!("{s}.idx_attachments_content_ref");
        assert!(tx
            .query_typed(
                "SELECT to_regclass($1) IS NOT NULL",
                &[(&att_regclass, Type::TEXT)]
            )
            .await
            .expect("check table")[0]
            .get::<_, bool>(0));
        assert!(tx
            .query_typed(
                "SELECT to_regclass($1) IS NOT NULL",
                &[(&idx_regclass, Type::TEXT)]
            )
            .await
            .expect("check index")[0]
            .get::<_, bool>(0));
        let has_entity_content_ref = tx
            .query_typed(
                "SELECT EXISTS ( \
                     SELECT 1 FROM information_schema.columns \
                     WHERE table_schema = $1 AND table_name = 'entities' \
                       AND column_name = 'content_ref' \
                 )",
                &[(&target_schema, Type::TEXT)],
            )
            .await
            .expect("check entities.content_ref")[0]
            .get::<_, bool>(0);
        assert!(
            has_entity_content_ref,
            "entities.content_ref must remain intact"
        );
        tx.commit().await.expect("commit read");
    }

    // Read-only open now succeeds.
    let ro = PostgresStore::open(&url, &target_schema, OpenMode::ReadOnly)
        .await
        .expect("ro after 007");
    drop(ro);

    drop_schema(&mut upgraded).await;
    drop_schema(&mut witness).await;
}

#[tokio::test]
async fn attachments_table_constraints_enforce_sqlite_rules_on_postgres() {
    use tokio_postgres::types::Type;

    let Some(url) = live_url() else { return };
    let schema = fresh_schema("att_chk");
    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open");
    let s = format!("\"{schema}\"");
    let valid_hex = "0123456789abcdef".repeat(4);

    // Valid edge cases: printable ASCII boundaries (' ', '~'), U+00A0, non-ASCII, size_bytes = 0, NULLs.
    {
        let tx = store.write_transaction("valid_rows").await.expect("tx");
        let sql = format!(
            "INSERT INTO {s}.attachments \
               (record_uuid, substrate, role, content_ref, media_type, size_bytes, created_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7)"
        );
        for (idx, (substrate, role, media_type, size_bytes)) in [
            ("entity", " ", Some("text/plain"), Some(0_i64)),
            ("entity", "~", None, None),
            (
                "note",
                "\u{00a0}",
                Some("application/octet-stream"),
                Some(42_i64),
            ),
            ("note", "日本語-role", None, Some(1_i64)),
        ]
        .into_iter()
        .enumerate()
        {
            let uuid = format!("00000000-0000-4000-8000-00000000000{idx}");
            let created_at = 100 + idx as i64;
            tx.query_typed(
                &sql,
                &[
                    (&uuid, Type::TEXT),
                    (&substrate, Type::TEXT),
                    (&role, Type::TEXT),
                    (&valid_hex, Type::TEXT),
                    (&media_type, Type::TEXT),
                    (&size_bytes, Type::INT8),
                    (&created_at, Type::INT8),
                ],
            )
            .await
            .unwrap_or_else(|e| panic!("valid row {idx} failed: {e}"));
        }
        tx.commit().await.expect("commit valid");
    }

    // Invalid rows must each violate their exact named constraint.
    struct InvalidRow<'a> {
        record_uuid: &'a str,
        substrate: &'a str,
        role: &'a str,
        content_ref: &'a str,
        size_bytes: Option<i64>,
        constraint: &'a str,
    }
    let bad_upper = "A".repeat(64);
    let bad_non_hex = format!("{}g", "a".repeat(63));
    let bad_newline = format!("{valid_hex}\n");
    let invalid_cases = [
        InvalidRow {
            record_uuid: "r1",
            substrate: "edge",
            role: "content",
            content_ref: &valid_hex,
            size_bytes: None,
            constraint: "attachments_substrate_check",
        },
        InvalidRow {
            record_uuid: "r2",
            substrate: "entity",
            role: "",
            content_ref: &valid_hex,
            size_bytes: None,
            constraint: "attachments_role_check",
        },
        InvalidRow {
            record_uuid: "r3",
            substrate: "entity",
            role: "\u{0001}",
            content_ref: &valid_hex,
            size_bytes: None,
            constraint: "attachments_role_check",
        },
        InvalidRow {
            record_uuid: "r4",
            substrate: "entity",
            role: "a\tb",
            content_ref: &valid_hex,
            size_bytes: None,
            constraint: "attachments_role_check",
        },
        InvalidRow {
            record_uuid: "r5",
            substrate: "entity",
            role: "a\nb",
            content_ref: &valid_hex,
            size_bytes: None,
            constraint: "attachments_role_check",
        },
        InvalidRow {
            record_uuid: "r6",
            substrate: "entity",
            role: "\u{001f}",
            content_ref: &valid_hex,
            size_bytes: None,
            constraint: "attachments_role_check",
        },
        InvalidRow {
            record_uuid: "r7",
            substrate: "entity",
            role: "\u{007f}",
            content_ref: &valid_hex,
            size_bytes: None,
            constraint: "attachments_role_check",
        },
        InvalidRow {
            record_uuid: "r8",
            substrate: "entity",
            role: "\u{0080}",
            content_ref: &valid_hex,
            size_bytes: None,
            constraint: "attachments_role_check",
        },
        InvalidRow {
            record_uuid: "r9",
            substrate: "entity",
            role: "\u{009f}",
            content_ref: &valid_hex,
            size_bytes: None,
            constraint: "attachments_role_check",
        },
        InvalidRow {
            record_uuid: "r10",
            substrate: "entity",
            role: "content",
            content_ref: "abc",
            size_bytes: None,
            constraint: "attachments_content_ref_check",
        },
        InvalidRow {
            record_uuid: "r11",
            substrate: "entity",
            role: "content",
            content_ref: &bad_upper,
            size_bytes: None,
            constraint: "attachments_content_ref_check",
        },
        InvalidRow {
            record_uuid: "r12",
            substrate: "entity",
            role: "content",
            content_ref: &bad_non_hex,
            size_bytes: None,
            constraint: "attachments_content_ref_check",
        },
        InvalidRow {
            record_uuid: "r13",
            substrate: "entity",
            role: "content",
            content_ref: &bad_newline,
            size_bytes: None,
            constraint: "attachments_content_ref_check",
        },
        InvalidRow {
            record_uuid: "r14",
            substrate: "note",
            role: "raw",
            content_ref: &valid_hex,
            size_bytes: Some(-1),
            constraint: "attachments_size_bytes_check",
        },
        InvalidRow {
            record_uuid: "00000000-0000-4000-8000-000000000000",
            substrate: "entity",
            role: " ",
            content_ref: &valid_hex,
            size_bytes: None,
            constraint: "attachments_pkey",
        },
    ];

    for case in invalid_cases {
        let tx = store.write_transaction("invalid_row").await.expect("tx");
        let sql = format!(
            "INSERT INTO {s}.attachments \
               (record_uuid, substrate, role, content_ref, media_type, size_bytes, created_at) \
             VALUES ($1, $2, $3, $4, NULL, $5, 1)"
        );
        let err = tx
            .query_typed(
                &sql,
                &[
                    (&case.record_uuid, Type::TEXT),
                    (&case.substrate, Type::TEXT),
                    (&case.role, Type::TEXT),
                    (&case.content_ref, Type::TEXT),
                    (&case.size_bytes, Type::INT8),
                ],
            )
            .await
            .expect_err("constraint must reject row");
        let db = err.as_db_error().expect("pg db error");
        assert_eq!(
            db.constraint(),
            Some(case.constraint),
            "rec={} role={:?} got db error {db:?}",
            case.record_uuid,
            case.role
        );
        drop(tx);
    }

    drop_schema(&mut store).await;
}

#[tokio::test]
async fn attachment_store_inserts_and_lists_in_stable_order() {
    use khive_storage::{Attachment, AttachmentSubstrate, ContentRef};

    let Some(url) = live_url() else { return };
    let schema = fresh_schema("att_store");
    let writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open rw");
    let stores = PostgresStores::new(writer);

    let id_a = Uuid::parse_str("00000000-0000-4000-8000-000000000001").unwrap();
    let id_b = Uuid::parse_str("00000000-0000-4000-8000-000000000002").unwrap();

    let a_thumb = Attachment {
        record_uuid: id_a,
        substrate: AttachmentSubstrate::Entity,
        role: "thumbnail".to_owned(),
        content_ref: ContentRef::from_hex("11".repeat(32)).unwrap(),
        media_type: Some("image/png".to_owned()),
        size_bytes: Some(256),
        created_at: 200,
    };
    let a_content = Attachment {
        record_uuid: id_a,
        substrate: AttachmentSubstrate::Entity,
        role: "content".to_owned(),
        content_ref: ContentRef::from_hex("22".repeat(32)).unwrap(),
        media_type: Some("text/markdown".to_owned()),
        size_bytes: Some(1024),
        created_at: 100,
    };
    let b_raw = Attachment {
        record_uuid: id_b,
        substrate: AttachmentSubstrate::Note,
        role: "raw".to_owned(),
        content_ref: ContentRef::from_hex("33".repeat(32)).unwrap(),
        media_type: None,
        size_bytes: None,
        created_at: 300,
    };

    // Reads work without a writer claim, while attachment inserts require an active claim.
    assert!(stores
        .list_all_attachments()
        .await
        .expect("list without claim")
        .is_empty());
    match stores.insert_attachment(b_raw.clone()).await {
        Err(StorageError::Conflict {
            operation, message, ..
        }) => {
            assert_eq!(operation, "insert_attachment");
            assert!(message.contains("has not taken"), "{message}");
        }
        other => panic!("expected Conflict without writer claim, got {other:?}"),
    }

    take_test_claim(&stores, "att-store", "holder").await;

    // Insert deliberately out of (record_uuid, role) order.
    stores
        .insert_attachment(b_raw.clone())
        .await
        .expect("insert b_raw");
    stores
        .insert_attachment(a_thumb.clone())
        .await
        .expect("insert a_thumb");
    stores
        .insert_attachment(a_content.clone())
        .await
        .expect("insert a_content");

    // Duplicate (record_uuid, role) is refused by name.
    match stores.insert_attachment(a_content.clone()).await {
        Err(StorageError::InvalidInput {
            operation, message, ..
        }) => {
            assert_eq!(operation, "insert_attachment");
            assert!(message.contains(&id_a.to_string()), "{message}");
            assert!(message.contains("content"), "{message}");
            assert!(message.contains("attachments_pkey"), "{message}");
        }
        other => panic!("expected InvalidInput on duplicate attachment, got {other:?}"),
    }

    // List from both read-write and read-only handles returns stable (record_uuid, role) ASC order.
    let expected = vec![a_content.clone(), a_thumb.clone(), b_raw.clone()];
    assert_eq!(
        stores.list_all_attachments().await.expect("list rw"),
        expected
    );

    let ro = PostgresStores::new(
        PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
            .await
            .expect("open ro"),
    );
    assert_eq!(ro.list_all_attachments().await.expect("list ro"), expected);

    // Read-only store refuses insert_attachment by name.
    match ro.insert_attachment(b_raw).await {
        Err(StorageError::Unsupported { operation, .. }) => {
            assert_eq!(operation, "insert_attachment");
        }
        other => panic!("expected Unsupported on read-only insert_attachment, got {other:?}"),
    }

    drop(ro);
    drop(stores);
    let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("admin");
    drop_schema(&mut admin).await;
}

#[tokio::test]
async fn sqlite_to_postgres_to_sqlite_and_postgres_to_postgres_round_trip_all_attachments() {
    use khive_db::StorageBackend;
    use khive_storage::{
        parity_report, Attachment, AttachmentSubstrate, ContentRef, Entity, Note, TransferStore,
        TransferTable,
    };

    let Some(url) = live_url() else { return };
    let pg_schema_a = fresh_schema("att_rt_a");
    let pg_schema_b = fresh_schema("att_rt_b");

    let sqlite_a = StorageBackend::memory().expect("sqlite_a");
    sqlite_a.prepare_core_schema().expect("migrate sqlite_a");
    let sqlite_b = StorageBackend::memory().expect("sqlite_b");
    sqlite_b.prepare_core_schema().expect("migrate sqlite_b");

    let entity_id = Uuid::new_v4();
    let note_id = Uuid::new_v4();
    let ref_content = ContentRef::from_hex("aa".repeat(32)).unwrap();
    let ref_second = ContentRef::from_hex("bb".repeat(32)).unwrap();
    let ref_note = ContentRef::from_hex("cc".repeat(32)).unwrap();
    let ref_nulls = ContentRef::from_hex("dd".repeat(32)).unwrap();

    let att_content = Attachment {
        record_uuid: entity_id,
        substrate: AttachmentSubstrate::Entity,
        role: "content".to_owned(),
        content_ref: ref_content.clone(),
        media_type: Some("text/markdown; charset=utf-8".to_owned()),
        size_bytes: Some(4096),
        created_at: 777, // Distinct from entity.created_at (100)
    };
    let att_second_role = Attachment {
        record_uuid: entity_id,
        substrate: AttachmentSubstrate::Entity,
        role: "preview".to_owned(),
        content_ref: ref_second.clone(),
        media_type: Some("image/webp".to_owned()),
        size_bytes: Some(2048),
        created_at: 888,
    };
    let att_note = Attachment {
        record_uuid: note_id,
        substrate: AttachmentSubstrate::Note,
        role: "raw".to_owned(),
        content_ref: ref_note.clone(),
        media_type: Some("application/json".to_owned()),
        size_bytes: Some(512),
        created_at: 999,
    };
    let att_nulls = Attachment {
        record_uuid: note_id,
        substrate: AttachmentSubstrate::Note,
        role: "checksum".to_owned(),
        content_ref: ref_nulls.clone(),
        media_type: None,
        size_bytes: None,
        created_at: 1111,
    };

    let entities = sqlite_a.entities_for_namespace("ns").expect("entities");
    let notes = sqlite_a.notes_for_namespace("ns").expect("notes");
    entities
        .upsert_entity_with_attachments(
            Entity::minimal(entity_id, "ns", "concept", "WithAttachments", 100, 150),
            vec![att_content.clone(), att_second_role.clone()],
        )
        .await
        .expect("seed entity and attachments");
    let mut note = Note::new("ns", "observation", "note body");
    note.id = note_id;
    note.created_at = 200;
    note.updated_at = 200;
    notes.upsert_note(note).await.expect("seed note");
    sqlite_a
        .attachments()
        .expect("attachments")
        .upsert_attachment(att_note.clone())
        .await
        .expect("seed note attachment");
    sqlite_a
        .attachments()
        .expect("attachments")
        .upsert_attachment(att_nulls.clone())
        .await
        .expect("seed null-metadata attachment");

    // 1. SQLite A -> Postgres A -> SQLite B.
    let ndjson_sq_a = TransferStore::export_ndjson(&sqlite_a)
        .await
        .expect("export sqlite_a");
    let report_sq_a = parity_report(&sqlite_a).await.expect("parity sqlite_a");
    assert_eq!(report_sq_a.attachments.total, 4);
    assert_eq!(report_sq_a.attachments.entity, 2);
    assert_eq!(report_sq_a.attachments.note, 2);

    let pg_a = PostgresStores::new(
        PostgresStore::open(&url, &pg_schema_a, OpenMode::ReadWrite)
            .await
            .expect("open pg_a"),
    );
    take_test_claim(&pg_a, "att-rt-a", "holder").await;
    let summary_pg_a = TransferStore::import_ndjson(&pg_a, &ndjson_sq_a)
        .await
        .expect("import pg_a");
    assert_eq!(summary_pg_a.attachments, 4);

    let ndjson_pg_a = TransferStore::export_ndjson(&pg_a)
        .await
        .expect("export pg_a");
    assert_eq!(
        ndjson_sq_a, ndjson_pg_a,
        "SQLite and Postgres NDJSON exports must be byte-identical"
    );
    let report_pg_a = parity_report(&pg_a).await.expect("parity pg_a");
    assert_eq!(report_sq_a, report_pg_a);

    // entities.content_ref on Postgres stays populated alongside the attachments table.
    let pg_entity = pg_a
        .get_entity(entity_id)
        .await
        .expect("get pg entity")
        .expect("entity present");
    assert_eq!(
        pg_entity.content_ref.as_deref(),
        Some(ref_content.to_string().as_str())
    );

    let summary_sq_b = TransferStore::import_ndjson(&sqlite_b, &ndjson_pg_a)
        .await
        .expect("import sqlite_b");
    assert_eq!(summary_sq_b.attachments, 4);

    let report_sq_b = parity_report(&sqlite_b).await.expect("parity sqlite_b");
    assert_eq!(report_sq_a, report_sq_b);
    assert!(report_sq_a.differences(&report_sq_b).is_empty());
    assert_eq!(
        dump_sqlite_core_tables(&sqlite_a).await,
        dump_sqlite_core_tables(&sqlite_b).await,
        "all seven attachment columns and all core tables must be byte-equal after SQLite->PG->SQLite"
    );

    // 2. Postgres A -> Postgres B round trip of the exact same rows.
    let pg_b = PostgresStores::new(
        PostgresStore::open(&url, &pg_schema_b, OpenMode::ReadWrite)
            .await
            .expect("open pg_b"),
    );
    take_test_claim(&pg_b, "att-rt-b", "holder").await;
    let summary_pg_b = TransferStore::import_ndjson(&pg_b, &ndjson_pg_a)
        .await
        .expect("import pg_b");
    assert_eq!(summary_pg_b.attachments, 4);

    let ndjson_pg_b = TransferStore::export_ndjson(&pg_b)
        .await
        .expect("export pg_b");
    assert_eq!(ndjson_pg_a, ndjson_pg_b);
    let report_pg_b = parity_report(&pg_b).await.expect("parity pg_b");
    assert_eq!(report_pg_a, report_pg_b);
    assert_eq!(
        pg_a.list_all_attachments().await.expect("list pg_a"),
        pg_b.list_all_attachments().await.expect("list pg_b")
    );

    let mut raw_a = PostgresStore::open(&url, &pg_schema_a, OpenMode::ReadWrite)
        .await
        .expect("raw_a");
    let mut raw_b = PostgresStore::open(&url, &pg_schema_b, OpenMode::ReadWrite)
        .await
        .expect("raw_b");
    assert_eq!(
        dump_postgres_core_tables(&mut raw_a).await,
        dump_postgres_core_tables(&mut raw_b).await
    );

    // 3. Deliberately altering media_type on Postgres makes the parity report differ.
    {
        let tx = raw_b
            .write_transaction("alter_media_type")
            .await
            .expect("tx");
        tx.batch_execute(&format!(
            "UPDATE \"{pg_schema_b}\".attachments SET media_type = 'text/plain' \
             WHERE record_uuid = '{entity_id}' AND role = 'content'"
        ))
        .await
        .expect("update media_type");
        tx.commit().await.expect("commit media_type");
    }
    let report_pg_b_altered = parity_report(&pg_b).await.expect("parity altered");
    assert_ne!(report_pg_a, report_pg_b_altered);
    assert_eq!(
        report_pg_a.differences(&report_pg_b_altered),
        vec![(String::new(), TransferTable::Attachments)]
    );

    drop(pg_b);
    drop(pg_a);
    drop_schema(&mut raw_b).await;
    drop_schema(&mut raw_a).await;
}

#[tokio::test]
async fn import_ndjson_refuses_invalid_attachments_count_mismatch_and_accepts_old_format() {
    use khive_db::StorageBackend;
    use khive_db_postgres::import_ndjson;
    use khive_storage::transfer::{
        ATTACHMENTS_CONTENT_REF_CONSTRAINT, ATTACHMENTS_PKEY_CONSTRAINT,
        ATTACHMENTS_ROLE_CONSTRAINT, ATTACHMENTS_SIZE_BYTES_CONSTRAINT,
        ATTACHMENTS_SUBSTRATE_CONSTRAINT,
    };
    use khive_storage::{AttachmentSubstrate, TransferStore};

    let Some(url) = live_url() else { return };

    // 1. Constraint violations refuse by name (record_uuid, role, constraint) and leave target unchanged.
    let schema_bad = fresh_schema("att_bad_imp");
    let mut store_bad = PostgresStore::open(&url, &schema_bad, OpenMode::ReadWrite)
        .await
        .expect("open bad");
    let entity_id = Uuid::new_v4();
    let valid_hex = "ab".repeat(32);
    let entity_line = serde_json::json!({
        "kind": "entity",
        "id": entity_id.to_string(),
        "namespace": "ns",
        "entity_kind": "concept",
        "entity_type": null,
        "name": "MustRollback",
        "description": null,
        "properties": null,
        "tags": [],
        "created_at": 10,
        "updated_at": 10,
        "version": 1,
        "deleted_at": null,
        "merged_into": null,
        "merge_event_id": null,
        "content_ref": null
    });

    let bad_streams: [(&str, String, &str); 5] = [
        (
            ATTACHMENTS_SUBSTRATE_CONSTRAINT,
            format!(
                "{entity_line}\n{}\n",
                serde_json::json!({
                    "kind": "attachment",
                    "record_uuid": entity_id.to_string(),
                    "substrate": "invalid_sub",
                    "role": "content",
                    "content_ref": valid_hex,
                    "media_type": null,
                    "size_bytes": 1,
                    "created_at": 10
                })
            ),
            "content",
        ),
        (
            ATTACHMENTS_ROLE_CONSTRAINT,
            format!(
                "{entity_line}\n{}\n",
                serde_json::json!({
                    "kind": "attachment",
                    "record_uuid": entity_id.to_string(),
                    "substrate": "entity",
                    "role": "bad\u{0007}role",
                    "content_ref": valid_hex,
                    "media_type": null,
                    "size_bytes": 1,
                    "created_at": 10
                })
            ),
            "bad",
        ),
        (
            ATTACHMENTS_CONTENT_REF_CONSTRAINT,
            format!(
                "{entity_line}\n{}\n",
                serde_json::json!({
                    "kind": "attachment",
                    "record_uuid": entity_id.to_string(),
                    "substrate": "entity",
                    "role": "content",
                    "content_ref": "not-64-hex",
                    "media_type": null,
                    "size_bytes": 1,
                    "created_at": 10
                })
            ),
            "content",
        ),
        (
            ATTACHMENTS_SIZE_BYTES_CONSTRAINT,
            format!(
                "{entity_line}\n{}\n",
                serde_json::json!({
                    "kind": "attachment",
                    "record_uuid": entity_id.to_string(),
                    "substrate": "entity",
                    "role": "content",
                    "content_ref": valid_hex,
                    "media_type": null,
                    "size_bytes": -5,
                    "created_at": 10
                })
            ),
            "content",
        ),
        (
            ATTACHMENTS_PKEY_CONSTRAINT,
            format!(
                "{entity_line}\n{}\n{}\n",
                serde_json::json!({
                    "kind": "attachment",
                    "record_uuid": entity_id.to_string(),
                    "substrate": "entity",
                    "role": "dup_role",
                    "content_ref": valid_hex,
                    "media_type": null,
                    "size_bytes": 1,
                    "created_at": 10
                }),
                serde_json::json!({
                    "kind": "attachment",
                    "record_uuid": entity_id.to_string(),
                    "substrate": "entity",
                    "role": "dup_role",
                    "content_ref": valid_hex,
                    "media_type": null,
                    "size_bytes": 2,
                    "created_at": 11
                })
            ),
            "dup_role",
        ),
    ];

    for (expected_constraint, stream, expected_role) in bad_streams {
        match import_ndjson(&mut store_bad, &stream).await {
            Err(StorageError::InvalidInput {
                operation, message, ..
            }) => {
                assert_eq!(operation, "import_ndjson");
                assert!(message.contains(&entity_id.to_string()), "{message}");
                assert!(message.contains(expected_role), "{message}");
                assert!(message.contains(expected_constraint), "{message}");
            }
            other => panic!("expected InvalidInput for {expected_constraint}, got {other:?}"),
        }
        assert_eq!(
            count(
                &mut store_bad,
                &format!("SELECT count(*) FROM \"{schema_bad}\".entities")
            )
            .await,
            0
        );
        assert_eq!(
            count(
                &mut store_bad,
                &format!("SELECT count(*) FROM \"{schema_bad}\".attachments")
            )
            .await,
            0
        );
    }

    // 2. Attachment count mismatch inside the import transaction fails and rolls back everything.
    {
        let s = format!("\"{schema_bad}\"");
        let tx = store_bad
            .write_transaction("install_drop_trigger")
            .await
            .expect("tx");
        tx.batch_execute(&format!(
            "CREATE FUNCTION {s}.test_drop_preview_attachment() RETURNS trigger \
             LANGUAGE plpgsql AS $$ \
             BEGIN \
                 IF NEW.role = 'preview' THEN \
                     RETURN NULL; \
                 END IF; \
                 RETURN NEW; \
             END; \
             $$; \
             CREATE TRIGGER test_drop_preview_attachment \
             BEFORE INSERT ON {s}.attachments \
             FOR EACH ROW EXECUTE FUNCTION {s}.test_drop_preview_attachment();"
        ))
        .await
        .expect("install drop trigger");
        tx.commit().await.expect("commit trigger");
    }
    let mismatch_stream = format!(
        "{entity_line}\n{}\n{}\n",
        serde_json::json!({
            "kind": "attachment",
            "record_uuid": entity_id.to_string(),
            "substrate": "entity",
            "role": "content",
            "content_ref": valid_hex,
            "media_type": "text/plain",
            "size_bytes": 10,
            "created_at": 10
        }),
        serde_json::json!({
            "kind": "attachment",
            "record_uuid": entity_id.to_string(),
            "substrate": "entity",
            "role": "preview",
            "content_ref": "cd".repeat(32),
            "media_type": "image/png",
            "size_bytes": 20,
            "created_at": 11
        })
    );
    match import_ndjson(&mut store_bad, &mismatch_stream).await {
        Err(StorageError::Conflict {
            operation, message, ..
        }) => {
            assert_eq!(operation, "import_ndjson");
            assert!(message.contains("attachment count mismatch"), "{message}");
        }
        other => panic!("expected Conflict on attachment count mismatch, got {other:?}"),
    }
    assert_eq!(
        count(
            &mut store_bad,
            &format!("SELECT count(*) FROM \"{schema_bad}\".entities")
        )
        .await,
        0,
        "count mismatch must roll back entity inserts"
    );
    assert_eq!(
        count(
            &mut store_bad,
            &format!("SELECT count(*) FROM \"{schema_bad}\".attachments")
        )
        .await,
        0,
        "count mismatch must roll back attachment inserts"
    );
    drop_schema(&mut store_bad).await;

    // 3. Old-format stream without attachment lines still imports on both Postgres and SQLite.
    let schema_old = fresh_schema("att_old_fmt");
    let mut store_old = PostgresStore::open(&url, &schema_old, OpenMode::ReadWrite)
        .await
        .expect("open old");
    let legacy_id = Uuid::new_v4();
    let legacy_hex = "ee".repeat(32);
    let old_stream = format!(
        "{}\n",
        serde_json::json!({
            "kind": "entity",
            "id": legacy_id.to_string(),
            "namespace": "ns",
            "entity_kind": "concept",
            "entity_type": null,
            "name": "LegacyEntity",
            "description": null,
            "properties": null,
            "tags": [],
            "created_at": 321,
            "updated_at": 321,
            "version": 1,
            "deleted_at": null,
            "merged_into": null,
            "merge_event_id": null,
            "content_ref": legacy_hex
        })
    );
    let pg_summary = import_ndjson(&mut store_old, &old_stream)
        .await
        .expect("import old stream on pg");
    assert_eq!(pg_summary.entities, 1);
    assert_eq!(pg_summary.attachments, 0);
    let pg_stores = PostgresStores::new(
        PostgresStore::open(&url, &schema_old, OpenMode::ReadOnly)
            .await
            .expect("open ro old"),
    );
    assert_eq!(
        pg_stores
            .get_entity(legacy_id)
            .await
            .expect("get legacy entity")
            .expect("present")
            .content_ref
            .as_deref(),
        Some(legacy_hex.as_str())
    );
    assert!(pg_stores
        .list_all_attachments()
        .await
        .expect("list old pg attachments")
        .is_empty());

    let sqlite_old = StorageBackend::memory().expect("sqlite_old");
    sqlite_old
        .prepare_core_schema()
        .expect("migrate sqlite_old");
    let sq_summary = TransferStore::import_ndjson(&sqlite_old, &old_stream)
        .await
        .expect("import old stream on sqlite");
    assert_eq!(sq_summary.entities, 1);
    assert_eq!(sq_summary.attachments, 0);
    let sq_atts = sqlite_old
        .attachments()
        .expect("attachments")
        .list_attachments(legacy_id)
        .await
        .expect("list legacy sqlite attachments");
    assert_eq!(sq_atts.len(), 1);
    assert_eq!(sq_atts[0].substrate, AttachmentSubstrate::Entity);
    assert_eq!(sq_atts[0].role, "content");
    assert_eq!(sq_atts[0].content_ref.to_string(), legacy_hex);
    assert_eq!(sq_atts[0].media_type, None);
    assert_eq!(sq_atts[0].size_bytes, None);
    assert_eq!(sq_atts[0].created_at, 321);

    drop(pg_stores);
    drop_schema(&mut store_old).await;

    // 4. A Postgres schema containing only an attachment row is non-empty and refuses import.
    let schema_solo = fresh_schema("att_solo_ne");
    let mut raw_solo = PostgresStore::open(&url, &schema_solo, OpenMode::ReadWrite)
        .await
        .expect("open solo");
    let solo_stores = PostgresStores::new(
        PostgresStore::open(&url, &schema_solo, OpenMode::ReadWrite)
            .await
            .expect("open solo stores"),
    );
    take_test_claim(&solo_stores, "att-solo", "holder").await;
    solo_stores
        .insert_attachment(khive_storage::Attachment {
            record_uuid: Uuid::new_v4(),
            substrate: AttachmentSubstrate::Note,
            role: "solo".to_owned(),
            content_ref: khive_storage::ContentRef::from_hex("ff".repeat(32)).unwrap(),
            media_type: None,
            size_bytes: None,
            created_at: 1,
        })
        .await
        .expect("seed solo attachment");
    match import_ndjson(&mut raw_solo, &old_stream).await {
        Err(StorageError::Conflict { operation, .. }) => assert_eq!(operation, "import_ndjson"),
        other => panic!("expected Conflict on attachment-only Postgres schema, got {other:?}"),
    }
    drop(solo_stores);
    drop_schema(&mut raw_solo).await;
}

/// The import is a restore path into an empty schema only: one row in entities,
/// in notes or in graph_edges is enough to refuse it, and the refusal comes
/// before any row of the stream lands.
#[tokio::test]
async fn ndjson_import_refuses_a_schema_holding_one_entity_note_or_edge_before_inserting() {
    use chrono::{TimeZone, Utc};
    use khive_db_postgres::export_ndjson;
    use khive_storage::{Edge, EdgeRelation, Entity, GraphStore, LinkId, Note, NoteStore};

    let Some(url) = live_url() else { return };
    let stream = format!(
        "{}\n",
        serde_json::json!({
            "kind": "entity",
            "id": Uuid::new_v4().to_string(),
            "namespace": "ns",
            "entity_kind": "concept",
            "entity_type": null,
            "name": "Entity",
            "description": null,
            "properties": null,
            "tags": [],
            "created_at": 10,
            "updated_at": 20,
            "version": 1,
            "deleted_at": null,
            "merged_into": null,
            "merge_event_id": null,
            "content_ref": null
        })
    );
    let core = [
        "entities",
        "entity_keys",
        "entity_aliases",
        "graph_edges",
        "notes",
        "events",
        "event_observations",
    ];
    for held in ["entities", "notes", "graph_edges"] {
        let schema = fresh_schema("xfer_held");
        let stores = PostgresStores::new(
            PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
                .await
                .expect("open stores"),
        );
        take_test_claim(&stores, "xfer-held", "holder").await;
        match held {
            "entities" => {
                stores
                    .upsert_entity(Entity::minimal(
                        Uuid::new_v4(),
                        "ns",
                        "concept",
                        "Held",
                        1,
                        1,
                    ))
                    .await
                    .expect("one entity");
            }
            "notes" => {
                stores
                    .upsert_note(Note::new("ns", "observation", "held"))
                    .await
                    .expect("one note");
            }
            _ => {
                let at = Utc.timestamp_micros(1).unwrap();
                stores
                    .upsert_edge(Edge {
                        id: LinkId::from(Uuid::new_v4()),
                        namespace: "ns".to_owned(),
                        source_id: Uuid::new_v4(),
                        target_id: Uuid::new_v4(),
                        relation: EdgeRelation::Supports,
                        weight: 1.0,
                        created_at: at,
                        updated_at: at,
                        deleted_at: None,
                        metadata: None,
                        target_backend: None,
                    })
                    .await
                    .expect("one edge");
            }
        }
        let mut raw = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("raw open");
        for table in core {
            assert_eq!(
                count(
                    &mut raw,
                    &format!("SELECT count(*) FROM \"{schema}\".{table}")
                )
                .await,
                i64::from(table == held),
                "{held}: the schema must hold that one row alone, {table} differs"
            );
        }
        let before = export_ndjson(&mut raw).await.expect("export before");

        match stores.import_ndjson(&stream).await {
            Err(StorageError::Conflict {
                operation, message, ..
            }) => {
                assert_eq!(operation, "import_ndjson");
                assert_eq!(message, "cannot import into a non-empty schema");
            }
            other => panic!("{held}: expected the non-empty refusal, got {other:?}"),
        }
        assert_eq!(
            export_ndjson(&mut raw).await.expect("export after"),
            before,
            "{held}: a refused import must leave the schema as it was"
        );

        drop(stores);
        drop_schema(&mut raw).await;
    }
}

#[path = "text_live/mod.rs"]
mod text_live;

mod vector_live {
    use std::num::NonZeroU32;

    use chrono::{TimeZone, Utc};
    use khive_db_postgres::{OpenMode, PostgresStore, PostgresStores};
    use khive_storage::{
        IndexRebuildScope, OrphanSweepConfig, PropertyFilter, PropertyOp, StorageCapability,
        StorageError, SubstrateKind, VectorIndexKind, VectorMetadataFilter, VectorRecord,
        VectorScanRequest, VectorSearchRequest, VectorStore, VectorStoreFactory,
    };
    use uuid::Uuid;

    use super::{count, drop_schema, fresh_schema, live_url};

    fn cosine_similarity(a: &[f32], b: &[f32]) -> f64 {
        let dot: f64 = a
            .iter()
            .zip(b.iter())
            .map(|(&x, &y)| f64::from(x) * f64::from(y))
            .sum();
        let norm_a: f64 = a
            .iter()
            .map(|&x| f64::from(x) * f64::from(x))
            .sum::<f64>()
            .sqrt();
        let norm_b: f64 = b
            .iter()
            .map(|&y| f64::from(y) * f64::from(y))
            .sum::<f64>()
            .sqrt();
        dot / (norm_a * norm_b)
    }

    fn search_request(
        query: Vec<f32>,
        top_k: u32,
        namespace: Option<&str>,
        kind: Option<SubstrateKind>,
    ) -> VectorSearchRequest {
        VectorSearchRequest {
            query_vectors: vec![query],
            top_k,
            namespace: namespace.map(str::to_owned),
            kind,
            embedding_model: None,
            filter: None,
            backend_hints: None,
        }
    }

    #[tokio::test]
    async fn vector_search_returns_exact_nearest_neighbours_with_computed_cosine_scores_and_tie_order(
    ) {
        let Some(url) = live_url() else { return };
        let schema = fresh_schema("vec_nn");
        let store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open read-write");
        let stores = PostgresStores::new(store);
        crate::common::take_test_claim(&stores, "vector-live-1", "holder").await;
        let vec_store = VectorStoreFactory::open(&stores, "demo_3d", "model-a", 3, "ns_a")
            .expect("open vector store");

        let query = vec![1.0_f32, 0.5, 0.0];
        let id_tie_lo = Uuid::from_u128(10);
        let id_tie_hi = Uuid::from_u128(20);
        let id_close = Uuid::from_u128(30);
        let id_mid = Uuid::from_u128(40);
        let id_ortho = Uuid::from_u128(50);
        let id_opp = Uuid::from_u128(60);

        let dataset: Vec<(Uuid, Vec<f32>)> = vec![
            (id_opp, vec![-2.0, -1.0, 0.0]),
            (id_ortho, vec![0.0, 0.0, 4.0]),
            (id_mid, vec![0.2, 0.9, 0.3]),
            (id_tie_hi, vec![2.0, 1.0, 0.0]),
            (id_close, vec![0.9, 0.3, 0.1]),
            (id_tie_lo, vec![1.0, 0.5, 0.0]),
        ];

        for (id, vec) in &dataset {
            vec_store
                .insert(
                    *id,
                    SubstrateKind::Note,
                    "ns_a",
                    "note.content",
                    vec![vec.clone()],
                )
                .await
                .expect("insert vector");
        }

        // Compute the expected ranking directly in the test from exact cosine similarity.
        let mut expected: Vec<(Uuid, f64)> = dataset
            .iter()
            .map(|(id, v)| (*id, cosine_similarity(&query, v)))
            .collect();
        expected.sort_by(|a, b| {
            b.1.total_cmp(&a.1)
                .then_with(|| a.0.to_string().cmp(&b.0.to_string()))
        });

        let hits = vec_store
            .search(search_request(
                query.clone(),
                6,
                None,
                Some(SubstrateKind::Note),
            ))
            .await
            .expect("nearest-neighbour search");
        assert_eq!(hits.len(), expected.len());
        for (idx, (hit, (exp_id, exp_score))) in hits.iter().zip(expected.iter()).enumerate() {
            assert_eq!(hit.subject_id, *exp_id, "mismatch at rank {}", idx + 1);
            assert_eq!(hit.rank, (idx + 1) as u32);
            assert!(
                (hit.score.to_f64() - exp_score).abs() < 1e-5,
                "score mismatch for {}: got {}, expected {}",
                hit.subject_id,
                hit.score.to_f64(),
                exp_score
            );
        }
        // The two collinear vectors tie at score 1.0 and must break by ascending UUID.
        assert_eq!(hits[0].subject_id, id_tie_lo);
        assert_eq!(hits[1].subject_id, id_tie_hi);
        assert!(hits[0].score > hits[2].score);
        assert!(hits[5].score.to_f64() < -0.99);

        // Top-k truncation and zero top_k.
        let top2 = vec_store
            .search(search_request(query.clone(), 2, None, None))
            .await
            .expect("top 2");
        assert_eq!(
            top2.iter().map(|h| h.subject_id).collect::<Vec<_>>(),
            vec![id_tie_lo, id_tie_hi]
        );
        assert!(vec_store
            .search(search_request(query.clone(), 0, None, None))
            .await
            .expect("top 0")
            .is_empty());

        // exclude_knowledge_atoms hint hides knowledge.atom entity vectors.
        let id_atom = Uuid::from_u128(70);
        let id_ent = Uuid::from_u128(71);
        vec_store
            .insert(
                id_atom,
                SubstrateKind::Entity,
                "ns_a",
                "knowledge.atom",
                vec![query.clone()],
            )
            .await
            .expect("insert atom");
        vec_store
            .insert(
                id_ent,
                SubstrateKind::Entity,
                "ns_a",
                "entity.body",
                vec![query.clone()],
            )
            .await
            .expect("insert entity");
        let mut req_no_atoms = search_request(query.clone(), 5, None, Some(SubstrateKind::Entity));
        req_no_atoms.backend_hints = Some(serde_json::json!({ "exclude_knowledge_atoms": true }));
        let entity_hits = vec_store.search(req_no_atoms).await.expect("no atoms");
        assert_eq!(
            entity_hits.iter().map(|h| h.subject_id).collect::<Vec<_>>(),
            vec![id_ent]
        );

        // Invalid queries fail cleanly (wrong dimensions, non-finite, zero vector).
        assert!(matches!(
            vec_store
                .search(search_request(vec![1.0, 0.0], 2, None, None))
                .await,
            Err(StorageError::InvalidInput {
                capability: StorageCapability::Vectors,
                ..
            })
        ));
        assert!(matches!(
            vec_store
                .search(search_request(vec![1.0, f32::NAN, 0.0], 2, None, None))
                .await,
            Err(StorageError::InvalidInput {
                capability: StorageCapability::Vectors,
                ..
            })
        ));
        assert!(matches!(
            vec_store
                .search(search_request(vec![0.0, 0.0, 0.0], 2, None, None))
                .await,
            Err(StorageError::Driver {
                capability: StorageCapability::Vectors,
                ..
            })
        ));

        // Confirm the per-(model, dimensions) table, registry row, and HNSW index exist.
        let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("admin handle");
        let reg_rows = count(
            &mut admin,
            &format!(
                "SELECT count(*) FROM \"{schema}\".vector_tables \
                 WHERE model_key = 'demo_3d' AND dimensions = 3 AND table_name = 'vec_demo_3d_3'"
            ),
        )
        .await;
        assert_eq!(reg_rows, 1);
        let hnsw_indexes = count(
            &mut admin,
            &format!(
                "SELECT count(*) \
                 FROM pg_catalog.pg_index i \
                 JOIN pg_catalog.pg_class idx ON idx.oid = i.indexrelid \
                 JOIN pg_catalog.pg_class tbl ON tbl.oid = i.indrelid \
                 JOIN pg_catalog.pg_namespace ns ON ns.oid = tbl.relnamespace \
                 JOIN pg_catalog.pg_am am ON am.oid = idx.relam \
                 WHERE ns.nspname = '{schema}' \
                   AND tbl.relname = 'vec_demo_3d_3' \
                   AND am.amname = 'hnsw'"
            ),
        )
        .await;
        assert_eq!(hnsw_indexes, 1);

        drop(vec_store);
        drop(stores);
        drop_schema(&mut admin).await;
    }

    #[tokio::test]
    async fn vector_search_filters_by_namespace_and_live_entity_metadata() {
        let Some(url) = live_url() else { return };
        let schema = fresh_schema("vec_filter");
        let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open read-write");

        let id_ns_a_term = Uuid::from_u128(101);
        let id_ns_a_proc = Uuid::from_u128(102);
        let id_ns_a_deleted = Uuid::from_u128(103);
        let id_ns_b_term = Uuid::from_u128(104);

        let seed = format!(
            r#"INSERT INTO "{schema}".entities
                   (id, namespace, kind, entity_type, name, created_at, updated_at)
               VALUES
                   ('{id_ns_a_term}', 'ns_a', 'concept', 'term', 'TermA', 1, 1),
                   ('{id_ns_a_proc}', 'ns_a', 'procedure', 'step', 'ProcA', 1, 1),
                   ('{id_ns_a_deleted}', 'ns_a', 'concept', 'term', 'GoneA', 1, 1),
                   ('{id_ns_b_term}', 'ns_b', 'concept', 'term', 'TermB', 1, 1);
               UPDATE "{schema}".entities SET deleted_at = 9, version = 2 WHERE id = '{id_ns_a_deleted}';"#
        );
        let tx = admin.write_transaction("seed_entities").await.expect("tx");
        tx.batch_execute(&seed).await.expect("seed");
        tx.commit().await.expect("commit");

        let store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open worker");
        let stores = PostgresStores::new(store);
        crate::common::take_test_claim(&stores, "vector-live-2", "holder").await;
        let vec_store = stores
            .vector_store("filter_model", "embed-v1", 3, "ns_a")
            .expect("vector store");

        vec_store
            .insert(
                id_ns_a_term,
                SubstrateKind::Entity,
                "ns_a",
                "entity.body",
                vec![vec![0.9, 0.1, 0.0]],
            )
            .await
            .expect("insert ns_a term");
        vec_store
            .insert(
                id_ns_a_proc,
                SubstrateKind::Entity,
                "ns_a",
                "entity.body",
                vec![vec![0.8, 0.2, 0.0]],
            )
            .await
            .expect("insert ns_a proc");
        vec_store
            .insert(
                id_ns_a_deleted,
                SubstrateKind::Entity,
                "ns_a",
                "entity.body",
                vec![vec![1.0, 0.0, 0.0]],
            )
            .await
            .expect("insert deleted");
        vec_store
            .insert(
                id_ns_b_term,
                SubstrateKind::Entity,
                "ns_b",
                "entity.body",
                vec![vec![1.0, 0.0, 0.0]],
            )
            .await
            .expect("insert ns_b term");

        // Namespace filter on ordinary search separates ns_a and ns_b.
        let ns_a_hits = vec_store
            .search(search_request(vec![1.0, 0.0, 0.0], 10, Some("ns_a"), None))
            .await
            .expect("search ns_a");
        assert_eq!(
            ns_a_hits.iter().map(|h| h.subject_id).collect::<Vec<_>>(),
            vec![id_ns_a_deleted, id_ns_a_term, id_ns_a_proc]
        );
        let ns_b_hits = vec_store
            .search(search_request(vec![1.0, 0.0, 0.0], 10, Some("ns_b"), None))
            .await
            .expect("search ns_b");
        assert_eq!(
            ns_b_hits.iter().map(|h| h.subject_id).collect::<Vec<_>>(),
            vec![id_ns_b_term]
        );
        let empty_ns_hits = vec_store
            .search(search_request(
                vec![1.0, 0.0, 0.0],
                10,
                Some("ns_empty"),
                None,
            ))
            .await
            .expect("search ns_empty");
        assert!(empty_ns_hits.is_empty());

        // Entity filter excludes soft-deleted entities and filters on kind/entity_type.
        let mut entity_req = search_request(
            vec![1.0, 0.0, 0.0],
            10,
            Some("ns_a"),
            Some(SubstrateKind::Entity),
        );
        entity_req.filter = Some(VectorMetadataFilter {
            namespaces: vec!["ns_a".into(), "ns_b".into()],
            entity_kinds: vec!["concept".into(), "procedure".into()],
            ..Default::default()
        });
        let explicit = VectorMetadataFilter {
            entity_kinds: vec!["concept".into()],
            entity_types: vec!["term".into()],
            ..Default::default()
        };
        let filtered = vec_store
            .search_with_filter(&entity_req, &explicit)
            .await
            .expect("filtered entity search");
        assert_eq!(
            filtered.iter().map(|h| h.subject_id).collect::<Vec<_>>(),
            vec![id_ns_a_term]
        );

        // Disjoint namespace filter yields no hits.
        let disjoint = VectorMetadataFilter {
            namespaces: vec!["ns_b".into()],
            ..Default::default()
        };
        assert!(vec_store
            .search_with_filter(&entity_req, &disjoint)
            .await
            .expect("disjoint")
            .is_empty());

        // Unsupported property filter refuses explicitly.
        let bad_filter = VectorMetadataFilter {
            property_filters: vec![PropertyFilter {
                key: "k".into(),
                op: PropertyOp::Eq,
                value: serde_json::json!("v"),
            }],
            ..Default::default()
        };
        assert!(matches!(
            vec_store.search_with_filter(&entity_req, &bad_filter).await,
            Err(StorageError::Unsupported {
                capability: StorageCapability::Vectors,
                ..
            })
        ));

        // search_batch executes multiple queries in one transaction and isolates per-query errors.
        let batch_results = vec_store
            .search_batch(&[
                search_request(vec![1.0, 0.0, 0.0], 2, Some("ns_b"), None),
                search_request(vec![1.0, 0.0], 2, Some("ns_a"), None),
                search_request(vec![0.8, 0.2, 0.0], 1, Some("ns_a"), None),
            ])
            .await
            .expect("search_batch outer ok");
        assert_eq!(batch_results.len(), 3);
        assert_eq!(
            batch_results[0]
                .as_ref()
                .expect("first query")
                .iter()
                .map(|h| h.subject_id)
                .collect::<Vec<_>>(),
            vec![id_ns_b_term]
        );
        assert!(matches!(
            batch_results[1],
            Err(StorageError::InvalidInput { .. })
        ));
        assert_eq!(batch_results[2].as_ref().expect("third query").len(), 1);

        drop(vec_store);
        drop(stores);
        drop_schema(&mut admin).await;
    }

    #[tokio::test]
    async fn vector_replace_then_search_updates_ranking_and_stored_vectors() {
        let Some(url) = live_url() else { return };
        let schema = fresh_schema("vec_replace");
        let store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open read-write");
        let stores = PostgresStores::new(store);
        crate::common::take_test_claim(&stores, "vector-live-3", "holder").await;
        let vec_store = stores
            .vector_store("replace_m", "embed-replace", 3, "local")
            .expect("vector store");

        let id_a = Uuid::from_u128(1);
        let id_b = Uuid::from_u128(2);
        let query = vec![1.0_f32, 0.0, 0.0];

        vec_store
            .insert(
                id_a,
                SubstrateKind::Note,
                "local",
                "body",
                vec![vec![1.0, 0.0, 0.0]],
            )
            .await
            .expect("insert a");
        vec_store
            .insert(
                id_b,
                SubstrateKind::Note,
                "local",
                "body",
                vec![vec![0.0, 1.0, 0.0]],
            )
            .await
            .expect("insert b");

        let before = vec_store
            .search(search_request(query.clone(), 2, None, None))
            .await
            .expect("search before replace");
        assert_eq!(
            before.iter().map(|h| h.subject_id).collect::<Vec<_>>(),
            vec![id_a, id_b]
        );
        assert!((before[0].score.to_f64() - 1.0).abs() < 1e-6);
        assert!(before[1].score.to_f64().abs() < 1e-6);

        // Replace `a` via insert and `b` via update so their roles flip.
        vec_store
            .insert(
                id_a,
                SubstrateKind::Note,
                "local",
                "body",
                vec![vec![-1.0, 0.0, 0.0]],
            )
            .await
            .expect("replace a via insert");
        vec_store
            .update(
                id_b,
                SubstrateKind::Note,
                "local",
                "body",
                vec![vec![1.0, 0.0, 0.0]],
            )
            .await
            .expect("replace b via update");

        assert_eq!(vec_store.count().await.expect("count"), 2);
        let after = vec_store
            .search(search_request(query, 2, None, None))
            .await
            .expect("search after replace");
        assert_eq!(
            after.iter().map(|h| h.subject_id).collect::<Vec<_>>(),
            vec![id_b, id_a]
        );
        assert!((after[0].score.to_f64() - 1.0).abs() < 1e-6);
        assert!((after[1].score.to_f64() - (-1.0)).abs() < 1e-6);

        let stored = vec_store
            .get_vectors(&[id_a, id_b], "local", "body")
            .await
            .expect("get_vectors");
        assert_eq!(stored.get(&id_a), Some(&vec![-1.0, 0.0, 0.0]));
        assert_eq!(stored.get(&id_b), Some(&vec![1.0, 0.0, 0.0]));

        drop(vec_store);
        drop(stores);
        let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("admin");
        drop_schema(&mut admin).await;
    }

    #[tokio::test]
    async fn vector_batch_crud_reads_provenance_scan_candidates_and_rebuild() {
        let Some(url) = live_url() else { return };
        let schema = fresh_schema("vec_crud");
        let store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open read-write");
        let stores = PostgresStores::new(store);
        crate::common::take_test_claim(&stores, "vector-live-4", "holder").await;
        let vec_store = stores
            .vector_store("crud_m", "embed-crud", 3, "ns_1")
            .expect("vector store");

        let id1 = Uuid::from_u128(1);
        let id2 = Uuid::from_u128(2);
        let id3 = Uuid::from_u128(3);
        let id_other_ns = Uuid::from_u128(4);
        let id_bad = Uuid::from_u128(5);
        let ts = Utc.with_ymd_and_hms(2026, 6, 1, 12, 0, 0).unwrap();
        let fp1 = VectorRecord::fingerprint_text("document one");
        let fp2 = VectorRecord::fingerprint_text("document two");

        let summary = vec_store
            .insert_batch(vec![
                VectorRecord {
                    subject_id: id1,
                    kind: SubstrateKind::Note,
                    namespace: "ns_1".into(),
                    field: "body".into(),
                    embedding_model: None,
                    vectors: vec![vec![1.0, 0.0, 0.0]],
                    text_fingerprint: Some(fp1.clone()),
                    updated_at: ts,
                },
                VectorRecord {
                    subject_id: id_bad,
                    kind: SubstrateKind::Note,
                    namespace: "ns_1".into(),
                    field: "body".into(),
                    embedding_model: None,
                    vectors: vec![vec![1.0, 0.0]], // wrong dimension -> per-item failure
                    text_fingerprint: None,
                    updated_at: ts,
                },
                VectorRecord {
                    subject_id: id2,
                    kind: SubstrateKind::Entity,
                    namespace: "ns_1".into(),
                    field: "body".into(),
                    embedding_model: None,
                    vectors: vec![vec![0.6, 0.8, 0.0]],
                    text_fingerprint: Some(fp2.clone()),
                    updated_at: ts,
                },
                VectorRecord {
                    subject_id: id3,
                    kind: SubstrateKind::Note,
                    namespace: "ns_1".into(),
                    field: "body".into(),
                    embedding_model: None,
                    vectors: vec![vec![0.0, 1.0, 0.0]],
                    text_fingerprint: None,
                    updated_at: ts,
                },
                VectorRecord {
                    subject_id: id_other_ns,
                    kind: SubstrateKind::Note,
                    namespace: "ns_2".into(),
                    field: "body".into(),
                    embedding_model: None,
                    vectors: vec![vec![1.0, 0.0, 0.0]],
                    text_fingerprint: None,
                    updated_at: ts,
                },
            ])
            .await
            .expect("insert_batch");
        assert_eq!(summary.attempted, 5);
        assert_eq!(summary.affected, 4);
        assert_eq!(summary.failed, 1);

        // count, info, capabilities, rebuild.
        assert_eq!(vec_store.count().await.expect("count"), 3);
        let info = vec_store.info().await.expect("info");
        assert_eq!(info.model_name, "crud_m");
        assert_eq!(info.dimensions, 3);
        assert_eq!(info.index_kind, VectorIndexKind::Hnsw);
        assert_eq!(info.entry_count, 3);
        let caps = vec_store.capabilities();
        assert!(caps.supports_entity_filter);
        assert!(caps.supports_batch_search);
        assert!(caps.supports_update);
        assert!(caps.supports_vector_read);
        assert!(!caps.supports_orphan_sweep);
        assert_eq!(caps.index_kinds, vec![VectorIndexKind::Hnsw]);
        let rebuilt = vec_store
            .rebuild(IndexRebuildScope::Full)
            .await
            .expect("rebuild");
        assert_eq!(rebuilt.entry_count, 3);

        // provenance and provenance_batch.
        let p1 = vec_store
            .provenance(id1)
            .await
            .expect("provenance")
            .expect("present");
        assert_eq!(p1.embedding_model, "embed-crud");
        assert_eq!(p1.field, "body");
        assert_eq!(p1.text_fingerprint, Some(fp1));
        assert_eq!(p1.updated_at, Some(ts));
        assert!(vec_store
            .provenance(id_bad)
            .await
            .expect("absent")
            .is_none());

        let batch_prov = vec_store
            .provenance_batch(&[id1, id2, id1, id_bad, id_other_ns])
            .await
            .expect("provenance_batch");
        assert_eq!(batch_prov.len(), 2);
        assert_eq!(batch_prov[&id2].text_fingerprint, Some(fp2));

        // get_vectors and batch_exists.
        let got = vec_store
            .get_vectors(&[id1, id2, id_other_ns, id_bad], "ns_1", "body")
            .await
            .expect("get_vectors");
        assert_eq!(got.len(), 2);
        assert_eq!(got[&id1], vec![1.0, 0.0, 0.0]);
        assert_eq!(got[&id2], vec![0.6, 0.8, 0.0]);

        let exists = vec_store
            .batch_exists(&[id1, id3, id_other_ns, id_bad], "ns_1")
            .await
            .expect("batch_exists");
        assert_eq!(exists, [id1, id3].into_iter().collect());

        // scan_vectors pagination in ascending canonical UUID order.
        let page1 = vec_store
            .scan_vectors(VectorScanRequest {
                namespace: "ns_1".into(),
                embedding_model: "embed-crud".into(),
                field: "body".into(),
                kind: None,
                after: None,
                limit: NonZeroU32::new(2).unwrap(),
            })
            .await
            .expect("scan page 1");
        assert_eq!(
            page1.items.iter().map(|e| e.subject_id).collect::<Vec<_>>(),
            vec![id1, id2]
        );
        assert_eq!(page1.next_after, Some(id2));
        let page2 = vec_store
            .scan_vectors(VectorScanRequest {
                namespace: "ns_1".into(),
                embedding_model: "embed-crud".into(),
                field: "body".into(),
                kind: None,
                after: page1.next_after,
                limit: NonZeroU32::new(2).unwrap(),
            })
            .await
            .expect("scan page 2");
        assert_eq!(
            page2.items.iter().map(|e| e.subject_id).collect::<Vec<_>>(),
            vec![id3]
        );
        assert_eq!(page2.next_after, None);

        // score_candidates with deduplication and kind filter.
        let scored = vec_store
            .score_candidates(
                &[1.0, 0.0, 0.0],
                &[id3, id1, id2, id1, id_other_ns],
                Some(SubstrateKind::Note),
            )
            .await
            .expect("score_candidates");
        assert_eq!(
            scored.iter().map(|h| h.subject_id).collect::<Vec<_>>(),
            vec![id1, id3]
        );
        assert_eq!(
            scored.iter().map(|h| h.rank).collect::<Vec<_>>(),
            vec![1, 2]
        );
        assert!((scored[0].score.to_f64() - 1.0).abs() < 1e-6);
        assert!(scored[1].score.to_f64().abs() < 1e-6);

        // delete (namespace-scoped) and delete_subjects (namespace-agnostic).
        assert!(!vec_store
            .delete(id_other_ns)
            .await
            .expect("delete wrong ns"));
        assert!(vec_store.delete(id1).await.expect("delete id1"));
        assert!(!vec_store.delete(id1).await.expect("delete id1 twice"));
        assert!(vec_store
            .provenance(id1)
            .await
            .expect("prov gone")
            .is_none());

        let swept = vec_store
            .delete_subjects(&[id2, id_other_ns, id_bad])
            .await
            .expect("delete_subjects");
        assert_eq!(swept, 2);
        assert_eq!(vec_store.count().await.expect("remaining count"), 1);

        drop(vec_store);
        drop(stores);
        let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("admin");
        drop_schema(&mut admin).await;
    }

    #[tokio::test]
    async fn vector_models_with_different_dimensions_coexist_and_readonly_refuses_writes() {
        let Some(url) = live_url() else { return };
        let schema = fresh_schema("vec_multi_ro");
        let writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open read-write");
        let writer_stores = PostgresStores::new(writer);
        crate::common::take_test_claim(&writer_stores, "vector-live-5", "holder").await;

        assert!(matches!(
            writer_stores.vector_store("Shared_key", "model-3d", 3, "ns"),
            Err(StorageError::InvalidInput {
                capability: StorageCapability::Vectors,
                operation,
                ..
            }) if operation == "vectors_for_namespace"
        ));
        let store_3d = writer_stores
            .vector_store("shared_key", "model-3d", 3, "ns")
            .expect("3d store");
        let store_5d = writer_stores
            .vector_store("shared_key", "model-5d", 5, "ns")
            .expect("5d store");
        let id = Uuid::from_u128(42);
        store_3d
            .insert(
                id,
                SubstrateKind::Note,
                "ns",
                "body",
                vec![vec![1.0, 0.0, 0.0]],
            )
            .await
            .expect("insert 3d");
        store_5d
            .insert(
                id,
                SubstrateKind::Note,
                "ns",
                "body",
                vec![vec![0.0, 0.0, 0.0, 0.0, 1.0]],
            )
            .await
            .expect("insert 5d");
        assert_ne!(store_3d.table_name(), store_5d.table_name());

        drop(store_3d);
        drop(store_5d);
        drop(writer_stores);

        let reader = PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
            .await
            .expect("open read-only");
        let reader_stores = PostgresStores::new(reader);
        let ro_3d = reader_stores
            .vector_store("shared_key", "model-3d", 3, "ns")
            .expect("ro 3d");
        let ro_5d = reader_stores
            .vector_store("shared_key", "model-5d", 5, "ns")
            .expect("ro 5d");
        let ro_unused = reader_stores
            .vector_store("never_written", "model-unused", 4, "ns")
            .expect("ro unused");

        assert_eq!(ro_3d.count().await.expect("ro 3d count"), 1);
        assert_eq!(ro_5d.count().await.expect("ro 5d count"), 1);
        assert_eq!(ro_unused.count().await.expect("ro unused count"), 0);
        assert!(ro_unused
            .search(search_request(vec![1.0, 0.0, 0.0, 0.0], 5, None, None))
            .await
            .expect("ro unused search")
            .is_empty());

        let hits_3d = ro_3d
            .search(search_request(vec![1.0, 0.0, 0.0], 5, None, None))
            .await
            .expect("ro 3d search");
        assert_eq!(hits_3d.len(), 1);
        assert_eq!(hits_3d[0].subject_id, id);

        let hits_5d = ro_5d
            .search(search_request(vec![0.0, 0.0, 0.0, 0.0, 1.0], 5, None, None))
            .await
            .expect("ro 5d search");
        assert_eq!(hits_5d.len(), 1);
        assert_eq!(hits_5d[0].subject_id, id);

        // Read-only refuses all writes before touching the database.
        assert!(matches!(
            ro_3d
                .insert(
                    Uuid::new_v4(),
                    SubstrateKind::Note,
                    "ns",
                    "body",
                    vec![vec![1.0, 0.0, 0.0]],
                )
                .await,
            Err(StorageError::Unsupported { .. })
        ));
        assert!(matches!(
            ro_3d.delete(id).await,
            Err(StorageError::Unsupported { .. })
        ));
        assert!(matches!(
            ro_3d.delete_subjects(&[id]).await,
            Err(StorageError::Unsupported { .. })
        ));
        assert!(matches!(
            ro_3d.rebuild(IndexRebuildScope::Full).await,
            Err(StorageError::Unsupported { .. })
        ));

        // Unserved trait methods keep their named refusals.
        assert!(matches!(
            ro_3d
                .insert_exact_only(
                    id,
                    SubstrateKind::Note,
                    "ns",
                    "body",
                    vec![vec![1.0, 0.0, 0.0]],
                )
                .await,
            Err(StorageError::Unsupported { operation, .. }) if operation == "insert_exact_only"
        ));
        assert!(matches!(
            ro_3d
                .orphan_sweep(&OrphanSweepConfig {
                    subject_id_allowlist: None,
                    namespaces: vec![],
                    substrate_kinds: vec![],
                    max_delete: 10,
                    dry_run: true,
                })
                .await,
            Err(StorageError::Unsupported { operation, .. }) if operation == "orphan_sweep"
        ));

        drop(ro_3d);
        drop(ro_5d);
        drop(ro_unused);
        drop(reader_stores);
        let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("admin");
        drop_schema(&mut admin).await;
    }

    fn deterministic_unit_vector(seed: u64, dims: usize) -> Vec<f32> {
        let mut state = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut vec = Vec::with_capacity(dims);
        let mut norm_sq = 0.0_f64;
        for _ in 0..dims {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let bits = (state >> 40) as f64 / ((1u64 << 24) as f64);
            let val = (bits * 2.0 - 1.0) as f32;
            norm_sq += f64::from(val) * f64::from(val);
            vec.push(val);
        }
        let norm = norm_sq.sqrt();
        if norm == 0.0 {
            vec[0] = 1.0;
            return vec;
        }
        for v in &mut vec {
            *v = (f64::from(*v) / norm) as f32;
        }
        vec
    }

    #[tokio::test]
    async fn exact_default_search_over_selective_2000_vector_corpus_and_approximate_hnsw_opt_in() {
        let Some(url) = live_url() else { return };
        let schema = fresh_schema("vec_exact_2k");
        let store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open read-write");
        let stores = PostgresStores::new(store);
        crate::common::take_test_claim(&stores, "vector-live-6", "holder").await;
        let vec_store = stores
            .vector_store("corpus_8d", "embed-8d", 8, "ns_bulk")
            .expect("vector store");

        let total_rows = 2_000_usize;
        let top_k = 10_u32;
        let query = deterministic_unit_vector(99_999, 8);
        let ts = Utc.with_ymd_and_hms(2026, 6, 1, 12, 0, 0).unwrap();

        let mut records = Vec::with_capacity(total_rows);
        let mut target_rows: Vec<(Uuid, Vec<f32>)> = Vec::with_capacity(20);
        let mut target_ids = std::collections::HashSet::with_capacity(20);

        for i in 0..total_rows {
            let id = Uuid::from_u128((i as u128) + 1);
            let embedding = deterministic_unit_vector((i as u64) + 1, 8);
            // 1% selective filter: 20 rows in ns_target, 1980 rows in ns_bulk.
            let namespace = if i % 100 == 0 {
                target_ids.insert(id);
                target_rows.push((id, embedding.clone()));
                "ns_target"
            } else {
                "ns_bulk"
            };
            records.push(VectorRecord {
                subject_id: id,
                kind: SubstrateKind::Note,
                namespace: namespace.to_owned(),
                field: "body".into(),
                embedding_model: None,
                vectors: vec![embedding],
                text_fingerprint: None,
                updated_at: ts,
            });
        }
        assert_eq!(target_rows.len(), 20);

        let summary = vec_store.insert_batch(records).await.expect("insert 2000");
        assert_eq!(summary.attempted, total_rows as u64);
        assert_eq!(summary.affected, total_rows as u64);
        assert_eq!(summary.failed, 0);

        // Update table statistics so the planner sees all 2,000 rows and the HNSW index.
        let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("admin");
        {
            let tx = admin.write_transaction("analyze_vec").await.expect("tx");
            tx.batch_execute(&format!(
                "ANALYZE \"{schema}\".\"{}\"",
                vec_store.table_name()
            ))
            .await
            .expect("analyze");
            tx.commit().await.expect("commit analyze");
        }

        // Brute-force expected top-10 among the 1% matching rows.
        let mut brute: Vec<(Uuid, f64)> = target_rows
            .iter()
            .map(|(id, v)| (*id, cosine_similarity(&query, v)))
            .collect();
        brute.sort_by(|a, b| {
            b.1.total_cmp(&a.1)
                .then_with(|| a.0.to_string().cmp(&b.0.to_string()))
        });
        let expected_top_k = &brute[..top_k as usize];

        let filtered_req = search_request(query.clone(), top_k, Some("ns_target"), None);

        // Default exact search returns the exact 10 nearest matching rows.
        let exact_hits = vec_store
            .search(filtered_req.clone())
            .await
            .expect("exact selective search");
        assert_eq!(exact_hits.len(), top_k as usize);
        for (idx, (hit, (exp_id, exp_score))) in
            exact_hits.iter().zip(expected_top_k.iter()).enumerate()
        {
            assert_eq!(
                hit.subject_id,
                *exp_id,
                "exact mismatch at rank {}",
                idx + 1
            );
            assert_eq!(hit.rank, (idx + 1) as u32);
            assert!(
                (hit.score.to_f64() - exp_score).abs() < 1e-5,
                "score mismatch at rank {}: got {}, expected {}",
                idx + 1,
                hit.score.to_f64(),
                exp_score
            );
        }

        // Opt-in approximate HNSW path may differ in recall, and returns at most k rows in ns_target.
        let approx_hits = vec_store
            .search_approximate_hnsw(filtered_req.clone())
            .await
            .expect("approximate HNSW search");
        assert!(approx_hits.len() <= top_k as usize);
        for hit in &approx_hits {
            assert!(
                target_ids.contains(&hit.subject_id),
                "approximate hit {} was outside ns_target",
                hit.subject_id
            );
        }

        // EXPLAIN for the default exact search must not use the HNSW index (neither on the
        // selective query nor on the bulk namespace where HNSW would otherwise be chosen).
        let empty_filter = VectorMetadataFilter::default();
        let bulk_req = search_request(query, top_k, Some("ns_bulk"), None);
        for (label, req) in [("selective", &filtered_req), ("bulk", &bulk_req)] {
            let plan = vec_store
                .explain_search(req, &empty_filter)
                .await
                .expect("explain exact search");
            assert!(
                !plan.is_empty(),
                "{label} EXPLAIN output should be non-empty"
            );
            assert!(
                !plan.contains(vec_store.hnsw_index_name()),
                "{label} default search plan unexpectedly used HNSW index {}:\n{plan}",
                vec_store.hnsw_index_name()
            );
        }

        // Confirm the opt-in approximate path can still plan an HNSW index scan on the bulk query.
        let approx_plan = vec_store
            .explain_approximate_hnsw_search(&bulk_req, &empty_filter)
            .await
            .expect("explain approximate search");
        assert!(
            approx_plan.contains(vec_store.hnsw_index_name()),
            "approximate HNSW search plan did not use HNSW index {}:\n{approx_plan}",
            vec_store.hnsw_index_name()
        );

        drop(vec_store);
        drop(stores);
        drop_schema(&mut admin).await;
    }

    #[tokio::test]
    async fn exact_search_uses_btree_index_for_small_namespace_without_hnsw_or_seq_scan() {
        let Some(url) = live_url() else { return };
        let schema = fresh_schema("vec_btree_plan");
        let store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open read-write");
        let stores = PostgresStores::new(store);
        crate::common::take_test_claim(&stores, "vector-live-7", "holder").await;
        let dims = 64_usize;
        let vec_store = stores
            .vector_store("btree_64d", "embed-64d", dims, "ns_small")
            .expect("vector store");

        let bulk_namespaces = ["ns_a", "ns_b", "ns_c", "ns_d", "ns_e"];
        let rows_per_bulk_ns = 500_usize;
        let small_rows = 12_usize;
        let total_rows = bulk_namespaces.len() * rows_per_bulk_ns + small_rows;
        let ts = Utc.with_ymd_and_hms(2026, 6, 1, 12, 0, 0).unwrap();

        let mut records = Vec::with_capacity(total_rows);
        let mut next_id: u128 = 1;
        for ns in bulk_namespaces {
            for _ in 0..rows_per_bulk_ns {
                records.push(VectorRecord {
                    subject_id: Uuid::from_u128(next_id),
                    kind: SubstrateKind::Note,
                    namespace: ns.to_owned(),
                    field: "body".into(),
                    embedding_model: None,
                    vectors: vec![deterministic_unit_vector(next_id as u64, dims)],
                    text_fingerprint: None,
                    updated_at: ts,
                });
                next_id += 1;
            }
        }
        let mut small_ids = std::collections::HashSet::with_capacity(small_rows);
        for _ in 0..small_rows {
            let id = Uuid::from_u128(next_id);
            small_ids.insert(id);
            records.push(VectorRecord {
                subject_id: id,
                kind: SubstrateKind::Note,
                namespace: "ns_small".to_owned(),
                field: "body".into(),
                embedding_model: None,
                vectors: vec![deterministic_unit_vector(next_id as u64, dims)],
                text_fingerprint: None,
                updated_at: ts,
            });
            next_id += 1;
        }

        let summary = vec_store
            .insert_batch(records)
            .await
            .expect("insert corpus");
        assert_eq!(summary.affected, total_rows as u64);
        assert_eq!(summary.failed, 0);

        let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("admin");
        {
            let tx = admin.write_transaction("analyze_btree").await.expect("tx");
            tx.batch_execute(&format!(
                "ANALYZE \"{schema}\".\"{}\"",
                vec_store.table_name()
            ))
            .await
            .expect("analyze");
            tx.commit().await.expect("commit analyze");
        }

        let query = deterministic_unit_vector(777_777, dims);
        let req = search_request(query, 5, Some("ns_small"), None);
        let plan = vec_store
            .explain_search(&req, &VectorMetadataFilter::default())
            .await
            .expect("explain small namespace search");
        assert!(!plan.is_empty(), "EXPLAIN output should be non-empty");
        assert!(
            !plan.contains(vec_store.hnsw_index_name()),
            "exact search plan unexpectedly used HNSW index {}:\n{plan}",
            vec_store.hnsw_index_name()
        );
        assert!(
            plan.contains(vec_store.meta_index_name())
                && (plan.contains("Index Scan")
                    || plan.contains("Bitmap Index Scan")
                    || plan.contains("Index Only Scan")),
            "exact search plan for small namespace did not use btree index {}:\n{plan}",
            vec_store.meta_index_name()
        );
        assert!(
            !plan.contains("Seq Scan"),
            "exact search plan for small namespace unexpectedly used a sequential scan:\n{plan}"
        );

        let hits = vec_store.search(req).await.expect("small namespace search");
        assert_eq!(hits.len(), 5);
        for hit in &hits {
            assert!(small_ids.contains(&hit.subject_id));
        }

        drop(vec_store);
        drop(stores);
        drop_schema(&mut admin).await;
    }

    #[tokio::test]
    async fn exact_search_breaks_equal_distance_ties_deterministically_by_ascending_id() {
        let Some(url) = live_url() else { return };
        let schema = fresh_schema("vec_ties");
        let store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open read-write");
        let stores = PostgresStores::new(store);
        crate::common::take_test_claim(&stores, "vector-live-8", "holder").await;
        let vec_store = stores
            .vector_store("ties_3d", "embed-ties", 3, "local")
            .expect("vector store");

        let query = vec![1.0_f32, 0.0, 0.0];
        let closer_id = Uuid::from_u128(999);
        let farther_id = Uuid::from_u128(1);

        // Insert 15 tied vectors in non-sorted UUID order using power-of-two multiples of
        // [1, 1, 0] so every tied vector has bit-for-bit identical cosine distance to [1, 0, 0].
        let tied_raw: Vec<u128> = vec![
            150, 20, 90, 10, 140, 50, 110, 30, 80, 130, 40, 120, 60, 100, 70,
        ];
        let ts = Utc.with_ymd_and_hms(2026, 6, 1, 12, 0, 0).unwrap();
        let mut records = Vec::with_capacity(tied_raw.len() + 2);
        records.push(VectorRecord {
            subject_id: farther_id,
            kind: SubstrateKind::Note,
            namespace: "local".into(),
            field: "body".into(),
            embedding_model: None,
            vectors: vec![vec![0.0, 1.0, 0.0]],
            text_fingerprint: None,
            updated_at: ts,
        });
        for (idx, &raw_id) in tied_raw.iter().enumerate() {
            let scale = (1u32 << (idx % 4)) as f32;
            records.push(VectorRecord {
                subject_id: Uuid::from_u128(raw_id),
                kind: SubstrateKind::Note,
                namespace: "local".into(),
                field: "body".into(),
                embedding_model: None,
                vectors: vec![vec![scale, scale, 0.0]],
                text_fingerprint: None,
                updated_at: ts,
            });
        }
        records.push(VectorRecord {
            subject_id: closer_id,
            kind: SubstrateKind::Note,
            namespace: "local".into(),
            field: "body".into(),
            embedding_model: None,
            vectors: vec![vec![1.0, 0.0, 0.0]],
            text_fingerprint: None,
            updated_at: ts,
        });
        let summary = vec_store.insert_batch(records).await.expect("insert ties");
        assert_eq!(summary.affected, 17);

        let mut expected_tied_ids: Vec<Uuid> = tied_raw.into_iter().map(Uuid::from_u128).collect();
        expected_tied_ids.sort_by_key(Uuid::to_string);

        // Truncated top_k = 10 must return closer_id followed by the 9 smallest tied UUIDs.
        let top10 = vec_store
            .search(search_request(query.clone(), 10, None, None))
            .await
            .expect("top 10 ties");
        assert_eq!(top10.len(), 10);
        assert_eq!(top10[0].subject_id, closer_id);
        assert_eq!(top10[0].rank, 1);
        let tied_slice: Vec<Uuid> = top10[1..].iter().map(|h| h.subject_id).collect();
        assert_eq!(tied_slice, expected_tied_ids[..9]);
        let tied_score = top10[1].score;
        for (offset, hit) in top10[1..].iter().enumerate() {
            assert_eq!(hit.score, tied_score);
            assert_eq!(hit.rank, (offset + 2) as u32);
        }

        // Full top_k = 20 returns closer_id, all 15 tied IDs in ascending order, then farther_id.
        let all = vec_store
            .search(search_request(query, 20, None, None))
            .await
            .expect("all ties");
        assert_eq!(all.len(), 17);
        assert_eq!(all[0].subject_id, closer_id);
        assert_eq!(
            all[1..16].iter().map(|h| h.subject_id).collect::<Vec<_>>(),
            expected_tied_ids
        );
        assert_eq!(all[16].subject_id, farther_id);

        drop(vec_store);
        drop(stores);
        let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("admin");
        drop_schema(&mut admin).await;
    }

    #[tokio::test]
    async fn vector_dimensions_above_2000_refuse_by_name_with_limit_and_requested_dimension() {
        let Some(url) = live_url() else { return };
        let schema = fresh_schema("vec_dim_limit");
        let store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open read-write");
        let stores = PostgresStores::new(store);
        crate::common::take_test_claim(&stores, "vector-live-9", "holder").await;

        for requested in [2001_usize, 3072] {
            match stores.vector_store("oversized_model", "embed-large", requested, "ns") {
                Err(StorageError::Unsupported {
                    capability: StorageCapability::Vectors,
                    operation,
                    message,
                }) => {
                    assert_eq!(operation, "vectors_for_namespace");
                    assert!(message.contains("oversized_model"), "{message}");
                    assert!(message.contains(&requested.to_string()), "{message}");
                    assert!(message.contains("2000"), "{message}");
                }
                other => {
                    panic!("expected named Unsupported refusal for {requested}, got {other:?}")
                }
            }
            match VectorStoreFactory::open(
                &stores,
                "oversized_model",
                "embed-large",
                requested,
                "ns",
            ) {
                Err(StorageError::Unsupported {
                    capability: StorageCapability::Vectors,
                    operation,
                    message,
                }) => {
                    assert_eq!(operation, "vectors_for_namespace");
                    assert!(message.contains("oversized_model"), "{message}");
                    assert!(message.contains(&requested.to_string()), "{message}");
                    assert!(message.contains("2000"), "{message}");
                }
                other => panic!(
                    "expected named Unsupported refusal via factory for {requested}, got {:?}",
                    other.map(|_| ())
                ),
            }
        }

        // The 2000-dimension boundary itself succeeds end-to-end.
        let at_limit = stores
            .vector_store("limit_2000", "embed-2000", 2000, "ns")
            .expect("2000 dimensions should be accepted");
        let id = Uuid::from_u128(2000);
        let mut vec_2000 = vec![0.0_f32; 2000];
        vec_2000[0] = 1.0;
        at_limit
            .insert(
                id,
                SubstrateKind::Note,
                "ns",
                "body",
                vec![vec_2000.clone()],
            )
            .await
            .expect("insert 2000-dim vector");
        let hits = at_limit
            .search(search_request(vec_2000, 1, None, None))
            .await
            .expect("search 2000-dim vector");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].subject_id, id);

        drop(at_limit);
        drop(stores);
        let mut admin = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("admin");
        drop_schema(&mut admin).await;
    }
}
