//! The store against a live Postgres. These tests read the database URL from
//! `KHIVE_TEST_POSTGRES_URL`; without it they return at once, unless
//! `KHIVE_TEST_POSTGRES_REQUIRED=1` is set, which makes a missing URL fail every test so a
//! skipped run cannot pass. Each test works in a schema of its own and drops it at the end. The
//! role needs to create a schema and nothing more.

#![cfg(feature = "postgres")]

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use khive_db_postgres::{OpenMode, PostgresStore, PostgresStores, LEDGER_TABLE, MIGRATIONS};
use khive_storage::{
    EntityAliasOrigin, EntityFilter, EntityStore, EventStore, PageRequest, PostgresUrl, SqlValue,
    StorageError,
};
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
async fn a_read_transaction_reads_one_snapshot_and_folds_ascii_only() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("snapshot");
    let mut writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("migrate");
    let mut reader = PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
        .await
        .expect("read-only open");
    let entities = format!("\"{schema}\".entities");
    let count_sql = format!("SELECT count(*) FROM {entities}");
    {
        let transaction = reader.read_transaction().await.expect("read");
        let rows = transaction
            .query_typed("SHOW transaction_isolation", &[])
            .await
            .expect("show");
        let isolation: String = rows[0].get(0);
        assert_eq!(isolation, "repeatable read");
        let rows = transaction
            .query_typed(&count_sql, &[])
            .await
            .expect("count");
        let before: i64 = rows[0].get(0);
        {
            let insert = writer
                .write_transaction("test_insert")
                .await
                .expect("write");
            insert
                .batch_execute(&format!(
                    "INSERT INTO {entities} (id, namespace, kind, name, created_at, updated_at) \
                     VALUES ('{}', 'local', 'concept', 'ÄBC', 1, 1)",
                    Uuid::new_v4()
                ))
                .await
                .expect("insert");
            insert.commit().await.expect("commit the insert");
        }
        let rows = transaction
            .query_typed(&count_sql, &[])
            .await
            .expect("count again");
        let after: i64 = rows[0].get(0);
        assert_eq!(
            (before, after),
            (0, 0),
            "a commit between two statements of one read is not seen by the second"
        );
        transaction.commit().await.expect("commit the read");
    }
    assert_eq!(
        count(&mut reader, &count_sql).await,
        1,
        "the next read sees the commit"
    );
    {
        let transaction = reader.read_transaction().await.expect("read");
        let rows = transaction
            .query_typed(&format!("SELECT lower(name) FROM {entities}"), &[])
            .await
            .expect("lower");
        let folded: String = rows[0].get(0);
        assert_eq!(
            folded, "Äbc",
            "lower() of a name folds ASCII letters only, as SQLite's LOWER does"
        );
        transaction.commit().await.expect("commit");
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

    match stores.get_event(Uuid::new_v4()).await {
        Err(StorageError::Unsupported { operation, .. }) => {
            assert_eq!(operation, "get_event")
        }
        other => panic!("expected a named refusal, got {other:?}"),
    }
    drop(stores);
    drop_schema(&mut writer).await;
}

/// The ids of one page of namespace `ns` and the count of the same filter.
async fn listed(stores: &PostgresStores, filter: EntityFilter) -> (Vec<Uuid>, u64) {
    let page = stores
        .query_entities(
            "ns",
            filter.clone(),
            PageRequest {
                offset: 0,
                limit: 10,
            },
        )
        .await
        .expect("page");
    let count = stores.count_entities("ns", filter).await.expect("count");
    (page.items.iter().map(|entity| entity.id).collect(), count)
}

#[tokio::test]
async fn the_shared_stores_page_count_and_seek_entities_with_the_sqlite_filter_meanings() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("entity_reads");
    let mut writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open read-write");
    let [e1, e2, e3, e4, e5, e6] = [(); 6].map(|()| Uuid::new_v4());
    let seed = format!(
        r#"INSERT INTO "{schema}".entities
             (id, namespace, kind, entity_type, name, properties, tags, created_at, updated_at,
              deleted_at)
           VALUES
             ('{e1}', 'ns', 'concept', 'term', 'Alpha',
              '{{"rank":1,"flag":true,"label":"alpha-one","meta":{{"a":1}},"list":[5]}}',
              '["Red","blue"]',
              100, 100, NULL),
             ('{e2}', 'ns', 'concept', NULL, 'alpha beta', '{{"type":"term","rank":2.5}}', '[]',
              200, 200, NULL),
             ('{e3}', 'ns', 'person', 'human', 'Beta', '{{"label":"beta","list":{{"0":5}}}}',
              '["red"]',
              300, 300, NULL),
             ('{e4}', 'ns', 'concept', 'term', 'alphabet', NULL, '[]', 400, 450, 450),
             ('{e5}', 'ns', 'concept', 'term', 'ALPHA', NULL, '[]', 50, 50, NULL),
             ('{e6}', 'other', 'concept', 'term', 'Alpha', NULL, '[]', 500, 500, NULL);
           INSERT INTO "{schema}".entity_aliases (namespace, entity_id, alias, origin, created_at)
           VALUES ('ns', '{e3}', 'Bee', 'caller', 301);
           INSERT INTO "{schema}".entity_keys
             (namespace, kind, key, entity_id, created_at, released_at)
           VALUES ('ns', 'concept', 'k1', '{e1}', 100, NULL),
                  ('ns', 'concept', 'k2', '{e4}', 400, 450),
                  ('ns', 'concept', 'k2', '{e2}', 460, NULL);"#
    );
    let transaction = writer.write_transaction("test_seed").await.expect("seed");
    transaction.batch_execute(&seed).await.expect("seed rows");
    transaction.commit().await.expect("commit the seed");

    let reader = PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
        .await
        .expect("open read-only");
    let stores = PostgresStores::new(reader);
    let ids = |items: &[khive_storage::Entity]| items.iter().map(|e| e.id).collect::<Vec<_>>();
    let page = PageRequest {
        offset: 0,
        limit: 10,
    };

    // Newest first, live rows of the one namespace, with the total from the same snapshot.
    let all = stores
        .query_entities("ns", EntityFilter::default(), page.clone())
        .await
        .expect("page");
    assert_eq!(
        (ids(&all.items), all.total),
        (vec![e3, e2, e1, e5], Some(4))
    );
    let free = stores
        .query_entities_count_free("ns", EntityFilter::default(), page.clone())
        .await
        .expect("count-free page");
    assert_eq!((ids(&free.items), free.total), (vec![e3, e2, e1, e5], None));
    let second = stores
        .query_entities(
            "ns",
            EntityFilter::default(),
            PageRequest {
                offset: 1,
                limit: 2,
            },
        )
        .await
        .expect("offset page");
    assert_eq!((ids(&second.items), second.total), (vec![e2, e1], Some(4)));
    assert_eq!(
        listed(&stores, EntityFilter::default().include_tombstones()).await,
        (vec![e4, e3, e2, e1, e5], 5)
    );
    assert_eq!(
        listed(&stores, EntityFilter::default().tombstoned_only()).await,
        (vec![e4], 1)
    );

    // A name prefix folds ASCII case, matches its wildcard characters literally and puts
    // exact matches first.
    let prefix = |text: &str| EntityFilter {
        name_prefix: Some(text.into()),
        ..Default::default()
    };
    assert_eq!(
        listed(&stores, prefix("alpha")).await,
        (vec![e1, e5, e2], 3)
    );
    assert_eq!(listed(&stores, prefix("alpha_")).await, (vec![], 0));
    assert_eq!(
        listed(
            &stores,
            EntityFilter {
                name_exact: Some("Alpha".into()),
                ..Default::default()
            }
        )
        .await,
        (vec![e1], 1)
    );
    for name in ["Bee", "Beta"] {
        let filter = EntityFilter {
            name_or_alias_exact: Some(name.into()),
            ..Default::default()
        };
        assert_eq!(listed(&stores, filter).await, (vec![e3], 1), "{name}");
    }
    let tagged = EntityFilter {
        tags_any: vec!["RED".into()],
        ..Default::default()
    };
    assert_eq!(listed(&stores, tagged).await, (vec![e3, e1], 2));
    let people = EntityFilter {
        kinds: vec!["person".into()],
        ..Default::default()
    };
    assert_eq!(listed(&stores, people).await, (vec![e3], 1));

    // Types, with and without the properties.type fallback, and grouped by kind.
    let typed = EntityFilter {
        entity_types: vec!["term".into()],
        ..Default::default()
    };
    assert_eq!(listed(&stores, typed.clone()).await, (vec![e1, e5], 2));
    let fallback = EntityFilter {
        legacy_entity_type_fallback: true,
        ..typed
    };
    assert_eq!(listed(&stores, fallback).await, (vec![e2, e1, e5], 3));
    let mut grouped = EntityFilter::default();
    grouped
        .entity_types_by_kind
        .insert("concept".into(), vec!["term".into()]);
    assert_eq!(listed(&stores, grouped).await, (vec![e1, e5], 2));
    let mut empty_group = EntityFilter::default();
    empty_group
        .entity_types_by_kind
        .insert("concept".into(), Vec::new());
    assert_eq!(listed(&stores, empty_group).await, (vec![], 0));

    // Property predicates keep the comparison SQLite's json_extract gives.
    for (path, value, expected) in [
        ("$.rank", SqlValue::Integer(1), vec![e1]),
        ("$.flag", SqlValue::Bool(true), vec![e1]),
        ("$.flag", SqlValue::Integer(1), vec![e1]),
        ("$.rank", SqlValue::Float(2.5), vec![e2]),
        ("$.label", SqlValue::Text("beta".into()), vec![e3]),
        ("$.meta", SqlValue::Text("{\"a\": 1}".into()), vec![e1]),
        ("$.rank", SqlValue::Text("1".into()), vec![]),
        ("$.rank", SqlValue::Null, vec![]),
        // An all-digit segment names an object key, never an array index.
        ("$.list.0", SqlValue::Integer(5), vec![e3]),
    ] {
        let count = expected.len() as u64;
        let filter = EntityFilter::default().property_eq(path, value.clone());
        assert_eq!(
            listed(&stores, filter).await,
            (expected, count),
            "{path} = {value:?}"
        );
    }
    assert_eq!(
        listed(
            &stores,
            EntityFilter::default().property_prefix("$.label", "alpha")
        )
        .await,
        (vec![e1], 1)
    );
    assert!(matches!(
        stores
            .count_entities(
                "ns",
                EntityFilter::default().property_eq("$.a-b", SqlValue::Integer(1))
            )
            .await,
        Err(StorageError::InvalidInput { .. })
    ));

    // Listed namespaces replace the argument.
    let both = EntityFilter {
        namespaces: vec!["ns".into(), "other".into()],
        name_exact: Some("Alpha".into()),
        ..Default::default()
    };
    assert_eq!(listed(&stores, both).await, (vec![e6, e1], 2));

    // names_ci gives one entity per folded name, the newest, and no total; an exact id page
    // needs no total either.
    let names = EntityFilter {
        names_ci: vec!["ALPHA".into(), "beta".into(), "zzz".into()],
        ..Default::default()
    };
    let named = stores
        .query_entities("ns", names, page.clone())
        .await
        .expect("names");
    assert_eq!((ids(&named.items), named.total), (vec![e3, e1], None));
    let by_id = EntityFilter {
        ids: vec![e1, e3],
        ..Default::default()
    };
    let by_id = stores
        .query_entities(
            "ns",
            by_id,
            PageRequest {
                offset: 0,
                limit: 2,
            },
        )
        .await
        .expect("ids");
    assert_eq!((ids(&by_id.items), by_id.total), (vec![e3, e1], None));

    // Seek pages walk the insertion sequence.
    let first = stores
        .query_entities_after("ns", EntityFilter::default(), None, 2)
        .await
        .expect("seek");
    assert_eq!(ids(&first.items), vec![e1, e2]);
    let cursor = first.next_after.expect("more rows");
    assert_eq!(cursor.id, e2);
    assert_eq!(
        stores.entity_sequence(e2).await.expect("sequence"),
        Some(cursor.sequence)
    );
    let earlier = stores
        .entity_sequence(e1)
        .await
        .expect("sequence")
        .expect("e1 has one");
    assert!(earlier < cursor.sequence);
    assert_eq!(
        stores
            .entity_sequence(Uuid::new_v4())
            .await
            .expect("sequence"),
        None
    );
    let rest = stores
        .query_entities_after("ns", EntityFilter::default(), Some(cursor), 2)
        .await
        .expect("seek");
    assert_eq!((ids(&rest.items), rest.next_after), (vec![e3, e5], None));

    // Keys: the live holder, and the keys a deleted entity released that another holds now.
    for (key, holder) in [("k1", Some(e1)), ("k2", Some(e2)), ("k3", None)] {
        let found = stores
            .get_entity_by_key("ns", "concept", key)
            .await
            .expect("key");
        assert_eq!(found.map(|entity| entity.id), holder, "{key}");
    }
    let taken = stores.taken_entity_keys(e4).await.expect("taken");
    let taken: Vec<_> = taken
        .iter()
        .map(|held| (held.kind.as_str(), held.key.as_str(), held.holder_id))
        .collect();
    assert_eq!(taken, vec![("concept", "k2", e2)]);

    // Live counts by stored type.
    let mut by_type = stores
        .count_entities_by_type(&["ns".to_owned()])
        .await
        .expect("by type")
        .expect("served");
    by_type.sort();
    assert_eq!(
        by_type,
        vec![
            (None, 1),
            (Some("human".to_owned()), 1),
            (Some("term".to_owned()), 2)
        ]
    );
    assert_eq!(
        stores.count_entities_by_type(&[]).await.expect("by type"),
        Some(vec![])
    );

    drop(stores);
    drop_schema(&mut writer).await;
}

fn note_property(
    path: &str,
    op: khive_storage::note::FilterOp,
    value: SqlValue,
) -> khive_storage::NoteFilter {
    khive_storage::NoteFilter {
        property_filters: vec![khive_storage::note::PropertyFilter {
            json_path: path.into(),
            op,
            value,
        }],
        ..Default::default()
    }
}

/// The ids of the first ten notes `filter` selects in `ns`, and the total.
async fn notes_listed(
    stores: &PostgresStores,
    filter: khive_storage::NoteFilter,
) -> (Vec<Uuid>, Option<u64>) {
    use khive_storage::NoteStore;
    let page = stores
        .query_notes_filtered(
            "ns",
            &filter,
            PageRequest {
                offset: 0,
                limit: 10,
            },
        )
        .await
        .expect("filtered page");
    (page.items.iter().map(|note| note.id).collect(), page.total)
}

#[tokio::test]
async fn the_shared_stores_read_notes_with_the_sqlite_filter_meanings() {
    use khive_storage::note::{
        FilterOp, NoteMailboxScope, NoteSeekAfter, NoteStatusSelector, NoteTagMode, NoteTimeOrder,
    };
    use khive_storage::{NoteFilter, NoteStore, SortDir};

    let Some(url) = live_url() else { return };
    let schema = fresh_schema("note_reads");
    let mut writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open read-write");
    let [n1, n2, n3, n4, n5, n6, n7, anchor, e1, e2] = [(); 10].map(|()| Uuid::new_v4());
    let seed = format!(
        r#"INSERT INTO "{schema}".notes
             (id, namespace, kind, status, properties, created_at, updated_at, deleted_at,
              expires_at, key)
           VALUES
             ('{n1}', 'ns', 'observation', 'active',
              '{{"rank":1,"flag":true,"label":"alpha-one","tags":["Red","blue"]}}',
              100, 100, NULL, NULL, 'k1'),
             ('{n2}', 'ns', 'observation', 'active',
              '{{"rank":2.5,"label":"beta","tags":["red"]}}', 200, 200, NULL, NULL, NULL),
             ('{n3}', 'ns', 'message', 'active',
              '{{"direction":"inbound","to_actor":"me","label":"  "}}',
              300, 300, NULL, NULL, NULL),
             ('{n4}', 'ns', 'message', 'active',
              '{{"direction":"outbound","from_actor":"other"}}', 310, 310, NULL, NULL, NULL),
             ('{n5}', 'ns', 'insight', 'archived', NULL, 50, 50, NULL, 70, NULL),
             ('{n6}', 'ns', 'observation', 'active', '{{}}', 400, 450, 450, NULL, NULL),
             ('{n7}', 'other', 'observation', 'active', '{{"label":"Alpha-two"}}',
              500, 500, NULL, NULL, NULL);
           INSERT INTO "{schema}".graph_edges
             (namespace, id, source_id, target_id, relation, created_at, updated_at, deleted_at)
           VALUES ('ns', '{e1}', '{n1}', '{anchor}', 'annotates', 100, 100, NULL),
                  ('ns', '{e2}', '{n2}', '{anchor}', 'annotates', 200, 200, 210);"#
    );
    let transaction = writer.write_transaction("test_seed").await.expect("seed");
    transaction.batch_execute(&seed).await.expect("seed rows");
    transaction.commit().await.expect("commit the seed");

    let reader = PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
        .await
        .expect("open read-only");
    let stores = PostgresStores::new(reader);
    let ids = |notes: &[khive_storage::Note]| notes.iter().map(|n| n.id).collect::<Vec<_>>();
    let page = PageRequest {
        offset: 0,
        limit: 10,
    };

    // Newest first, live rows of the one namespace, the total from the same snapshot.
    let all = stores
        .query_notes("ns", None, page.clone())
        .await
        .expect("page");
    assert_eq!(
        (ids(&all.items), all.total),
        (vec![n4, n3, n2, n1, n5], Some(5))
    );
    let messages = stores
        .query_notes("ns", Some("message"), page.clone())
        .await
        .expect("kind page");
    assert_eq!(
        (ids(&messages.items), messages.total),
        (vec![n4, n3], Some(2))
    );
    let free = stores
        .query_notes_count_free("ns", None, page.clone())
        .await
        .expect("count-free page");
    assert_eq!(
        (ids(&free.items), free.total),
        (vec![n4, n3, n2, n1, n5], None)
    );
    assert_eq!(stores.count_notes("ns", None).await.expect("count"), 5);
    assert_eq!(
        stores
            .count_notes_in_namespaces(&["ns".into(), "other".into(), "ns".into()], None)
            .await
            .expect("count across namespaces"),
        6
    );
    let mut by_kind = stores
        .count_notes_by_kind(&["ns".into()], None)
        .await
        .expect("by kind")
        .expect("served");
    by_kind.sort();
    assert_eq!(
        by_kind,
        vec![("insight".to_owned(), 1), ("observation".to_owned(), 2)]
    );
    assert_eq!(
        stores
            .count_notes_by_kind(&["ns".into()], Some(anchor))
            .await
            .expect("annotating"),
        Some(vec![("observation".to_owned(), 1)])
    );

    // Reads by id, with and without tombstones.
    assert!(stores.get_note(n6).await.expect("get").is_none());
    let tombstone = stores
        .get_note_including_deleted(n6)
        .await
        .expect("get including deleted")
        .expect("present");
    assert_eq!(tombstone.deleted_at, Some(450));
    let missing = Uuid::new_v4();
    assert_eq!(
        ids(&stores
            .get_notes_batch(&[n1, n6, missing])
            .await
            .expect("batch")),
        vec![n1]
    );
    let mut both = ids(&stores
        .get_notes_batch_including_deleted(&[n1, n6, missing])
        .await
        .expect("batch including deleted"));
    both.sort();
    let mut expected = vec![n1, n6];
    expected.sort();
    assert_eq!(both, expected);
    let visibility = stores
        .get_note_visibility_batch(&[n6, missing])
        .await
        .expect("visibility");
    assert_eq!(visibility.len(), 1);
    assert_eq!(
        (
            visibility[0].id,
            visibility[0].namespace.as_str(),
            visibility[0].deleted_at
        ),
        (n6, "ns", Some(450))
    );
    assert!(stores.note_sequence(n1).await.expect("sequence").is_some());
    assert_eq!(stores.note_sequence(missing).await.expect("sequence"), None);
    assert_eq!(
        ids(&stores
            .get_live_notes_by_key("ns", "k1", None)
            .await
            .expect("by key")),
        vec![n1]
    );

    // Property predicates keep the comparison SQLite's json_extract gives.
    let text = |value: &str| SqlValue::Text(value.into());
    for (path, op, value, expected) in [
        ("$.rank", FilterOp::Eq, SqlValue::Integer(1), vec![n1]),
        ("$.flag", FilterOp::Eq, SqlValue::Bool(true), vec![n1]),
        ("$.rank", FilterOp::Eq, SqlValue::Float(2.5), vec![n2]),
        ("$.rank", FilterOp::Eq, text("1"), vec![]),
        ("$.rank", FilterOp::Gt, SqlValue::Integer(1), vec![n2]),
        ("$.label", FilterOp::Lt, SqlValue::Integer(5), vec![]),
        (
            "$.label",
            FilterOp::Gt,
            SqlValue::Integer(5),
            vec![n3, n2, n1],
        ),
        ("$.rank", FilterOp::Ne, SqlValue::Integer(1), vec![n2]),
        (
            "$.rank",
            FilterOp::EqOrMissing,
            SqlValue::Integer(1),
            vec![n4, n3, n1, n5],
        ),
        (
            "$.label",
            FilterOp::In(vec![text("beta"), text("alpha-one")]),
            SqlValue::Null,
            vec![n2, n1],
        ),
        (
            "$.label",
            FilterOp::NotInOrMissing(vec![text("beta")]),
            SqlValue::Null,
            vec![n4, n3, n1, n5],
        ),
        ("$.rank", FilterOp::JsonTypeEq, text("real"), vec![n2]),
        ("$.rank", FilterOp::JsonTypeEq, text("integer"), vec![n1]),
        ("$.flag", FilterOp::JsonTypeEq, text("true"), vec![n1]),
        (
            "$.rank",
            FilterOp::JsonTypeMissing,
            SqlValue::Null,
            vec![n4, n3, n5],
        ),
        (
            "$.label",
            FilterOp::MissingNullOrSpaceEmptyText,
            SqlValue::Null,
            vec![n4, n3, n5],
        ),
        (
            "$.label",
            FilterOp::TextStartsWithIndexed,
            text("alpha"),
            vec![n1],
        ),
        ("$.flag", FilterOp::TrueOrTextTrue, SqlValue::Null, vec![n1]),
    ] {
        let label = format!("{path} {op:?} {value:?}");
        let total = Some(expected.len() as u64);
        assert_eq!(
            notes_listed(&stores, note_property(path, op, value)).await,
            (expected, total),
            "{label}"
        );
    }

    // Tags fold ASCII case; status, tombstones, namespaces and the mailbox narrow or widen.
    let tags = |tags: &[&str], tag_mode| NoteFilter {
        tags: tags.iter().map(|tag| (*tag).to_owned()).collect(),
        tag_mode,
        ..Default::default()
    };
    assert_eq!(
        notes_listed(&stores, tags(&["RED"], NoteTagMode::Any)).await,
        (vec![n2, n1], Some(2))
    );
    assert_eq!(
        notes_listed(&stores, tags(&["red", "BLUE"], NoteTagMode::All)).await,
        (vec![n1], Some(1))
    );
    let status = |status| NoteFilter {
        note_status: Some(status),
        ..Default::default()
    };
    assert_eq!(
        notes_listed(&stores, status(NoteStatusSelector::Archived)).await,
        (vec![n5], Some(1))
    );
    assert_eq!(
        notes_listed(&stores, status(NoteStatusSelector::Active)).await,
        (vec![n4, n3, n2, n1], Some(4))
    );
    assert_eq!(
        notes_listed(&stores, NoteFilter::default().include_deleted()).await,
        (vec![n6, n4, n3, n2, n1, n5], Some(6))
    );
    let across = NoteFilter {
        namespaces: vec!["ns".into(), "other".into()],
        kind: Some("observation".into()),
        ..Default::default()
    };
    assert_eq!(
        notes_listed(&stores, across).await,
        (vec![n7, n2, n1], Some(3))
    );
    let mailbox = NoteFilter {
        mailbox: Some(NoteMailboxScope {
            actor_id: "me".into(),
            legacy_local: false,
        }),
        ..Default::default()
    };
    assert_eq!(
        notes_listed(&stores, mailbox).await,
        (vec![n3, n2, n1, n5], Some(4))
    );

    // Orders: a property order puts the missing values last when descending; an expiry
    // order puts the missing expiries first.
    let by_rank = NoteFilter {
        order_by: Some(("$.rank".into(), SortDir::Desc)),
        ..Default::default()
    };
    assert_eq!(notes_listed(&stores, by_rank).await.0[..2], [n2, n1]);
    let by_expiry = NoteFilter {
        time_order: Some(NoteTimeOrder::ExpiresAt),
        ..Default::default()
    };
    assert_eq!(notes_listed(&stores, by_expiry).await.0.last(), Some(&n5));

    // Bounded, counted in one snapshot, seeking past a boundary, and by insertion sequence.
    assert_eq!(
        ids(&stores
            .query_notes_filtered_bounded("ns", &NoteFilter::default(), 2)
            .await
            .expect("bounded")),
        vec![n4, n3, n2]
    );
    let message_filter = NoteFilter {
        kind: Some("message".into()),
        ..Default::default()
    };
    let filters = [NoteFilter::default(), message_filter];
    assert_eq!(
        stores
            .count_notes_filtered_in_snapshot("ns", &filters)
            .await
            .expect("counts"),
        vec![5, 2]
    );
    let bounded = stores
        .count_notes_filtered_bounded_in_snapshot("ns", &filters, 3)
        .await
        .expect("bounded counts");
    assert_eq!(
        bounded
            .iter()
            .map(|count| (count.count, count.cap, count.saturated))
            .collect::<Vec<_>>(),
        vec![(3, 3, true), (2, 3, false)]
    );
    let after = NoteFilter {
        after: Some(NoteSeekAfter {
            created_at: 300,
            id: n3,
        }),
        ..Default::default()
    };
    let seek = stores
        .query_notes_filtered_count_free("ns", &after, page.clone())
        .await
        .expect("seek");
    assert_eq!((ids(&seek.items), seek.total), (vec![n2, n1, n5], None));

    let mut by_sequence = Vec::new();
    for id in [n1, n2, n3, n4, n5] {
        let sequence = stores.note_sequence(id).await.expect("sequence");
        by_sequence.push((sequence.expect("assigned"), id));
    }
    by_sequence.sort();
    let mut walked = Vec::new();
    let mut cursor = None;
    loop {
        let step = stores
            .query_notes_filtered_after("ns", &NoteFilter::default(), cursor, 2)
            .await
            .expect("sequence page");
        assert!(step.items.len() <= 2);
        walked.extend(ids(&step.items));
        match step.next_after {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    assert_eq!(
        walked,
        by_sequence.iter().map(|(_, id)| *id).collect::<Vec<_>>()
    );

    // Refusals keep SQLite's kinds.
    assert!(matches!(
        stores
            .query_notes_filtered(
                "ns",
                &note_property("$.a-b", FilterOp::Eq, SqlValue::Integer(1)),
                page.clone()
            )
            .await,
        Err(StorageError::InvalidInput { .. })
    ));
    assert!(matches!(
        stores
            .query_notes_filtered(
                "ns",
                &note_property("$.due", FilterOp::Rfc3339Valid, SqlValue::Null),
                page.clone()
            )
            .await,
        Err(StorageError::Unsupported { .. })
    ));
    let counted_seek = NoteFilter {
        after: Some(NoteSeekAfter {
            created_at: 300,
            id: n3,
        }),
        ..Default::default()
    };
    assert!(matches!(
        stores.query_notes_filtered("ns", &counted_seek, page).await,
        Err(StorageError::InvalidInput { .. })
    ));

    drop(stores);
    drop_schema(&mut writer).await;
}

#[tokio::test]
async fn an_all_digit_path_segment_names_an_object_key_and_never_an_array_index() {
    use khive_storage::note::FilterOp;

    let Some(url) = live_url() else { return };
    let schema = fresh_schema("digit_keys");
    let mut writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open read-write");
    let [in_array, in_object, at_top] = [(); 3].map(|()| Uuid::new_v4());
    let seed = format!(
        r#"INSERT INTO "{schema}".notes
             (id, namespace, kind, status, properties, created_at, updated_at)
           VALUES
             ('{in_array}', 'ns', 'observation', 'active', '{{"a":[5]}}', 100, 100),
             ('{in_object}', 'ns', 'observation', 'active', '{{"a":{{"0":7}}}}', 200, 200),
             ('{at_top}', 'ns', 'observation', 'active', '{{"7":"x"}}', 300, 300);"#
    );
    let transaction = writer.write_transaction("test_seed").await.expect("seed");
    transaction.batch_execute(&seed).await.expect("seed rows");
    transaction.commit().await.expect("commit the seed");

    let reader = PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
        .await
        .expect("open read-only");
    let stores = PostgresStores::new(reader);
    assert_eq!(
        notes_listed(
            &stores,
            note_property("$.a.0", FilterOp::Eq, SqlValue::Integer(5))
        )
        .await,
        (vec![], Some(0)),
        "a digit segment does not index into an array"
    );
    assert_eq!(
        notes_listed(
            &stores,
            note_property("$.a.0", FilterOp::Eq, SqlValue::Integer(7))
        )
        .await,
        (vec![in_object], Some(1)),
        "a digit segment reads the object key of that name"
    );
    assert_eq!(
        notes_listed(
            &stores,
            note_property("$.7", FilterOp::Eq, SqlValue::Text("x".into()))
        )
        .await,
        (vec![at_top], Some(1)),
        "a digit segment at the top reads the top-level key"
    );

    drop(stores);
    drop_schema(&mut writer).await;
}
