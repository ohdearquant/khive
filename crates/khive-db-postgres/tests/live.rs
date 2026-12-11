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
