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
