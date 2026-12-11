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

mod graph_reads {
    use super::{drop_schema, fresh_schema, live_url};
    use chrono::TimeZone;
    use khive_db_postgres::{OpenMode, PostgresStore, PostgresStores};
    use khive_storage::{EdgeRelation, GraphStore, LinkId, StorageError};
    use uuid::Uuid;

    async fn exec_seed(writer: &mut PostgresStore, sql: &str) {
        let transaction = writer.write_transaction("test_seed").await.expect("seed");
        transaction.batch_execute(sql).await.expect("seed rows");
        transaction.commit().await.expect("commit the seed");
    }

    #[tokio::test]
    async fn edge_point_batch_and_sequence_reads_match_sqlite_rules() {
        let Some(url) = live_url() else { return };
        let schema = fresh_schema("graph_point");
        let mut writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open read-write");

        let src = Uuid::new_v4();
        let tgt = Uuid::new_v4();
        let live_id = LinkId(Uuid::new_v4());
        let second_id = LinkId(Uuid::new_v4());
        let deleted_id = LinkId(Uuid::new_v4());
        let bad_id = LinkId(Uuid::new_v4());
        let missing_id = LinkId(Uuid::new_v4());

        exec_seed(
            &mut writer,
            &format!(
                r#"INSERT INTO "{schema}".graph_edges
                     (namespace, id, source_id, target_id, relation, weight,
                      created_at, updated_at, deleted_at, metadata, target_backend)
                   VALUES
                     ('ns', '{live_id}', '{src}', '{tgt}', 'extends', 0.75,
                      1000, 2000, NULL, '{{"note":"ok"}}', 'remote-b'),
                     ('ns', '{second_id}', '{tgt}', '{src}', 'part_of', 0.5,
                      1100, 2100, NULL, NULL, NULL),
                     ('ns', '{deleted_id}', '{src}', '{tgt}', 'supports', 0.25,
                      1200, 2200, 3200, NULL, NULL),
                     ('ns', '{bad_id}', '{src}', '{tgt}', 'not_a_relation', 0.5,
                      1300, 2300, NULL, NULL, NULL);"#
            ),
        )
        .await;

        let reader = PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
            .await
            .expect("open read-only");
        let stores = PostgresStores::new(reader);

        let edge = stores
            .get_edge(live_id)
            .await
            .expect("get_edge")
            .expect("live edge");
        assert_eq!(edge.id, live_id);
        assert_eq!(edge.namespace, "ns");
        assert_eq!((edge.source_id, edge.target_id), (src, tgt));
        assert_eq!(edge.relation, EdgeRelation::Extends);
        assert!((edge.weight - 0.75).abs() < 1e-12);
        assert_eq!(
            edge.created_at,
            chrono::Utc.timestamp_micros(1000).single().unwrap()
        );
        assert_eq!(
            edge.updated_at,
            chrono::Utc.timestamp_micros(2000).single().unwrap()
        );
        assert_eq!(edge.deleted_at, None);
        assert_eq!(edge.metadata, Some(serde_json::json!({"note": "ok"})));
        assert_eq!(edge.target_backend.as_deref(), Some("remote-b"));

        assert!(stores.get_edge(deleted_id).await.expect("read").is_none());
        assert!(stores.get_edge(missing_id).await.expect("read").is_none());

        let deleted = stores
            .get_edge_including_deleted(deleted_id)
            .await
            .expect("read including deleted")
            .expect("deleted edge");
        assert_eq!(
            deleted.deleted_at,
            Some(chrono::Utc.timestamp_micros(3200).single().unwrap())
        );

        let by_key = stores
            .get_edge_by_natural_key_including_deleted("ns", src, tgt, EdgeRelation::Supports)
            .await
            .expect("by natural key")
            .expect("tombstoned edge by natural key");
        assert_eq!(by_key.id, deleted_id);
        assert!(stores
            .get_edge_by_natural_key_including_deleted("other", src, tgt, EdgeRelation::Supports)
            .await
            .expect("wrong namespace")
            .is_none());

        assert!(stores.get_edges(&[]).await.expect("empty").is_empty());
        let batch = stores
            .get_edges(&[live_id, deleted_id, missing_id, second_id])
            .await
            .expect("get_edges");
        let batch_ids: std::collections::HashSet<LinkId> = batch.iter().map(|e| e.id).collect();
        assert_eq!(batch_ids.len(), 2);
        assert!(batch_ids.contains(&live_id));
        assert!(batch_ids.contains(&second_id));

        let outcomes = stores
            .get_edge_read_outcomes(&[live_id, missing_id, deleted_id, bad_id, live_id])
            .await
            .expect("get_edge_read_outcomes");
        assert_eq!(outcomes.len(), 5);
        assert_eq!(outcomes[0].as_ref().unwrap().as_ref().unwrap().id, live_id);
        assert!(outcomes[1].as_ref().unwrap().is_none());
        assert!(outcomes[2].as_ref().unwrap().is_none());
        assert!(
            outcomes[3].is_err(),
            "corrupt relation decodes as per-entry Err"
        );
        assert_eq!(outcomes[4].as_ref().unwrap().as_ref().unwrap().id, live_id);

        let seq1 = stores
            .edge_sequence(Uuid::from(live_id))
            .await
            .expect("edge_sequence")
            .expect("sequence assigned");
        let seq2 = stores
            .edge_sequence(Uuid::from(second_id))
            .await
            .expect("edge_sequence")
            .expect("sequence assigned");
        assert!(seq1 < seq2);
        assert!(stores
            .edge_sequence(Uuid::from(missing_id))
            .await
            .expect("missing sequence")
            .is_none());

        let seqs = stores
            .edge_sequences(&[
                Uuid::from(live_id),
                Uuid::from(missing_id),
                Uuid::from(second_id),
            ])
            .await
            .expect("edge_sequences");
        let seq_map: std::collections::HashMap<Uuid, i64> = seqs.into_iter().collect();
        assert_eq!(seq_map.len(), 2);
        assert_eq!(seq_map[&Uuid::from(live_id)], seq1);
        assert_eq!(seq_map[&Uuid::from(second_id)], seq2);

        match stores.upsert_edge(edge).await {
            Err(StorageError::Unsupported { operation, .. }) => {
                assert_eq!(operation, "upsert_edge");
            }
            other => panic!("expected upsert_edge refusal, got {other:?}"),
        }

        drop(stores);
        drop_schema(&mut writer).await;
    }

    #[tokio::test]
    async fn edge_queries_filters_sorting_and_seek_pagination_match_sqlite_rules() {
        let Some(url) = live_url() else { return };
        let schema = fresh_schema("graph_query");
        let mut writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open read-write");

        let n1 = Uuid::from_u128(1);
        let n2 = Uuid::from_u128(2);
        let n3 = Uuid::from_u128(3);
        let e1 = LinkId(Uuid::from_u128(10));
        let e2 = LinkId(Uuid::from_u128(20));
        let e3 = LinkId(Uuid::from_u128(30));
        let e4 = LinkId(Uuid::from_u128(40));
        let e_del = LinkId(Uuid::from_u128(50));

        exec_seed(
            &mut writer,
            &format!(
                r#"INSERT INTO "{schema}".graph_edges
                     (namespace, id, source_id, target_id, relation, weight,
                      created_at, updated_at, deleted_at)
                   VALUES
                     ('ns-a', '{e3}', '{n1}', '{n2}', 'extends',  0.5, 1000, 1000, NULL),
                     ('ns-a', '{e1}', '{n1}', '{n3}', 'part_of',  0.5, 1000, 1000, NULL),
                     ('ns-b', '{e2}', '{n2}', '{n3}', 'supports', 0.9, 2000, 2000, NULL),
                     ('ns-c', '{e4}', '{n3}', '{n1}', 'extends',  0.2, 3000, 3000, NULL),
                     ('ns-a', '{e_del}', '{n1}', '{n2}', 'supports', 1.0, 4000, 4000, 4500);"#
            ),
        )
        .await;

        let reader = PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
            .await
            .expect("open read-only");
        let stores = PostgresStores::new(reader);

        // Default sort: created_at DESC, id DESC; total is None; deleted excluded.
        let default_page = stores
            .query_edges(
                khive_storage::EdgeFilter::default(),
                vec![],
                khive_storage::PageRequest {
                    offset: 0,
                    limit: 10,
                },
            )
            .await
            .expect("query_edges default");
        assert_eq!(default_page.total, None);
        let ids: Vec<LinkId> = default_page.items.iter().map(|e| e.id).collect();
        assert_eq!(ids, vec![e4, e2, e3, e1]);

        // Sort by weight ASC with id ASC tie-break on equal weights (e1 < e3).
        let by_weight = stores
            .query_edges(
                khive_storage::EdgeFilter::default(),
                vec![khive_storage::SortOrder {
                    field: khive_storage::EdgeSortField::Weight,
                    direction: khive_storage::SortDirection::Asc,
                }],
                khive_storage::PageRequest {
                    offset: 0,
                    limit: 10,
                },
            )
            .await
            .expect("query_edges by weight");
        let w_ids: Vec<LinkId> = by_weight.items.iter().map(|e| e.id).collect();
        assert_eq!(w_ids, vec![e4, e1, e3, e2]);

        // Combined filter: relations, weight range, source_ids, target_ids, created_at [start, end).
        let filtered = stores
            .query_edges(
                khive_storage::EdgeFilter {
                    ids: vec![e1, e2, e3],
                    source_ids: vec![n1, n2],
                    target_ids: vec![n2, n3],
                    relations: vec![EdgeRelation::Extends, EdgeRelation::PartOf],
                    min_weight: Some(0.4),
                    max_weight: Some(0.6),
                    created_at: Some(khive_storage::TimeRange {
                        start: Some(chrono::Utc.timestamp_micros(1000).single().unwrap()),
                        end: Some(chrono::Utc.timestamp_micros(2000).single().unwrap()),
                    }),
                },
                vec![],
                khive_storage::PageRequest {
                    offset: 0,
                    limit: 10,
                },
            )
            .await
            .expect("filtered query");
        let f_ids: Vec<LinkId> = filtered.items.iter().map(|e| e.id).collect();
        assert_eq!(f_ids, vec![e3, e1]);

        // Offset > i64::MAX is rejected with InvalidInput.
        let bad_offset = stores
            .query_edges(
                khive_storage::EdgeFilter::default(),
                vec![],
                khive_storage::PageRequest {
                    offset: u64::MAX,
                    limit: 1,
                },
            )
            .await;
        assert!(matches!(bad_offset, Err(StorageError::InvalidInput { .. })));

        // Multi-namespace query with offset paging and duplicate namespace entry.
        let empty_ns = stores
            .query_edges_in_namespaces(
                &[],
                khive_storage::EdgeFilter::default(),
                vec![],
                khive_storage::PageRequest::default(),
            )
            .await
            .expect("empty namespaces");
        assert!(empty_ns.items.is_empty());
        assert_eq!(empty_ns.total, None);

        let ns_page = stores
            .query_edges_in_namespaces(
                &["ns-a".to_owned(), "ns-b".to_owned(), "ns-a".to_owned()],
                khive_storage::EdgeFilter::default(),
                vec![],
                khive_storage::PageRequest {
                    offset: 1,
                    limit: 2,
                },
            )
            .await
            .expect("ns query");
        let ns_ids: Vec<LinkId> = ns_page.items.iter().map(|e| e.id).collect();
        assert_eq!(ns_ids, vec![e3, e1]);

        // Keyset seek by id ASC (exact multiple of page size yields next_after = None).
        let seek1 = stores
            .query_edges_after(khive_storage::EdgeFilter::default(), None, 2)
            .await
            .expect("seek1");
        assert_eq!(
            seek1.items.iter().map(|e| e.id).collect::<Vec<_>>(),
            vec![e1, e2]
        );
        assert_eq!(seek1.next_after, Some(Uuid::from(e2)));

        let seek2 = stores
            .query_edges_after(khive_storage::EdgeFilter::default(), seek1.next_after, 2)
            .await
            .expect("seek2");
        assert_eq!(
            seek2.items.iter().map(|e| e.id).collect::<Vec<_>>(),
            vec![e3, e4]
        );
        assert_eq!(seek2.next_after, None);

        // Insertion-sequence seek pagination preserves insert order (e3, e1, e2, e4).
        let zero_seq = stores
            .query_edges_sequence_after(khive_storage::EdgeFilter::default(), None, 0)
            .await
            .expect("seq limit 0");
        assert!(zero_seq.items.is_empty());
        assert_eq!(zero_seq.next_after, None);

        let seq1 = stores
            .query_edges_sequence_after(khive_storage::EdgeFilter::default(), None, 2)
            .await
            .expect("seq1");
        assert_eq!(
            seq1.items.iter().map(|e| e.id).collect::<Vec<_>>(),
            vec![e3, e1]
        );
        let cursor = seq1.next_after.expect("more rows remain");
        assert_eq!(cursor.id, Uuid::from(e1));

        let seq2 = stores
            .query_edges_sequence_after(khive_storage::EdgeFilter::default(), Some(cursor), 2)
            .await
            .expect("seq2");
        assert_eq!(
            seq2.items.iter().map(|e| e.id).collect::<Vec<_>>(),
            vec![e2, e4]
        );
        assert_eq!(seq2.next_after, None);

        drop(stores);
        drop_schema(&mut writer).await;
    }

    #[tokio::test]
    async fn edge_counts_and_endpoint_base_breakdowns_match_sqlite_rules() {
        let Some(url) = live_url() else { return };
        let schema = fresh_schema("graph_counts");
        let mut writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open read-write");

        let e1 = Uuid::new_v4();
        let e2 = Uuid::new_v4();
        let e_dead = Uuid::new_v4();
        let n1 = Uuid::new_v4();
        let n2 = Uuid::new_v4();
        let n_dead = Uuid::new_v4();
        let ghost_a = Uuid::new_v4();
        let ghost_b = Uuid::new_v4();
        let both = Uuid::new_v4();
        let mem_src = Uuid::new_v4();
        let mem_tgt = Uuid::new_v4();

        let mk_id = || Uuid::new_v4();
        exec_seed(
            &mut writer,
            &format!(
                r#"INSERT INTO "{schema}".entities (id, namespace, kind, name, created_at, updated_at)
                   VALUES ('{e1}', 'ns-a', 'concept', 'E1', 1, 1),
                          ('{e2}', 'ns-a', 'concept', 'E2', 1, 1),
                          ('{e_dead}', 'ns-a', 'concept', 'EDead', 1, 1),
                          ('{both}', 'ns-a', 'concept', 'Both', 1, 1);
                   UPDATE "{schema}".entities SET deleted_at = 5, version = 2 WHERE id = '{e_dead}';
                   INSERT INTO "{schema}".notes (id, namespace, kind, created_at, updated_at, deleted_at)
                   VALUES ('{n1}', 'ns-a', 'observation', 1, 1, NULL),
                          ('{n2}', 'ns-a', 'observation', 1, 1, NULL),
                          ('{n_dead}', 'ns-a', 'observation', 1, 1, 5),
                          ('{both}', 'ns-a', 'observation', 1, 1, NULL),
                          ('{mem_src}', 'hidden', 'memory', 1, 1, NULL),
                          ('{mem_tgt}', 'ns-a', 'memory', 1, 1, NULL);
                   INSERT INTO "{schema}".graph_edges
                     (namespace, id, source_id, target_id, relation, weight, created_at, updated_at, deleted_at)
                   VALUES
                     ('ns-a', '{}', '{e1}', '{e2}', 'contains',   1.0, 1, 1, NULL),
                     ('ns-a', '{}', '{n1}', '{e1}', 'annotates',  1.0, 1, 1, NULL),
                     ('ns-a', '{}', '{e2}', '{n2}', 'annotates',  1.0, 1, 1, NULL),
                     ('ns-a', '{}', '{n1}', '{n2}', 'supports',   1.0, 1, 1, NULL),
                     ('ns-a', '{}', '{both}', '{e2}', 'supports', 1.0, 1, 1, NULL),
                     ('ns-a', '{}', '{ghost_a}', '{ghost_b}', 'depends_on', 1.0, 1, 1, NULL),
                     ('ns-a', '{}', '{e1}', '{e_dead}', 'contains', 1.0, 1, 1, NULL),
                     ('ns-a', '{}', '{n_dead}', '{e1}', 'annotates', 1.0, 1, 1, NULL),
                     ('ns-a', '{}', '{e1}', '{e2}', 'extends',    1.0, 1, 1, 9),
                     ('ns-b', '{}', '{e1}', '{e2}', 'contains',   1.0, 1, 1, NULL),
                     ('hidden', '{}', '{mem_src}', '{mem_tgt}', 'supersedes', 1.0, 1, 1, NULL),
                     ('ns-a', '{}', '{mem_src}', '{mem_tgt}', 'supports', 1.0, 1, 1, NULL);"#,
                mk_id(),
                mk_id(),
                mk_id(),
                mk_id(),
                mk_id(),
                mk_id(),
                mk_id(),
                mk_id(),
                mk_id(),
                mk_id(),
                mk_id(),
                mk_id(),
            ),
        )
        .await;

        let reader = PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
            .await
            .expect("open read-only");
        let stores = PostgresStores::new(reader);

        // Live edges in ns-a: 7 (6 base cases + mem_src->mem_tgt supports); excludes 2 tombstoned endpoints and 1 deleted edge.
        assert_eq!(
            stores
                .count_edges_in_namespaces(
                    &["ns-a".to_owned()],
                    khive_storage::EdgeFilter::default()
                )
                .await
                .expect("count ns-a"),
            7
        );
        // Across entire schema: 7 in ns-a + 1 in ns-b + 1 in hidden = 9.
        assert_eq!(
            stores
                .count_edges(khive_storage::EdgeFilter::default())
                .await
                .expect("count all"),
            9
        );
        assert_eq!(
            stores
                .count_edges_in_namespaces(&[], khive_storage::EdgeFilter::default())
                .await
                .expect("count empty"),
            0
        );

        let by_rel_all: std::collections::HashMap<_, _> = stores
            .count_edges_by_relation()
            .await
            .expect("by relation")
            .into_iter()
            .collect();
        assert_eq!(by_rel_all.get(&EdgeRelation::Contains), Some(&2));
        assert_eq!(by_rel_all.get(&EdgeRelation::Annotates), Some(&2));
        assert_eq!(by_rel_all.get(&EdgeRelation::Supports), Some(&3));
        assert_eq!(by_rel_all.get(&EdgeRelation::DependsOn), Some(&1));
        assert_eq!(by_rel_all.get(&EdgeRelation::Supersedes), Some(&1));
        assert!(!by_rel_all.contains_key(&EdgeRelation::Extends));

        let by_rel_ab: std::collections::HashMap<_, _> = stores
            .count_edges_by_relation_in_namespaces(&["ns-a".to_owned(), "ns-b".to_owned()])
            .await
            .expect("by relation ab")
            .into_iter()
            .collect();
        assert_eq!(by_rel_ab.get(&EdgeRelation::Supersedes), None);
        assert_eq!(by_rel_ab.get(&EdgeRelation::Contains), Some(&2));

        // Endpoint base counts: `both` resolves to entity first.
        let base_a = stores
            .count_edges_by_endpoint_base_in_namespaces(&["ns-a".to_owned()])
            .await
            .expect("base ns-a");
        assert_eq!(
            base_a,
            khive_storage::types::EdgeEndpointBaseCounts {
                entity_entity: 2, // e1->e2, both->e2
                entity_note: 1,   // e2->n2
                note_entity: 1,   // n1->e1
                note_note: 2,     // n1->n2, mem_src->mem_tgt
                unresolved: 1,    // ghost_a->ghost_b
            }
        );
        assert_eq!(base_a.total(), 7);

        let base_all = stores
            .count_edges_by_endpoint_base()
            .await
            .expect("base all");
        assert_eq!(base_all.total(), 9);

        // Combined relation + endpoint-base matches the separate counts.
        let combined = stores
            .count_edges_by_relation_and_endpoint_base_in_namespaces(&[
                "ns-a".to_owned(),
                "ns-b".to_owned(),
            ])
            .await
            .expect("combined");
        let combined_map: std::collections::HashMap<_, _> = combined.into_iter().collect();
        let mut combined_sum = khive_storage::types::EdgeEndpointBaseCounts::default();
        for (rel, counts) in &combined_map {
            assert_eq!(counts.total(), by_rel_ab[rel]);
            combined_sum.entity_entity += counts.entity_entity;
            combined_sum.entity_note += counts.entity_note;
            combined_sum.note_entity += counts.note_entity;
            combined_sum.note_note += counts.note_note;
            combined_sum.unresolved += counts.unresolved;
        }
        assert_eq!(
            combined_sum,
            stores
                .count_edges_by_endpoint_base_in_namespaces(&["ns-a".to_owned(), "ns-b".to_owned()])
                .await
                .expect("base ab")
        );

        // Hidden incoming memory edges: only the `hidden` supersedes edge is outside visible [ns-a].
        let hidden = stores
            .count_hidden_incoming_memory_edges(&[mem_tgt.to_string()], None, &["ns-a".to_owned()])
            .await
            .expect("hidden incoming");
        assert_eq!(
            hidden,
            vec![(mem_tgt.to_string(), "supersedes".to_owned(), 1)]
        );
        let hidden_filtered = stores
            .count_hidden_incoming_memory_edges(
                &[mem_tgt.to_string()],
                Some(&["supports".to_owned()]),
                &["ns-a".to_owned()],
            )
            .await
            .expect("hidden filtered");
        assert!(hidden_filtered.is_empty());

        drop(stores);
        drop_schema(&mut writer).await;
    }

    #[tokio::test]
    async fn neighbor_lookups_direction_relation_kind_and_batch_match_sqlite_rules() {
        let Some(url) = live_url() else { return };
        let schema = fresh_schema("graph_neighbors");
        let mut writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open read-write");

        let hub = Uuid::from_u128(100);
        let n_concept = Uuid::from_u128(101);
        let n_doc = Uuid::from_u128(102);
        let n_note = Uuid::from_u128(103);
        let n_deleted_ent = Uuid::from_u128(104);
        let n_in = Uuid::from_u128(105);
        let isolated = Uuid::from_u128(106);

        let e_out_concept = Uuid::from_u128(1001);
        let e_out_doc = Uuid::from_u128(1002);
        let e_out_note = Uuid::from_u128(1003);
        let e_out_dead_ent = Uuid::from_u128(1004);
        let e_in_from_concept = Uuid::from_u128(1005);
        let e_in_only = Uuid::from_u128(1006);
        let e_deleted = Uuid::from_u128(1007);

        exec_seed(
            &mut writer,
            &format!(
                r#"INSERT INTO "{schema}".entities (id, namespace, kind, name, created_at, updated_at)
                   VALUES ('{hub}', 'ns', 'concept', 'Hub', 1, 1),
                          ('{n_concept}', 'ns', 'concept', 'C', 1, 1),
                          ('{n_doc}', 'ns', 'document', 'D', 1, 1),
                          ('{n_deleted_ent}', 'ns', 'concept', 'Gone', 1, 1),
                          ('{n_in}', 'ns', 'concept', 'InNode', 1, 1);
                   UPDATE "{schema}".entities SET deleted_at = 5, version = 2 WHERE id = '{n_deleted_ent}';
                   INSERT INTO "{schema}".notes (id, namespace, kind, created_at, updated_at)
                   VALUES ('{n_note}', 'ns', 'observation', 1, 1);
                   INSERT INTO "{schema}".graph_edges
                     (namespace, id, source_id, target_id, relation, weight, created_at, updated_at, deleted_at)
                   VALUES
                     ('ns', '{e_out_concept}',  '{hub}', '{n_concept}',     'extends',   0.8, 1, 1, NULL),
                     ('ns', '{e_out_doc}',      '{hub}', '{n_doc}',         'part_of',   0.8, 1, 1, NULL),
                     ('ns', '{e_out_note}',     '{hub}', '{n_note}',        'annotates', 0.6, 1, 1, NULL),
                     ('ns', '{e_out_dead_ent}', '{hub}', '{n_deleted_ent}', 'extends',   0.9, 1, 1, NULL),
                     ('ns', '{e_in_from_concept}', '{n_concept}', '{hub}',  'extends',   0.8, 1, 1, NULL),
                     ('ns', '{e_in_only}',      '{n_in}', '{hub}',          'supports',  0.4, 1, 1, NULL),
                     ('ns', '{e_deleted}',      '{hub}', '{n_in}',          'extends',   1.0, 1, 1, 9);"#
            ),
        )
        .await;

        let reader = PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
            .await
            .expect("open read-only");
        let stores = PostgresStores::new(reader);

        // Outgoing neighbors ordered by weight DESC, node_id ASC, edge_id ASC.
        let out = stores
            .neighbors(
                hub,
                khive_storage::NeighborQuery {
                    direction: khive_storage::Direction::Out,
                    relations: None,
                    limit: None,
                    min_weight: None,
                },
            )
            .await
            .expect("out neighbors");
        assert_eq!(
            out.iter().map(|h| h.node_id).collect::<Vec<_>>(),
            vec![n_deleted_ent, n_concept, n_doc, n_note]
        );

        // Relation + min_weight filters in In direction.
        let incoming = stores
            .neighbors(
                hub,
                khive_storage::NeighborQuery {
                    direction: khive_storage::Direction::In,
                    relations: Some(vec![EdgeRelation::Extends, EdgeRelation::Supports]),
                    limit: None,
                    min_weight: Some(0.5),
                },
            )
            .await
            .expect("in neighbors");
        assert_eq!(incoming.len(), 1);
        assert_eq!(incoming[0].node_id, n_concept);
        assert_eq!(incoming[0].edge_id, e_in_from_concept);

        // Direction::Both includes both arms.
        let both = stores
            .neighbors(
                hub,
                khive_storage::NeighborQuery {
                    direction: khive_storage::Direction::Both,
                    relations: Some(vec![EdgeRelation::Extends]),
                    limit: None,
                    min_weight: None,
                },
            )
            .await
            .expect("both neighbors");
        assert_eq!(
            both.iter().map(|h| h.edge_id).collect::<Vec<_>>(),
            vec![e_out_dead_ent, e_out_concept, e_in_from_concept]
        );

        // neighbors_page with kind filter (live entities + notes) and cursor continuation.
        let page1 = stores
            .neighbors_page(
                hub,
                khive_storage::NeighborQuery {
                    direction: khive_storage::Direction::Out,
                    relations: None,
                    limit: Some(1),
                    min_weight: None,
                },
                None,
                Some(vec!["concept".to_owned(), "observation".to_owned()]),
            )
            .await
            .expect("neighbors_page 1");
        assert_eq!(page1.len(), 1);
        assert_eq!(page1[0].node_id, n_concept);

        let cursor = khive_storage::NeighborCursor {
            weight: page1[0].weight,
            node_id: page1[0].node_id,
            edge_id: page1[0].edge_id,
        };
        let page2 = stores
            .neighbors_page(
                hub,
                khive_storage::NeighborQuery {
                    direction: khive_storage::Direction::Out,
                    relations: None,
                    limit: Some(10),
                    min_weight: None,
                },
                Some(cursor),
                Some(vec!["concept".to_owned(), "observation".to_owned()]),
            )
            .await
            .expect("neighbors_page 2");
        assert_eq!(
            page2.iter().map(|h| h.node_id).collect::<Vec<_>>(),
            vec![n_note]
        );

        // neighbors_both_directions: ignores query.direction; reciprocal equal-weight pair
        // orders Out before In deterministically before LIMIT.
        let directed = stores
            .neighbors_both_directions(
                hub,
                khive_storage::NeighborQuery {
                    direction: khive_storage::Direction::In,
                    relations: Some(vec![EdgeRelation::Extends]),
                    limit: Some(3),
                    min_weight: None,
                },
            )
            .await
            .expect("neighbors_both_directions");
        assert_eq!(directed.len(), 3);
        assert_eq!(
            (directed[0].hit.edge_id, &directed[0].direction),
            (e_out_dead_ent, &khive_storage::Direction::Out)
        );
        assert_eq!(
            (directed[1].hit.edge_id, &directed[1].direction),
            (e_out_concept, &khive_storage::Direction::Out)
        );
        assert_eq!(
            (directed[2].hit.edge_id, &directed[2].direction),
            (e_in_from_concept, &khive_storage::Direction::In)
        );

        // batch_neighbors: per-source limit, preserves duplicate sources in input order.
        let batched = stores
            .batch_neighbors(
                &[hub, isolated, n_concept, hub],
                khive_storage::NeighborQuery {
                    direction: khive_storage::Direction::Out,
                    relations: None,
                    limit: Some(2),
                    min_weight: None,
                },
            )
            .await
            .expect("batch_neighbors");
        let pairs: Vec<(Uuid, Uuid)> = batched.iter().map(|(s, h)| (*s, h.node_id)).collect();
        assert_eq!(
            pairs,
            vec![
                (hub, n_deleted_ent),
                (hub, n_concept),
                (n_concept, hub),
                (hub, n_deleted_ent),
                (hub, n_concept),
            ]
        );
        assert!(stores
            .batch_neighbors(
                &[],
                khive_storage::NeighborQuery {
                    direction: khive_storage::Direction::Both,
                    relations: None,
                    limit: None,
                    min_weight: None,
                }
            )
            .await
            .expect("empty batch_neighbors")
            .is_empty());

        drop(stores);
        drop_schema(&mut writer).await;
    }

    #[tokio::test]
    async fn latest_annotating_note_filters_kind_tag_and_property_before_limit() {
        let Some(url) = live_url() else { return };
        let schema = fresh_schema("graph_ann");
        let mut writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open read-write");

        let target = Uuid::from_u128(1);
        let receipt_a = Uuid::from_u128(2);
        let receipt_b = Uuid::from_u128(3);
        let decoy_newer = Uuid::from_u128(4);
        let wrong_case = Uuid::from_u128(5);
        let wrong_kind = Uuid::from_u128(6);
        let non_array_tag = Uuid::from_u128(7);
        let deleted_note = Uuid::from_u128(8);

        let mk_id = || Uuid::new_v4();
        exec_seed(
            &mut writer,
            &format!(
                r#"INSERT INTO "{schema}".notes
                     (id, namespace, kind, properties, created_at, updated_at, deleted_at)
                   VALUES
                     ('{receipt_a}', 'ns', 'observation',
                      '{{"tags":["web.receipt"],"khive:web_receipt":"v1"}}', 100, 100, NULL),
                     ('{receipt_b}', 'ns', 'observation',
                      '{{"tags":["web.receipt"]}}', 100, 100, NULL),
                     ('{decoy_newer}', 'ns', 'observation',
                      '{{"tags":["web.receipt"],"khive:web_receipt":1}}', 200, 200, NULL),
                     ('{wrong_case}', 'ns', 'observation',
                      '{{"tags":["WEB.RECEIPT"]}}', 300, 300, NULL),
                     ('{wrong_kind}', 'ns', 'question',
                      '{{"tags":["web.receipt"]}}', 400, 400, NULL),
                     ('{non_array_tag}', 'ns', 'observation',
                      '{{"tags":"web.receipt"}}', 500, 500, NULL),
                     ('{deleted_note}', 'ns', 'observation',
                      '{{"tags":["web.receipt"]}}', 600, 600, 650);
                   INSERT INTO "{schema}".graph_edges
                     (namespace, id, source_id, target_id, relation, weight, created_at, updated_at, deleted_at)
                   VALUES
                     ('ns', '{}', '{receipt_a}', '{target}', 'annotates', 1.0, 1, 1, NULL),
                     ('ns', '{}', '{receipt_b}', '{target}', 'annotates', 1.0, 1, 1, NULL),
                     ('ns', '{}', '{decoy_newer}', '{target}', 'annotates', 1.0, 1, 1, NULL),
                     ('ns', '{}', '{wrong_case}', '{target}', 'annotates', 1.0, 1, 1, NULL),
                     ('ns', '{}', '{wrong_kind}', '{target}', 'annotates', 1.0, 1, 1, NULL),
                     ('ns', '{}', '{non_array_tag}', '{target}', 'annotates', 1.0, 1, 1, NULL),
                     ('ns', '{}', '{deleted_note}', '{target}', 'annotates', 1.0, 1, 1, NULL);"#,
                mk_id(),
                mk_id(),
                mk_id(),
                mk_id(),
                mk_id(),
                mk_id(),
                mk_id(),
            ),
        )
        .await;

        let reader = PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
            .await
            .expect("open read-only");
        let stores = PostgresStores::new(reader);

        // Without property filter, decoy_newer (created_at=200) is the newest matching receipt.
        assert_eq!(
            stores
                .latest_annotating_note(target, "observation", "web.receipt")
                .await
                .expect("latest_annotating_note"),
            Some((decoy_newer, 200))
        );

        // With string property filter, decoy_newer has numeric 1 (not string), so receipt_a wins.
        assert_eq!(
            stores
                .latest_annotating_note_with_property(
                    target,
                    "observation",
                    "web.receipt",
                    "khive:web_receipt",
                    "v1",
                )
                .await
                .expect("latest_annotating_note_with_property"),
            Some((receipt_a, 100))
        );

        // Missing target returns None.
        assert_eq!(
            stores
                .latest_annotating_note(Uuid::nil(), "observation", "web.receipt")
                .await
                .expect("missing"),
            None
        );

        drop(stores);
        drop_schema(&mut writer).await;
    }

    #[tokio::test]
    async fn traverse_two_hop_reads_match_sqlite_graph_expectations() {
        let Some(url) = live_url() else { return };
        let schema = fresh_schema("graph_two_hop");
        let mut writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open read-write");

        // Mirrors SQLite's `traverse_both_direction_hub_depth_two_returns_full_node_set`:
        // a hub with mixed outgoing and incoming spokes, each spoke extending to a tail.
        let hub = Uuid::new_v4();
        let mut expected_depth1 = std::collections::HashSet::new();
        let mut expected_depth2 = std::collections::HashSet::new();
        let mut values = Vec::new();

        for i in 0..12usize {
            let spoke = Uuid::new_v4();
            let tail = Uuid::new_v4();
            expected_depth1.insert(spoke);
            expected_depth2.insert(tail);
            if i % 2 == 0 {
                values.push(format!(
                    "('ns', '{}', '{hub}', '{spoke}', 'extends', 1.0, 1, 1, NULL)",
                    Uuid::new_v4()
                ));
            } else {
                values.push(format!(
                    "('ns', '{}', '{spoke}', '{hub}', 'extends', 1.0, 1, 1, NULL)",
                    Uuid::new_v4()
                ));
            }
            values.push(format!(
                "('ns', '{}', '{spoke}', '{tail}', 'variant_of', 1.0, 1, 1, NULL)",
                Uuid::new_v4()
            ));
        }

        // Mirrors SQLite's diamond shortcut fixture (Section B):
        // H -> VI (w=1.0) -> K (w=1.0), plus H -> K (w=0.5) shortcut.
        let h = Uuid::new_v4();
        let vi = Uuid::new_v4();
        let k = Uuid::new_v4();
        let z = Uuid::new_v4();
        let e_h_vi = Uuid::new_v4();
        let e_vi_k = Uuid::new_v4();
        let e_h_k = Uuid::new_v4();
        let e_k_z = Uuid::new_v4();
        values.push(format!(
            "('ns', '{e_h_vi}', '{h}', '{vi}', 'extends', 1.0, 1, 1, NULL)"
        ));
        values.push(format!(
            "('ns', '{e_vi_k}', '{vi}', '{k}', 'extends', 1.0, 1, 1, NULL)"
        ));
        values.push(format!(
            "('ns', '{e_h_k}', '{h}', '{k}', 'part_of', 0.5, 1, 1, NULL)"
        ));
        values.push(format!(
            "('ns', '{e_k_z}', '{k}', '{z}', 'extends', 0.25, 1, 1, NULL)"
        ));

        // Mirrors SQLite's `traverse_limit_keeps_shallowest_breadth_first_nodes`.
        let root_bfs = Uuid::from_u128(200);
        let shallow_a = Uuid::from_u128(201);
        let shallow_b = Uuid::from_u128(202);
        let deep = Uuid::from_u128(199);
        for (src, tgt) in [
            (root_bfs, shallow_a),
            (root_bfs, shallow_b),
            (shallow_a, deep),
        ] {
            values.push(format!(
                "('ns', '{}', '{src}', '{tgt}', 'extends', 1.0, 1, 1, NULL)",
                Uuid::new_v4()
            ));
        }

        exec_seed(
            &mut writer,
            &format!(
                r#"INSERT INTO "{schema}".graph_edges
                     (namespace, id, source_id, target_id, relation, weight,
                      created_at, updated_at, deleted_at)
                   VALUES {};"#,
                values.join(", ")
            ),
        )
        .await;

        let reader = PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
            .await
            .expect("open read-only");
        let stores = PostgresStores::new(reader);

        // Two-hop Direction::Both from hub reaches every spoke at depth 1 and every tail at depth 2.
        let hub_paths = stores
            .traverse(khive_storage::TraversalRequest {
                roots: vec![hub],
                options: khive_storage::TraversalOptions::new(2)
                    .with_direction(khive_storage::Direction::Both),
                include_roots: false,
                include_properties: false,
                execution_budget: Default::default(),
            })
            .await
            .expect("hub two-hop traverse");
        assert_eq!(hub_paths.len(), 1);
        let hub_path = &hub_paths[0];
        assert_eq!(hub_path.root_id, hub);
        let got_depth1: std::collections::HashSet<Uuid> = hub_path
            .nodes
            .iter()
            .filter(|n| n.depth == 1)
            .map(|n| n.node_id)
            .collect();
        let got_depth2: std::collections::HashSet<Uuid> = hub_path
            .nodes
            .iter()
            .filter(|n| n.depth == 2)
            .map(|n| n.node_id)
            .collect();
        assert_eq!(got_depth1, expected_depth1);
        assert_eq!(got_depth2, expected_depth2);
        assert_eq!(
            hub_path.nodes.len(),
            expected_depth1.len() + expected_depth2.len()
        );

        // Diamond shortcut: K is reached at depth 1 via H->K (weight 0.5), Z at depth 2 via K->Z (weight 0.75).
        let diamond_paths = stores
            .traverse(khive_storage::TraversalRequest {
                roots: vec![h],
                options: khive_storage::TraversalOptions::new(2)
                    .with_direction(khive_storage::Direction::Out),
                include_roots: true,
                include_properties: false,
                execution_budget: Default::default(),
            })
            .await
            .expect("diamond two-hop traverse");
        assert_eq!(diamond_paths.len(), 1);
        let dpath = &diamond_paths[0];
        assert_eq!(dpath.nodes.len(), 4);
        let k_node = dpath.nodes.iter().find(|n| n.node_id == k).expect("K");
        assert_eq!(k_node.depth, 1);
        assert_eq!(k_node.via_edge, Some(e_h_k));
        assert!((k_node.weight - 0.5).abs() < 1e-12);
        let z_node = dpath.nodes.iter().find(|n| n.node_id == z).expect("Z");
        assert_eq!(z_node.depth, 2);
        assert_eq!(z_node.via_edge, Some(e_k_z));
        assert!((z_node.weight - 0.75).abs() < 1e-12);
        assert!((dpath.total_weight - 1.0).abs() < 1e-12);

        // Depth-1 quota filled before deeper frontier is retained.
        let bfs_paths = stores
            .traverse(khive_storage::TraversalRequest {
                roots: vec![root_bfs],
                options: khive_storage::TraversalOptions {
                    max_depth: 2,
                    direction: khive_storage::Direction::Out,
                    relations: None,
                    min_weight: None,
                    limit: Some(2),
                },
                include_roots: false,
                include_properties: false,
                execution_budget: Default::default(),
            })
            .await
            .expect("bfs shallowest limit");
        assert_eq!(bfs_paths[0].nodes.len(), 2);
        assert!(bfs_paths[0].nodes.iter().all(|n| n.depth == 1));
        assert!(!bfs_paths[0].nodes.iter().any(|n| n.node_id == deep));

        // Multi-root traversal deduplicates repeated roots and isolates per-root paths.
        let multi = stores
            .traverse(khive_storage::TraversalRequest {
                roots: vec![h, root_bfs, h],
                options: khive_storage::TraversalOptions::new(2)
                    .with_direction(khive_storage::Direction::Out),
                include_roots: false,
                include_properties: false,
                execution_budget: Default::default(),
            })
            .await
            .expect("multi-root traverse");
        assert_eq!(multi.len(), 2);
        assert_eq!((multi[0].root_id, multi[1].root_id), (h, root_bfs));
        assert_eq!(multi[0].nodes.len(), 3);
        assert_eq!(multi[1].nodes.len(), 3);

        drop(stores);
        drop_schema(&mut writer).await;
    }

    #[tokio::test]
    async fn traverse_cycles_filters_budgets_and_write_refusals_match_sqlite_rules() {
        let Some(url) = live_url() else { return };
        let schema = fresh_schema("graph_traverse");
        let mut writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open read-write");

        // Cycle A -> B -> C -> A plus self-loop A -> A and deleted edge A -> D.
        let a = Uuid::from_u128(300);
        let b = Uuid::from_u128(301);
        let c = Uuid::from_u128(302);
        let d = Uuid::from_u128(303);

        // Star for work-budget boundary test: star_root -> 4 children.
        let star_root = Uuid::from_u128(400);
        let star_children: Vec<Uuid> = (401_u128..405).map(Uuid::from_u128).collect();

        // Dense cycle component behind clique_root (K_8).
        let clique_root = Uuid::from_u128(500);
        let clique_nodes: Vec<Uuid> = (501_u128..509).map(Uuid::from_u128).collect();

        let mut values = vec![
            format!(
                "('ns', '{}', '{a}', '{b}', 'extends', 0.8, 1, 1, NULL)",
                Uuid::new_v4()
            ),
            format!(
                "('ns', '{}', '{b}', '{c}', 'part_of', 0.4, 1, 1, NULL)",
                Uuid::new_v4()
            ),
            format!(
                "('ns', '{}', '{c}', '{a}', 'extends', 0.9, 1, 1, NULL)",
                Uuid::new_v4()
            ),
            format!(
                "('ns', '{}', '{a}', '{a}', 'extends', 1.0, 1, 1, NULL)",
                Uuid::new_v4()
            ),
            format!(
                "('ns', '{}', '{a}', '{d}', 'extends', 1.0, 1, 1, 5)",
                Uuid::new_v4()
            ),
        ];
        for child in &star_children {
            values.push(format!(
                "('ns', '{}', '{star_root}', '{child}', 'extends', 1.0, 1, 1, NULL)",
                Uuid::new_v4()
            ));
        }
        for node in &clique_nodes {
            values.push(format!(
                "('ns', '{}', '{clique_root}', '{node}', 'extends', 1.0, 1, 1, NULL)",
                Uuid::new_v4()
            ));
        }
        for src in &clique_nodes {
            for tgt in &clique_nodes {
                if src != tgt {
                    values.push(format!(
                        "('ns', '{}', '{src}', '{tgt}', 'variant_of', 1.0, 1, 1, NULL)",
                        Uuid::new_v4()
                    ));
                }
            }
        }

        exec_seed(
            &mut writer,
            &format!(
                r#"INSERT INTO "{schema}".graph_edges
                     (namespace, id, source_id, target_id, relation, weight,
                      created_at, updated_at, deleted_at)
                   VALUES {};"#,
                values.join(", ")
            ),
        )
        .await;

        let reader = PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
            .await
            .expect("open read-only");
        let stores = PostgresStores::new(reader);

        // Cycle terminates cleanly and skips soft-deleted D and self-loop A.
        let cycle = stores
            .traverse(khive_storage::TraversalRequest {
                roots: vec![a],
                options: khive_storage::TraversalOptions::new(6)
                    .with_direction(khive_storage::Direction::Out),
                include_roots: false,
                include_properties: false,
                execution_budget: Default::default(),
            })
            .await
            .expect("cycle traverse");
        assert_eq!(cycle.len(), 1);
        let cycle_ids: Vec<(Uuid, usize)> = cycle[0]
            .nodes
            .iter()
            .map(|n| (n.node_id, n.depth))
            .collect();
        assert_eq!(cycle_ids, vec![(b, 1), (c, 2)]);

        // Direction::In from A reaches C at depth 1 and B at depth 2.
        let incoming = stores
            .traverse(khive_storage::TraversalRequest {
                roots: vec![a],
                options: khive_storage::TraversalOptions::new(3)
                    .with_direction(khive_storage::Direction::In),
                include_roots: false,
                include_properties: false,
                execution_budget: Default::default(),
            })
            .await
            .expect("in traverse");
        let in_ids: Vec<(Uuid, usize)> = incoming[0]
            .nodes
            .iter()
            .map(|n| (n.node_id, n.depth))
            .collect();
        assert_eq!(in_ids, vec![(c, 1), (b, 2)]);

        // Relation + min_weight filter stops at B (B->C is part_of with weight 0.4).
        let filtered = stores
            .traverse(khive_storage::TraversalRequest {
                roots: vec![a],
                options: khive_storage::TraversalOptions {
                    max_depth: 3,
                    direction: khive_storage::Direction::Out,
                    relations: Some(vec![EdgeRelation::Extends]),
                    min_weight: Some(0.5),
                    limit: None,
                },
                include_roots: false,
                include_properties: false,
                execution_budget: Default::default(),
            })
            .await
            .expect("filtered traverse");
        assert_eq!(filtered[0].nodes.len(), 1);
        assert_eq!(filtered[0].nodes[0].node_id, b);

        // limit = 0 with include_roots = false emits no path.
        let empty_zero = stores
            .traverse(khive_storage::TraversalRequest {
                roots: vec![a],
                options: khive_storage::TraversalOptions {
                    max_depth: 2,
                    direction: khive_storage::Direction::Out,
                    relations: None,
                    min_weight: None,
                    limit: Some(0),
                },
                include_roots: false,
                include_properties: false,
                execution_budget: Default::default(),
            })
            .await
            .expect("zero limit");
        assert!(empty_zero.is_empty());

        // Dense clique behind clique_root with limit = 1 returns one depth-1 node cleanly.
        let clique = stores
            .traverse(khive_storage::TraversalRequest {
                roots: vec![clique_root],
                options: khive_storage::TraversalOptions {
                    max_depth: khive_storage::MAX_TRAVERSAL_DEPTH,
                    direction: khive_storage::Direction::Out,
                    relations: None,
                    min_weight: None,
                    limit: Some(1),
                },
                include_roots: false,
                include_properties: false,
                execution_budget: Default::default(),
            })
            .await
            .expect("clique traverse");
        assert_eq!(clique.len(), 1);
        assert_eq!(clique[0].nodes.len(), 1);
        assert_eq!(clique[0].nodes[0].depth, 1);
        assert!(clique_nodes.contains(&clique[0].nodes[0].node_id));

        // Work budget exact boundary succeeds; exceeding by 1 fails with InvalidInput.
        let at_budget = stores
            .traverse(khive_storage::TraversalRequest {
                roots: vec![star_root],
                options: khive_storage::TraversalOptions {
                    max_depth: 1,
                    direction: khive_storage::Direction::Out,
                    relations: None,
                    min_weight: None,
                    limit: Some(3),
                },
                include_roots: false,
                include_properties: false,
                execution_budget: khive_storage::TraversalExecutionBudget::new(
                    3,
                    std::time::Duration::from_secs(5),
                ),
            })
            .await
            .expect("at budget");
        assert_eq!(at_budget[0].nodes.len(), 3);

        let over_budget = stores
            .traverse(khive_storage::TraversalRequest {
                roots: vec![star_root],
                options: khive_storage::TraversalOptions {
                    max_depth: 1,
                    direction: khive_storage::Direction::Out,
                    relations: None,
                    min_weight: None,
                    limit: Some(4),
                },
                include_roots: false,
                include_properties: false,
                execution_budget: khive_storage::TraversalExecutionBudget::new(
                    3,
                    std::time::Duration::from_secs(5),
                ),
            })
            .await
            .expect_err("over budget");
        match over_budget {
            StorageError::InvalidInput { message, .. } => {
                assert!(message.contains("work budget exceeded after 3 adjacency rows"));
            }
            other => panic!("expected work budget InvalidInput, got {other:?}"),
        }

        // Expired budget returns Timeout before SQL.
        let expired = stores
            .traverse(khive_storage::TraversalRequest {
                roots: vec![a],
                options: khive_storage::TraversalOptions::new(1),
                include_roots: false,
                include_properties: false,
                execution_budget: khive_storage::TraversalExecutionBudget::new(
                    1,
                    std::time::Duration::ZERO,
                ),
            })
            .await;
        assert!(matches!(expired, Err(StorageError::Timeout { .. })));

        // Exceeding MAX_TRAVERSAL_DEPTH returns InvalidInput.
        let too_deep = stores
            .traverse(khive_storage::TraversalRequest {
                roots: vec![a],
                options: khive_storage::TraversalOptions::new(
                    khive_storage::MAX_TRAVERSAL_DEPTH + 1,
                ),
                include_roots: false,
                include_properties: false,
                execution_budget: Default::default(),
            })
            .await;
        assert!(matches!(too_deep, Err(StorageError::InvalidInput { .. })));

        // Write methods remain refused by name.
        for (op, res) in [
            (
                "upsert_edges",
                stores.upsert_edges(Vec::new()).await.map(|_| ()),
            ),
            (
                "delete_edge",
                stores
                    .delete_edge(LinkId(Uuid::new_v4()), khive_storage::DeleteMode::Soft)
                    .await
                    .map(|_| ()),
            ),
            (
                "purge_incident_edges",
                stores.purge_incident_edges(a).await.map(|_| ()),
            ),
        ] {
            match res {
                Err(StorageError::Unsupported { operation, .. }) => assert_eq!(operation, op),
                other => panic!("expected refusal for {op}, got {other:?}"),
            }
        }

        drop(stores);
        drop_schema(&mut writer).await;
    }

    #[tokio::test]
    async fn namespace_scoped_handles_isolate_unqualified_graph_reads() {
        let Some(url) = live_url() else { return };
        let schema = fresh_schema("graph_ns_scope");
        let mut writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open read-write");

        let hub = Uuid::from_u128(1);
        let mid = Uuid::from_u128(2);
        let leaf_a = Uuid::from_u128(3);
        let leaf_b = Uuid::from_u128(4);
        let deep_a = Uuid::from_u128(5);
        let deep_b = Uuid::from_u128(6);
        let cross_leaf = Uuid::from_u128(7);
        let in_a = Uuid::from_u128(8);
        let in_b = Uuid::from_u128(9);
        let deep_in_a = Uuid::from_u128(10);
        let deep_in_b = Uuid::from_u128(11);
        let annotated = Uuid::from_u128(12);
        let note_a = Uuid::from_u128(13);
        let note_b = Uuid::from_u128(14);

        let e_a_overlap = LinkId(Uuid::from_u128(101));
        let e_b_overlap = LinkId(Uuid::from_u128(102));
        let e_a_out = LinkId(Uuid::from_u128(103));
        let e_b_out = LinkId(Uuid::from_u128(104));
        let e_a_in = LinkId(Uuid::from_u128(105));
        let e_b_in = LinkId(Uuid::from_u128(106));
        let e_a_hop2 = LinkId(Uuid::from_u128(107));
        let e_b_hop2 = LinkId(Uuid::from_u128(108));
        let e_a_in2 = LinkId(Uuid::from_u128(109));
        let e_b_in2 = LinkId(Uuid::from_u128(110));
        let e_b_cross = LinkId(Uuid::from_u128(111));
        let e_a_ann = LinkId(Uuid::from_u128(112));
        let e_b_ann = LinkId(Uuid::from_u128(113));

        exec_seed(
            &mut writer,
            &format!(
                r#"INSERT INTO "{schema}".entities (id, namespace, kind, name, created_at, updated_at)
                   VALUES
                     ('{hub}',        'ns-a', 'concept',  'Hub',       1, 1),
                     ('{mid}',        'ns-a', 'concept',  'Mid',       1, 1),
                     ('{leaf_a}',     'ns-a', 'concept',  'LeafA',     1, 1),
                     ('{leaf_b}',     'ns-b', 'document', 'LeafB',     1, 1),
                     ('{deep_a}',     'ns-a', 'concept',  'DeepA',     1, 1),
                     ('{deep_b}',     'ns-b', 'document', 'DeepB',     1, 1),
                     ('{cross_leaf}', 'ns-b', 'document', 'CrossLeaf', 1, 1),
                     ('{in_a}',       'ns-a', 'concept',  'InA',       1, 1),
                     ('{in_b}',       'ns-b', 'document', 'InB',       1, 1),
                     ('{deep_in_a}',  'ns-a', 'concept',  'DeepInA',   1, 1),
                     ('{deep_in_b}',  'ns-b', 'document', 'DeepInB',   1, 1),
                     ('{annotated}',  'ns-a', 'concept',  'Annotated', 1, 1);
                   INSERT INTO "{schema}".notes
                     (id, namespace, kind, properties, created_at, updated_at, deleted_at)
                   VALUES
                     ('{note_a}', 'note-owner', 'observation',
                      '{{"tags":["receipt"],"khive:v":"a"}}', 100, 100, NULL),
                     ('{note_b}', 'note-owner', 'observation',
                      '{{"tags":["receipt"],"khive:v":"b"}}', 200, 200, NULL);
                   INSERT INTO "{schema}".graph_edges
                     (namespace, id, source_id, target_id, relation, weight,
                      created_at, updated_at, deleted_at)
                   VALUES
                     ('ns-a', '{e_a_overlap}', '{hub}',       '{mid}',        'extends',    0.9, 1000, 1000, NULL),
                     ('ns-b', '{e_b_overlap}', '{hub}',       '{mid}',        'extends',    0.8, 1100, 1100, NULL),
                     ('ns-a', '{e_a_out}',     '{hub}',       '{leaf_a}',     'part_of',    0.7, 1200, 1200, NULL),
                     ('ns-b', '{e_b_out}',     '{hub}',       '{leaf_b}',     'supports',   0.6, 1300, 1300, NULL),
                     ('ns-a', '{e_a_in}',      '{in_a}',      '{hub}',        'depends_on', 0.5, 1400, 1400, NULL),
                     ('ns-b', '{e_b_in}',      '{in_b}',      '{hub}',        'depends_on', 0.4, 1500, 1500, NULL),
                     ('ns-a', '{e_a_hop2}',    '{mid}',       '{deep_a}',     'extends',    0.3, 1600, 1600, NULL),
                     ('ns-b', '{e_b_hop2}',    '{mid}',       '{deep_b}',     'supports',   0.2, 1700, 1700, NULL),
                     ('ns-a', '{e_a_in2}',     '{deep_in_a}', '{in_a}',       'part_of',    0.2, 1800, 1800, NULL),
                     ('ns-b', '{e_b_in2}',     '{deep_in_b}', '{in_b}',       'supports',   0.2, 1900, 1900, NULL),
                     ('ns-b', '{e_b_cross}',   '{deep_a}',    '{cross_leaf}', 'extends',    0.1, 2000, 2000, NULL),
                     ('ns-a', '{e_a_ann}',     '{note_a}',    '{annotated}',  'annotates',  1.0, 2100, 2100, NULL),
                     ('ns-b', '{e_b_ann}',     '{note_b}',    '{annotated}',  'annotates',  1.0, 2200, 2200, NULL);"#
            ),
        )
        .await;

        let reader = PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
            .await
            .expect("open read-only");
        let stores = PostgresStores::new(reader);
        let scoped_a = stores.scoped("ns-a");
        let scoped_b = stores.scoped("ns-b");

        assert_eq!(stores.namespace(), None);
        assert_eq!(scoped_a.namespace(), Some("ns-a"));
        assert_eq!(scoped_b.namespace(), Some("ns-b"));
        assert_eq!(scoped_a.scoped("ns-b").namespace(), Some("ns-b"));
        assert_eq!(scoped_a.identity(), stores.identity());
        assert_eq!(scoped_b.identity(), stores.identity());

        let expected_a = vec![e_a_overlap, e_a_out, e_a_in, e_a_hop2, e_a_in2, e_a_ann];
        let expected_b = vec![
            e_b_overlap,
            e_b_out,
            e_b_in,
            e_b_hop2,
            e_b_in2,
            e_b_cross,
            e_b_ann,
        ];
        let mut expected_all = expected_a.clone();
        expected_all.extend(expected_b.iter().copied());
        expected_all.sort_by_key(|id| Uuid::from(*id));

        // query_edges, query_edges_after, query_edges_sequence_after
        let page_req = khive_storage::PageRequest {
            offset: 0,
            limit: 50,
        };
        let all_q = stores
            .query_edges(
                khive_storage::EdgeFilter::default(),
                vec![],
                page_req.clone(),
            )
            .await
            .expect("unscoped query_edges");
        let a_q = scoped_a
            .query_edges(
                khive_storage::EdgeFilter::default(),
                vec![],
                page_req.clone(),
            )
            .await
            .expect("scoped_a query_edges");
        let b_q = scoped_b
            .query_edges(
                khive_storage::EdgeFilter::default(),
                vec![],
                page_req.clone(),
            )
            .await
            .expect("scoped_b query_edges");
        assert_eq!(all_q.items.len(), 13);
        assert!(a_q.items.iter().all(|e| e.namespace == "ns-a"));
        assert!(b_q.items.iter().all(|e| e.namespace == "ns-b"));
        assert_eq!(a_q.items.len(), expected_a.len());
        assert_eq!(b_q.items.len(), expected_b.len());

        let all_seek = stores
            .query_edges_after(khive_storage::EdgeFilter::default(), None, 50)
            .await
            .expect("unscoped query_edges_after");
        let a_seek = scoped_a
            .query_edges_after(khive_storage::EdgeFilter::default(), None, 50)
            .await
            .expect("scoped_a query_edges_after");
        let b_seek = scoped_b
            .query_edges_after(khive_storage::EdgeFilter::default(), None, 50)
            .await
            .expect("scoped_b query_edges_after");
        assert_eq!(
            all_seek.items.iter().map(|e| e.id).collect::<Vec<_>>(),
            expected_all
        );
        assert_eq!(
            a_seek.items.iter().map(|e| e.id).collect::<Vec<_>>(),
            expected_a
        );
        assert_eq!(
            b_seek.items.iter().map(|e| e.id).collect::<Vec<_>>(),
            expected_b
        );

        let all_seq = stores
            .query_edges_sequence_after(khive_storage::EdgeFilter::default(), None, 50)
            .await
            .expect("unscoped query_edges_sequence_after");
        let a_seq = scoped_a
            .query_edges_sequence_after(khive_storage::EdgeFilter::default(), None, 50)
            .await
            .expect("scoped_a query_edges_sequence_after");
        let b_seq = scoped_b
            .query_edges_sequence_after(khive_storage::EdgeFilter::default(), None, 50)
            .await
            .expect("scoped_b query_edges_sequence_after");
        assert_eq!(all_seq.items.len(), 13);
        assert_eq!(
            a_seq.items.iter().map(|e| e.id).collect::<Vec<_>>(),
            expected_a
        );
        assert_eq!(
            b_seq.items.iter().map(|e| e.id).collect::<Vec<_>>(),
            expected_b
        );

        // count_edges, count_edges_by_relation, count_edges_by_endpoint_base
        assert_eq!(
            stores
                .count_edges(khive_storage::EdgeFilter::default())
                .await
                .expect("unscoped count_edges"),
            13
        );
        assert_eq!(
            scoped_a
                .count_edges(khive_storage::EdgeFilter::default())
                .await
                .expect("scoped_a count_edges"),
            6
        );
        assert_eq!(
            scoped_b
                .count_edges(khive_storage::EdgeFilter::default())
                .await
                .expect("scoped_b count_edges"),
            7
        );

        let rel_all: std::collections::HashMap<_, _> = stores
            .count_edges_by_relation()
            .await
            .expect("unscoped count_edges_by_relation")
            .into_iter()
            .collect();
        let rel_a: std::collections::HashMap<_, _> = scoped_a
            .count_edges_by_relation()
            .await
            .expect("scoped_a count_edges_by_relation")
            .into_iter()
            .collect();
        let rel_b: std::collections::HashMap<_, _> = scoped_b
            .count_edges_by_relation()
            .await
            .expect("scoped_b count_edges_by_relation")
            .into_iter()
            .collect();
        assert_eq!(rel_all[&EdgeRelation::Extends], 4);
        assert_eq!(rel_a[&EdgeRelation::Extends], 2);
        assert_eq!(rel_b[&EdgeRelation::Extends], 2);
        assert_eq!(rel_a.get(&EdgeRelation::Supports), None);
        assert_eq!(rel_b[&EdgeRelation::Supports], 3);
        assert_eq!(rel_a[&EdgeRelation::PartOf], 2);
        assert_eq!(rel_b.get(&EdgeRelation::PartOf), None);

        let base_all = stores
            .count_edges_by_endpoint_base()
            .await
            .expect("unscoped count_edges_by_endpoint_base");
        let base_a = scoped_a
            .count_edges_by_endpoint_base()
            .await
            .expect("scoped_a count_edges_by_endpoint_base");
        let base_b = scoped_b
            .count_edges_by_endpoint_base()
            .await
            .expect("scoped_b count_edges_by_endpoint_base");
        assert_eq!((base_all.entity_entity, base_all.note_entity), (11, 2));
        assert_eq!((base_a.entity_entity, base_a.note_entity), (5, 1));
        assert_eq!((base_b.entity_entity, base_b.note_entity), (6, 1));

        // neighbors in Out, In, Both
        let out_query = khive_storage::NeighborQuery {
            direction: khive_storage::Direction::Out,
            relations: None,
            min_weight: None,
            limit: None,
        };
        let in_query = khive_storage::NeighborQuery {
            direction: khive_storage::Direction::In,
            relations: None,
            min_weight: None,
            limit: None,
        };
        let both_query = khive_storage::NeighborQuery {
            direction: khive_storage::Direction::Both,
            relations: None,
            min_weight: None,
            limit: None,
        };

        let edge_ids = |hits: &[khive_storage::NeighborHit]| -> Vec<LinkId> {
            hits.iter().map(|h| LinkId(h.edge_id)).collect()
        };
        assert_eq!(
            edge_ids(
                &stores
                    .neighbors(hub, out_query.clone())
                    .await
                    .expect("unscoped out")
            ),
            vec![e_a_overlap, e_b_overlap, e_a_out, e_b_out]
        );
        assert_eq!(
            edge_ids(
                &scoped_a
                    .neighbors(hub, out_query.clone())
                    .await
                    .expect("scoped_a out")
            ),
            vec![e_a_overlap, e_a_out]
        );
        assert_eq!(
            edge_ids(
                &scoped_b
                    .neighbors(hub, out_query.clone())
                    .await
                    .expect("scoped_b out")
            ),
            vec![e_b_overlap, e_b_out]
        );

        assert_eq!(
            edge_ids(
                &stores
                    .neighbors(hub, in_query.clone())
                    .await
                    .expect("unscoped in")
            ),
            vec![e_a_in, e_b_in]
        );
        assert_eq!(
            edge_ids(
                &scoped_a
                    .neighbors(hub, in_query.clone())
                    .await
                    .expect("scoped_a in")
            ),
            vec![e_a_in]
        );
        assert_eq!(
            edge_ids(
                &scoped_b
                    .neighbors(hub, in_query.clone())
                    .await
                    .expect("scoped_b in")
            ),
            vec![e_b_in]
        );

        assert_eq!(
            edge_ids(
                &stores
                    .neighbors(hub, both_query.clone())
                    .await
                    .expect("unscoped both")
            ),
            vec![e_a_overlap, e_b_overlap, e_a_out, e_b_out, e_a_in, e_b_in]
        );
        assert_eq!(
            edge_ids(
                &scoped_a
                    .neighbors(hub, both_query.clone())
                    .await
                    .expect("scoped_a both")
            ),
            vec![e_a_overlap, e_a_out, e_a_in]
        );
        assert_eq!(
            edge_ids(
                &scoped_b
                    .neighbors(hub, both_query.clone())
                    .await
                    .expect("scoped_b both")
            ),
            vec![e_b_overlap, e_b_out, e_b_in]
        );

        // neighbors_page with neighbor_kinds and neighbors_both_directions
        let kinds = Some(vec!["concept".to_owned(), "document".to_owned()]);
        assert_eq!(
            edge_ids(
                &stores
                    .neighbors_page(hub, out_query.clone(), None, kinds.clone())
                    .await
                    .expect("unscoped neighbors_page")
            ),
            vec![e_a_overlap, e_a_out, e_b_out]
        );
        assert_eq!(
            edge_ids(
                &scoped_a
                    .neighbors_page(hub, out_query.clone(), None, kinds.clone())
                    .await
                    .expect("scoped_a neighbors_page")
            ),
            vec![e_a_overlap, e_a_out]
        );
        assert_eq!(
            edge_ids(
                &scoped_b
                    .neighbors_page(hub, out_query.clone(), None, kinds)
                    .await
                    .expect("scoped_b neighbors_page")
            ),
            vec![e_b_out]
        );

        let dir_edges = |hits: &[khive_storage::DirectedNeighborHit]| -> Vec<(LinkId, khive_storage::Direction)> {
            hits.iter()
                .map(|h| (LinkId(h.hit.edge_id), h.direction.clone()))
                .collect()
        };
        assert_eq!(
            dir_edges(
                &stores
                    .neighbors_both_directions(hub, out_query.clone())
                    .await
                    .expect("unscoped both_directions")
            ),
            vec![
                (e_a_overlap, khive_storage::Direction::Out),
                (e_b_overlap, khive_storage::Direction::Out),
                (e_a_out, khive_storage::Direction::Out),
                (e_b_out, khive_storage::Direction::Out),
                (e_a_in, khive_storage::Direction::In),
                (e_b_in, khive_storage::Direction::In),
            ]
        );
        assert_eq!(
            dir_edges(
                &scoped_a
                    .neighbors_both_directions(hub, out_query.clone())
                    .await
                    .expect("scoped_a both_directions")
            ),
            vec![
                (e_a_overlap, khive_storage::Direction::Out),
                (e_a_out, khive_storage::Direction::Out),
                (e_a_in, khive_storage::Direction::In),
            ]
        );
        assert_eq!(
            dir_edges(
                &scoped_b
                    .neighbors_both_directions(hub, out_query.clone())
                    .await
                    .expect("scoped_b both_directions")
            ),
            vec![
                (e_b_overlap, khive_storage::Direction::Out),
                (e_b_out, khive_storage::Direction::Out),
                (e_b_in, khive_storage::Direction::In),
            ]
        );

        // batch_neighbors in Out, In, Both (and with per-source limit)
        let batch_pairs = |rows: &[(Uuid, khive_storage::NeighborHit)]| -> Vec<(Uuid, LinkId)> {
            rows.iter().map(|(s, h)| (*s, LinkId(h.edge_id))).collect()
        };
        assert_eq!(
            batch_pairs(
                &stores
                    .batch_neighbors(&[hub, mid], out_query.clone())
                    .await
                    .expect("unscoped batch out")
            ),
            vec![
                (hub, e_a_overlap),
                (hub, e_b_overlap),
                (hub, e_a_out),
                (hub, e_b_out),
                (mid, e_a_hop2),
                (mid, e_b_hop2),
            ]
        );
        assert_eq!(
            batch_pairs(
                &scoped_a
                    .batch_neighbors(&[hub, mid], out_query.clone())
                    .await
                    .expect("scoped_a batch out")
            ),
            vec![(hub, e_a_overlap), (hub, e_a_out), (mid, e_a_hop2)]
        );
        assert_eq!(
            batch_pairs(
                &scoped_b
                    .batch_neighbors(&[hub, mid], out_query.clone())
                    .await
                    .expect("scoped_b batch out")
            ),
            vec![(hub, e_b_overlap), (hub, e_b_out), (mid, e_b_hop2)]
        );
        assert_eq!(
            batch_pairs(
                &scoped_a
                    .batch_neighbors(&[hub, mid], in_query.clone())
                    .await
                    .expect("scoped_a batch in")
            ),
            vec![(hub, e_a_in), (mid, e_a_overlap)]
        );
        assert_eq!(
            batch_pairs(
                &scoped_b
                    .batch_neighbors(&[hub, mid], in_query.clone())
                    .await
                    .expect("scoped_b batch in")
            ),
            vec![(hub, e_b_in), (mid, e_b_overlap)]
        );
        let limited_both = khive_storage::NeighborQuery {
            direction: khive_storage::Direction::Both,
            relations: None,
            min_weight: None,
            limit: Some(2),
        };
        assert_eq!(
            batch_pairs(
                &scoped_a
                    .batch_neighbors(&[hub, mid], limited_both.clone())
                    .await
                    .expect("scoped_a batch limited both")
            ),
            vec![
                (hub, e_a_overlap),
                (hub, e_a_out),
                (mid, e_a_overlap),
                (mid, e_a_hop2),
            ]
        );
        assert_eq!(
            batch_pairs(
                &scoped_b
                    .batch_neighbors(&[hub, mid], limited_both)
                    .await
                    .expect("scoped_b batch limited both")
            ),
            vec![
                (hub, e_b_overlap),
                (hub, e_b_out),
                (mid, e_b_overlap),
                (mid, e_b_hop2),
            ]
        );

        // traverse in Out, In, Both
        let traverse_nodes =
            |paths: &[khive_storage::GraphPath]| -> std::collections::HashMap<Uuid, usize> {
                paths
                    .iter()
                    .flat_map(|p| p.nodes.iter())
                    .map(|n| (n.node_id, n.depth))
                    .collect()
            };
        let req = |direction: khive_storage::Direction, max_depth: usize| {
            khive_storage::TraversalRequest {
                roots: vec![hub],
                options: khive_storage::TraversalOptions {
                    max_depth,
                    direction,
                    relations: None,
                    min_weight: None,
                    limit: None,
                },
                include_roots: false,
                include_properties: false,
                execution_budget: Default::default(),
            }
        };

        let all_t_out = traverse_nodes(
            &stores
                .traverse(req(khive_storage::Direction::Out, 3))
                .await
                .expect("unscoped traverse out"),
        );
        let a_t_out = traverse_nodes(
            &scoped_a
                .traverse(req(khive_storage::Direction::Out, 3))
                .await
                .expect("scoped_a traverse out"),
        );
        let b_t_out = traverse_nodes(
            &scoped_b
                .traverse(req(khive_storage::Direction::Out, 3))
                .await
                .expect("scoped_b traverse out"),
        );
        assert_eq!(
            all_t_out,
            std::collections::HashMap::from([
                (mid, 1),
                (leaf_a, 1),
                (leaf_b, 1),
                (deep_a, 2),
                (deep_b, 2),
                (cross_leaf, 3),
            ])
        );
        assert_eq!(
            a_t_out,
            std::collections::HashMap::from([(mid, 1), (leaf_a, 1), (deep_a, 2)])
        );
        assert_eq!(
            b_t_out,
            std::collections::HashMap::from([(mid, 1), (leaf_b, 1), (deep_b, 2)])
        );

        let all_t_in = traverse_nodes(
            &stores
                .traverse(req(khive_storage::Direction::In, 2))
                .await
                .expect("unscoped traverse in"),
        );
        let a_t_in = traverse_nodes(
            &scoped_a
                .traverse(req(khive_storage::Direction::In, 2))
                .await
                .expect("scoped_a traverse in"),
        );
        let b_t_in = traverse_nodes(
            &scoped_b
                .traverse(req(khive_storage::Direction::In, 2))
                .await
                .expect("scoped_b traverse in"),
        );
        assert_eq!(
            all_t_in,
            std::collections::HashMap::from(
                [(in_a, 1), (in_b, 1), (deep_in_a, 2), (deep_in_b, 2),]
            )
        );
        assert_eq!(
            a_t_in,
            std::collections::HashMap::from([(in_a, 1), (deep_in_a, 2)])
        );
        assert_eq!(
            b_t_in,
            std::collections::HashMap::from([(in_b, 1), (deep_in_b, 2)])
        );

        let all_t_both = traverse_nodes(
            &stores
                .traverse(req(khive_storage::Direction::Both, 1))
                .await
                .expect("unscoped traverse both"),
        );
        let a_t_both = traverse_nodes(
            &scoped_a
                .traverse(req(khive_storage::Direction::Both, 1))
                .await
                .expect("scoped_a traverse both"),
        );
        let b_t_both = traverse_nodes(
            &scoped_b
                .traverse(req(khive_storage::Direction::Both, 1))
                .await
                .expect("scoped_b traverse both"),
        );
        assert_eq!(
            all_t_both,
            std::collections::HashMap::from([
                (mid, 1),
                (leaf_a, 1),
                (leaf_b, 1),
                (in_a, 1),
                (in_b, 1),
            ])
        );
        assert_eq!(
            a_t_both,
            std::collections::HashMap::from([(mid, 1), (leaf_a, 1), (in_a, 1)])
        );
        assert_eq!(
            b_t_both,
            std::collections::HashMap::from([(mid, 1), (leaf_b, 1), (in_b, 1)])
        );

        // latest_annotating_note and latest_annotating_note_with_property
        assert_eq!(
            stores
                .latest_annotating_note(annotated, "observation", "receipt")
                .await
                .expect("unscoped latest_annotating_note"),
            Some((note_b, 200))
        );
        assert_eq!(
            scoped_a
                .latest_annotating_note(annotated, "observation", "receipt")
                .await
                .expect("scoped_a latest_annotating_note"),
            Some((note_a, 100))
        );
        assert_eq!(
            scoped_b
                .latest_annotating_note(annotated, "observation", "receipt")
                .await
                .expect("scoped_b latest_annotating_note"),
            Some((note_b, 200))
        );
        assert_eq!(
            scoped_a
                .latest_annotating_note_with_property(
                    annotated,
                    "observation",
                    "receipt",
                    "khive:v",
                    "a"
                )
                .await
                .expect("scoped_a property a"),
            Some((note_a, 100))
        );
        assert_eq!(
            scoped_a
                .latest_annotating_note_with_property(
                    annotated,
                    "observation",
                    "receipt",
                    "khive:v",
                    "b"
                )
                .await
                .expect("scoped_a property b"),
            None
        );
        assert_eq!(
            scoped_b
                .latest_annotating_note_with_property(
                    annotated,
                    "observation",
                    "receipt",
                    "khive:v",
                    "b"
                )
                .await
                .expect("scoped_b property b"),
            Some((note_b, 200))
        );

        // Explicit-namespace methods and by-ID reads ignore the ambient scope.
        assert_eq!(
            scoped_a
                .count_edges_in_namespaces(
                    &["ns-b".to_owned()],
                    khive_storage::EdgeFilter::default()
                )
                .await
                .expect("explicit namespaces ignore ambient scope"),
            7
        );
        assert_eq!(
            scoped_a
                .query_edges_in_namespaces(
                    &["ns-b".to_owned()],
                    khive_storage::EdgeFilter::default(),
                    vec![],
                    page_req,
                )
                .await
                .expect("explicit query ignores ambient scope")
                .items
                .len(),
            7
        );
        assert_eq!(
            scoped_a
                .get_edge_by_natural_key_including_deleted("ns-b", hub, mid, EdgeRelation::Extends)
                .await
                .expect("explicit natural key")
                .expect("ns-b edge")
                .id,
            e_b_overlap
        );
        assert_eq!(
            scoped_a
                .get_edge(e_b_overlap)
                .await
                .expect("by-id across namespace")
                .expect("ns-b edge by id")
                .id,
            e_b_overlap
        );

        drop(scoped_a);
        drop(scoped_b);
        drop(stores);
        drop_schema(&mut writer).await;
    }

    /// Mirrors SQLite's `run_bounded_traversal` (`crates/khive-db/src/stores/graph/traversal.rs`):
    /// work budget is charged per processed adjacency row and the walk stops once the
    /// result limit is reached without charging unprocessed rows.
    #[tokio::test]
    async fn traverse_consumes_work_budget_per_processed_row() {
        let Some(url) = live_url() else { return };
        let schema = fresh_schema("graph_budget_limit");
        let mut writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
            .await
            .expect("open read-write");

        let root = Uuid::from_u128(600);
        let children: Vec<Uuid> = (601_u128..605).map(Uuid::from_u128).collect();

        let values: Vec<String> = children
            .iter()
            .map(|child| {
                format!(
                    "('ns', '{}', '{root}', '{child}', 'extends', 1.0, 1, 1, NULL)",
                    Uuid::new_v4()
                )
            })
            .collect();
        exec_seed(
            &mut writer,
            &format!(
                r#"INSERT INTO "{schema}".graph_edges
                     (namespace, id, source_id, target_id, relation, weight,
                      created_at, updated_at, deleted_at)
                   VALUES {};"#,
                values.join(", ")
            ),
        )
        .await;

        let reader = PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
            .await
            .expect("open read-only");
        let stores = PostgresStores::new(reader);

        // Four outgoing edges, limit 1, budget 3: stopping after 1 processed row stays within budget.
        let usage_limited = khive_storage::usage::UsageContext::new();
        let limited = khive_storage::usage::scope(usage_limited.clone(), async {
            stores
                .traverse(khive_storage::TraversalRequest {
                    roots: vec![root],
                    options: khive_storage::TraversalOptions {
                        max_depth: 1,
                        direction: khive_storage::Direction::Out,
                        relations: None,
                        min_weight: None,
                        limit: Some(1),
                    },
                    include_roots: false,
                    include_properties: false,
                    execution_budget: khive_storage::TraversalExecutionBudget::new(
                        3,
                        std::time::Duration::from_secs(5),
                    ),
                })
                .await
        })
        .await
        .expect("limit 1 with budget 3 succeeds after processing one adjacency row");
        assert_eq!(limited.len(), 1);
        assert_eq!(limited[0].root_id, root);
        assert_eq!(limited[0].nodes.len(), 1);
        assert_eq!(limited[0].nodes[0].depth, 1);
        assert!(children.contains(&limited[0].nodes[0].node_id));
        assert_eq!(usage_limited.snapshot()["graph_hops"], 1);

        // Same four outgoing edges with no limit below four and budget 3: the fourth row overruns.
        let usage_unlimited = khive_storage::usage::UsageContext::new();
        let overrun = khive_storage::usage::scope(usage_unlimited.clone(), async {
            stores
                .traverse(khive_storage::TraversalRequest {
                    roots: vec![root],
                    options: khive_storage::TraversalOptions {
                        max_depth: 1,
                        direction: khive_storage::Direction::Out,
                        relations: None,
                        min_weight: None,
                        limit: None,
                    },
                    include_roots: false,
                    include_properties: false,
                    execution_budget: khive_storage::TraversalExecutionBudget::new(
                        3,
                        std::time::Duration::from_secs(5),
                    ),
                })
                .await
        })
        .await
        .expect_err("processing a fourth adjacency row must exceed a work budget of 3");
        match overrun {
            StorageError::InvalidInput { message, .. } => {
                assert!(
                    message.contains("work budget exceeded after 3 adjacency rows"),
                    "unexpected message: {message}"
                );
            }
            other => panic!("expected work budget InvalidInput, got {other:?}"),
        }
        assert_eq!(usage_unlimited.snapshot()["graph_hops"], 4);

        drop(stores);
        drop_schema(&mut writer).await;
    }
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
