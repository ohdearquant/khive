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
