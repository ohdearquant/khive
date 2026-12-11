mod ranking;

use chrono::{TimeZone, Utc};
use khive_db_postgres::{OpenMode, PostgresStore, PostgresStores};
use khive_storage::types::DEFAULT_SHORT_TERM_SCAN_ROWS;
use khive_storage::{
    BatchWriteErrorClass, IndexRebuildScope, StorageError, SubstrateKind, TextDocument, TextFilter,
    TextGatherMode, TextQueryMode, TextSearch, TextSearchOptions, TextSearchRequest,
    TextTermStatsRequest,
};
use uuid::Uuid;

use super::{count, drop_schema, fresh_schema, live_url};

fn make_doc(subject_id: Uuid, namespace: &str, title: Option<&str>, body: &str) -> TextDocument {
    TextDocument {
        subject_id,
        kind: SubstrateKind::Note,
        record_kind: Some("observation".to_owned()),
        namespace: namespace.to_owned(),
        title: title.map(ToOwned::to_owned),
        body: body.to_owned(),
        tags: vec!["tag-a".to_owned()],
        metadata: None,
        updated_at: Utc.timestamp_micros(1_700_000_000_123_456).unwrap(),
    }
}

fn ns_filter(namespace: &str) -> TextFilter {
    TextFilter {
        namespaces: vec![namespace.to_owned()],
        ..TextFilter::default()
    }
}

#[tokio::test]
async fn migration_creates_text_documents_and_trigram_indexes_for_fuzzy_name_match() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("text_mig");
    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open read-write");

    let text_table = count(
        &mut store,
        &format!(
            "SELECT count(*) FROM information_schema.tables \
             WHERE table_schema = '{schema}' AND table_name = 'text_documents'"
        ),
    )
    .await;
    assert_eq!(text_table, 1, "text_documents table must exist");

    let expected_indexes = [
        "idx_text_documents_search_tsv",
        "idx_entities_name_trgm",
        "idx_entities_name_lower_trgm",
        "idx_entity_aliases_alias_trgm",
        "idx_notes_name_trgm",
        "idx_text_documents_title_trgm",
        "idx_text_documents_body_trgm",
    ];
    let index_list = expected_indexes
        .iter()
        .map(|name| format!("'{name}'"))
        .collect::<Vec<_>>()
        .join(", ");
    let index_count = count(
        &mut store,
        &format!(
            "SELECT count(*) FROM pg_indexes \
             WHERE schemaname = '{schema}' AND indexname IN ({index_list})"
        ),
    )
    .await;
    assert_eq!(
        index_count,
        expected_indexes.len() as i64,
        "every tsvector and pg_trgm GIN index must exist"
    );

    // Seed entities, aliases, and notes and verify pg_trgm fuzzy name matching.
    let s = format!("\"{schema}\"");
    {
        let tx = store.write_transaction("test_trgm_seed").await.unwrap();
        tx.batch_execute(&format!(
            "INSERT INTO {s}.entities (id, namespace, kind, name, created_at, updated_at) VALUES
                ('e1', 'ns', 'concept', 'Low-Rank Adaptation', 1, 1),
                ('e2', 'ns', 'concept', 'Quantization', 1, 1),
                ('e3', 'ns', 'concept', 'Vector Retrieval', 1, 1);
             INSERT INTO {s}.entity_aliases (namespace, entity_id, alias, origin, created_at) VALUES
                ('ns', 'e1', 'LoRA', 'caller', 1),
                ('ns', 'e2', 'QLoRA', 'caller', 1);
             INSERT INTO {s}.notes (id, namespace, kind, name, content, created_at, updated_at) VALUES
                ('n1', 'ns', 'decision', 'Deployment Checklist', 'check pooler settings', 1, 1);"
        ))
        .await
        .expect("seed trgm rows");
        tx.commit().await.expect("commit trgm seed");
    }

    // Look up the schema where pg_trgm lives so fuzzy queries work regardless of search_path.
    let trgm_schema: String = {
        let tx = store.read_transaction().await.unwrap();
        let rows = tx
            .query_typed(
                "SELECT n.nspname FROM pg_catalog.pg_extension e \
                 JOIN pg_catalog.pg_namespace n ON n.oid = e.extnamespace \
                 WHERE e.extname = 'pg_trgm'",
                &[],
            )
            .await
            .expect("lookup pg_trgm schema");
        let name: String = rows[0].get(0);
        tx.commit().await.unwrap();
        name
    };

    {
        let tx = store.read_transaction().await.unwrap();
        let rows = tx
            .query_typed(
                &format!(
                    "SELECT id FROM {s}.entities \
                     WHERE {trgm_schema}.similarity(name, 'Low-Rnk Adaptaton') > 0.3 \
                     ORDER BY {trgm_schema}.similarity(name, 'Low-Rnk Adaptaton') DESC"
                ),
                &[],
            )
            .await
            .expect("fuzzy entity name query");
        assert_eq!(rows.len(), 1);
        let id: String = rows[0].get(0);
        assert_eq!(id, "e1");

        let alias_rows = tx
            .query_typed(
                &format!(
                    "SELECT entity_id FROM {s}.entity_aliases \
                     ORDER BY {trgm_schema}.similarity(alias, 'QLoR') DESC LIMIT 1"
                ),
                &[],
            )
            .await
            .expect("fuzzy alias query");
        let alias_id: String = alias_rows[0].get(0);
        assert_eq!(alias_id, "e2");

        let note_rows = tx
            .query_typed(
                &format!(
                    "SELECT id FROM {s}.notes \
                     WHERE name IS NOT NULL \
                       AND {trgm_schema}.similarity(name, 'Deploymnt Checklst') > 0.3"
                ),
                &[],
            )
            .await
            .expect("fuzzy note name query");
        assert_eq!(note_rows.len(), 1);
        let note_id: String = note_rows[0].get(0);
        assert_eq!(note_id, "n1");
        tx.commit().await.unwrap();
    }

    drop_schema(&mut store).await;
}

#[tokio::test]
async fn upsert_get_update_and_delete_document_roundtrip_and_nfc_fold() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("text_crud");
    let writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open");
    let stores = PostgresStores::new(writer);

    let id = Uuid::new_v4();
    let ts = Utc.timestamp_micros(1_712_345_678_901_234).unwrap();
    let doc = TextDocument {
        subject_id: id,
        kind: SubstrateKind::Entity,
        record_kind: Some("concept".to_owned()),
        namespace: "ns_a".to_owned(),
        title: Some("cafe\u{301} guide".to_owned()),
        body: "\u{F963}\u{4EAC}\u{57CE} systems notes".to_owned(),
        tags: vec!["alpha".to_owned(), "beta".to_owned()],
        metadata: Some(serde_json::json!({"source": "seed", "v": 2})),
        updated_at: ts,
    };
    stores.upsert_document(doc).await.expect("upsert");

    let fetched = stores
        .get_document("ns_a", id)
        .await
        .expect("get")
        .expect("document present");
    assert_eq!(fetched.subject_id, id);
    assert_eq!(fetched.kind, SubstrateKind::Entity);
    assert_eq!(fetched.record_kind.as_deref(), Some("concept"));
    assert_eq!(fetched.namespace, "ns_a");
    assert_eq!(
        fetched.title.as_deref(),
        Some("caf\u{E9} guide"),
        "title is folded to NFC on write"
    );
    assert_eq!(
        fetched.body, "\u{5317}\u{4EAC}\u{57CE} systems notes",
        "body is folded to NFC on write"
    );
    assert_eq!(fetched.tags, vec!["alpha", "beta"]);
    assert_eq!(
        fetched.metadata,
        Some(serde_json::json!({"source": "seed", "v": 2}))
    );
    assert_eq!(fetched.updated_at, ts);

    // Wrong namespace does not see or delete the document.
    assert!(stores.get_document("ns_b", id).await.unwrap().is_none());
    assert!(!stores.delete_document("ns_b", id).await.unwrap());

    // Overwrite via upsert: empty title maps back to None, metadata None roundtrips.
    let updated = TextDocument {
        subject_id: id,
        kind: SubstrateKind::Note,
        record_kind: None,
        namespace: "ns_a".to_owned(),
        title: Some(String::new()),
        body: "updated body text".to_owned(),
        tags: Vec::new(),
        metadata: None,
        updated_at: Utc.timestamp_micros(1_712_345_679_000_000).unwrap(),
    };
    stores.upsert_document(updated).await.expect("overwrite");
    let reread = stores.get_document("ns_a", id).await.unwrap().unwrap();
    assert_eq!(reread.kind, SubstrateKind::Note);
    assert_eq!(reread.record_kind, None);
    assert_eq!(reread.title, None);
    assert_eq!(reread.body, "updated body text");
    assert!(reread.tags.is_empty());
    assert_eq!(reread.metadata, None);

    // Delete returns true once, then false.
    assert!(stores.delete_document("ns_a", id).await.unwrap());
    assert!(!stores.delete_document("ns_a", id).await.unwrap());
    assert!(stores.get_document("ns_a", id).await.unwrap().is_none());

    drop(stores);
    let mut cleanup = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .unwrap();
    drop_schema(&mut cleanup).await;
}

#[tokio::test]
async fn upsert_documents_batch_handles_empty_updates_and_partial_failure() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("text_batch");
    let writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open");
    let stores = PostgresStores::new(writer);

    let empty = stores.upsert_documents(Vec::new()).await.expect("empty");
    assert_eq!((empty.attempted, empty.affected, empty.failed), (0, 0, 0));

    let good_id = Uuid::new_v4();
    let bad_id = Uuid::new_v4();
    let summary = stores
        .upsert_documents(vec![
            make_doc(good_id, "ns", Some("Valid Doc"), "stored cleanly"),
            make_doc(bad_id, "ns", Some("Bad\0Doc"), "embedded nul byte"),
        ])
        .await
        .expect("batch with savepoint isolation");
    assert_eq!(summary.attempted, 2);
    assert_eq!(summary.affected, 1);
    assert_eq!(summary.failed, 1);
    assert!(!summary.first_error.is_empty());
    assert_eq!(summary.errors.len(), 1);
    assert_eq!(summary.errors[0].index, 1);
    assert_eq!(
        summary.errors[0].item_id.as_deref(),
        Some(bad_id.to_string()).as_deref()
    );
    assert_eq!(summary.errors[0].class, BatchWriteErrorClass::InvalidInput);

    // The valid row survived the bad row's savepoint rollback.
    assert!(stores.get_document("ns", good_id).await.unwrap().is_some());
    assert!(stores.get_document("ns", bad_id).await.unwrap().is_none());

    drop(stores);
    let mut cleanup = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .unwrap();
    drop_schema(&mut cleanup).await;
}

#[tokio::test]
async fn search_modes_filters_snippets_punctuation_and_nfc_queries() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("text_search");
    let writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open");
    let stores = PostgresStores::new(writer);

    let fox_phrase = Uuid::new_v4();
    let fox_split = Uuid::new_v4();
    let gbs_slash = Uuid::new_v4();
    let gbs_merged = Uuid::new_v4();
    let kpm_doc = Uuid::new_v4();
    let nfc_doc = Uuid::new_v4();
    let other_ns_doc = Uuid::new_v4();

    let mut entity_doc = make_doc(
        kpm_doc,
        "ns",
        Some("khive-pack-memory"),
        "Tracks $prev.id across memory recall and NEAR(alpha-beta,5) expressions.",
    );
    entity_doc.kind = SubstrateKind::Entity;
    entity_doc.record_kind = Some("crate".to_owned());

    let docs = vec![
        make_doc(
            fox_phrase,
            "ns",
            Some("Animals"),
            "The quick brown fox jumps over the lazy dog.",
        ),
        make_doc(
            fox_split,
            "ns",
            Some("Colors"),
            "The brown paint was quick to dry, unlike the fox.",
        ),
        make_doc(
            gbs_slash,
            "ns",
            Some("Link Speed"),
            "The interconnect sustained 900 GB/s transfer rates.",
        ),
        make_doc(
            gbs_merged,
            "ns",
            Some("Merged Spelling"),
            "The interconnect sustained 900 GBs transfer rates.",
        ),
        entity_doc,
        make_doc(
            nfc_doc,
            "ns",
            Some("caf\u{E9} opening hours"),
            "\u{5317}\u{4EAC}\u{57CE} espresso menu",
        ),
        make_doc(
            other_ns_doc,
            "other_ns",
            Some("Animals"),
            "The quick brown fox lives in another namespace.",
        ),
    ];
    let summary = stores.upsert_documents(docs).await.unwrap();
    assert_eq!((summary.affected, summary.failed), (7, 0));

    // Phrase vs Plain mode.
    let phrase_hits = stores
        .search(TextSearchRequest {
            query: "quick brown fox".to_owned(),
            mode: TextQueryMode::Phrase,
            filter: Some(ns_filter("ns")),
            top_k: 10,
            snippet_chars: 24,
        })
        .await
        .unwrap();
    assert_eq!(phrase_hits.len(), 1);
    assert_eq!(phrase_hits[0].subject_id, fox_phrase);
    assert_eq!(phrase_hits[0].rank, 1);
    assert!(phrase_hits[0].score.to_f64() > 0.99);
    assert!(phrase_hits[0].snippet.is_some());

    let plain_hits = stores
        .search(TextSearchRequest {
            query: "quick brown fox".to_owned(),
            mode: TextQueryMode::Plain,
            filter: Some(ns_filter("ns")),
            top_k: 10,
            snippet_chars: 0,
        })
        .await
        .unwrap();
    assert_eq!(plain_hits.len(), 2);
    assert!(plain_hits.iter().all(|h| h.snippet.is_none()));
    assert!(plain_hits.iter().all(|h| h.subject_id != other_ns_doc));

    // snippet_chars=0 matches snippet_chars>0 in IDs, ranks, and scores.
    let plain_with_snippets = stores
        .search(TextSearchRequest {
            query: "quick brown fox".to_owned(),
            mode: TextQueryMode::Plain,
            filter: Some(ns_filter("ns")),
            top_k: 10,
            snippet_chars: 24,
        })
        .await
        .unwrap();
    assert_eq!(plain_hits.len(), plain_with_snippets.len());
    for (a, b) in plain_hits.iter().zip(plain_with_snippets.iter()) {
        assert_eq!(a.subject_id, b.subject_id);
        assert_eq!(a.rank, b.rank);
        assert_eq!(a.score, b.score);
        assert!(b.snippet.is_some());
    }

    // AnyTerm OR-joins independent tokens.
    let any_hits = stores
        .search(TextSearchRequest {
            query: "fox espresso".to_owned(),
            mode: TextQueryMode::AnyTerm,
            filter: Some(ns_filter("ns")),
            top_k: 10,
            snippet_chars: 0,
        })
        .await
        .unwrap();
    let any_ids: std::collections::HashSet<Uuid> = any_hits.iter().map(|h| h.subject_id).collect();
    assert_eq!(
        any_ids,
        std::collections::HashSet::from([fox_phrase, fox_split, nfc_doc])
    );

    // Punctuated slash query discriminates GB/s from GBs.
    let slash_hits = stores
        .search(TextSearchRequest {
            query: "GB/s".to_owned(),
            mode: TextQueryMode::Plain,
            filter: Some(ns_filter("ns")),
            top_k: 10,
            snippet_chars: 0,
        })
        .await
        .unwrap();
    assert_eq!(slash_hits.len(), 1);
    assert_eq!(slash_hits[0].subject_id, gbs_slash);
    assert_ne!(slash_hits[0].subject_id, gbs_merged);

    // Punctuated identifiers, $, and FTS operator characters do not error.
    for query in ["khive-pack-memory", "$prev.id", "NEAR(alpha-beta,5)"] {
        let hits = stores
            .search(TextSearchRequest {
                query: query.to_owned(),
                mode: TextQueryMode::Plain,
                filter: Some(ns_filter("ns")),
                top_k: 10,
                snippet_chars: 0,
            })
            .await
            .unwrap();
        assert_eq!(hits.len(), 1, "expected kpm_doc for {query:?}");
        assert_eq!(hits[0].subject_id, kpm_doc);
    }

    // Empty, punctuation-only, stop-word-only, and NUL queries return empty without error.
    for empty_query in ["", "   ", "***", "the and of", "\0"] {
        let hits = stores
            .search(TextSearchRequest {
                query: empty_query.to_owned(),
                mode: TextQueryMode::Plain,
                filter: Some(ns_filter("ns")),
                top_k: 10,
                snippet_chars: 0,
            })
            .await
            .unwrap();
        assert!(hits.is_empty(), "expected no hits for {empty_query:?}");
    }

    // NFC-folded decomposed and compatibility queries match stored documents.
    for nfc_query in ["cafe\u{301}", "\u{F963}\u{4EAC}\u{57CE}"] {
        let hits = stores
            .search(TextSearchRequest {
                query: nfc_query.to_owned(),
                mode: TextQueryMode::Plain,
                filter: Some(ns_filter("ns")),
                top_k: 10,
                snippet_chars: 0,
            })
            .await
            .unwrap();
        assert_eq!(hits.len(), 1, "expected nfc_doc for {nfc_query:?}");
        assert_eq!(hits[0].subject_id, nfc_doc);
    }

    // Filter by kind, record_kind, and ids.
    let filtered = stores
        .search(TextSearchRequest {
            query: "memory".to_owned(),
            mode: TextQueryMode::Plain,
            filter: Some(TextFilter {
                ids: vec![kpm_doc, fox_phrase],
                kinds: vec![SubstrateKind::Entity],
                record_kinds: vec!["crate".to_owned()],
                namespaces: vec!["ns".to_owned()],
            }),
            top_k: 10,
            snippet_chars: 0,
        })
        .await
        .unwrap();
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].subject_id, kpm_doc);

    drop(stores);
    let mut cleanup = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .unwrap();
    drop_schema(&mut cleanup).await;
}

#[tokio::test]
async fn search_with_options_and_search_report_serve_all_gather_modes() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("text_opts");
    let writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open");
    let stores = PostgresStores::new(writer);

    let docs: Vec<TextDocument> = (0..8u32)
        .map(|i| {
            let extra = " KV cache ".repeat((i as usize % 3) + 1);
            make_doc(
                Uuid::new_v4(),
                "ns",
                Some(&format!("Entry {i}")),
                &format!("Rust KV systems guide {extra} document {i}"),
            )
        })
        .collect();
    stores.upsert_documents(docs).await.unwrap();

    let request = TextSearchRequest {
        query: "KV".to_owned(),
        mode: TextQueryMode::Plain,
        filter: Some(ns_filter("ns")),
        top_k: 4,
        snippet_chars: 16,
    };

    // Ranked matches default search.
    let ranked = stores.search(request.clone()).await.unwrap();
    let via_opts = stores
        .search_with_options(request.clone(), TextSearchOptions::default())
        .await
        .unwrap();
    assert_eq!(ranked.len(), 4);
    assert_eq!(
        ranked.iter().map(|h| h.subject_id).collect::<Vec<_>>(),
        via_opts.iter().map(|h| h.subject_id).collect::<Vec<_>>()
    );

    // Unranked returns uniform score 1.0 and no snippet.
    let unranked = stores
        .search_with_options(
            request.clone(),
            TextSearchOptions {
                gather_mode: TextGatherMode::Unranked,
                gather_limit: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(unranked.len(), 4);
    for (i, hit) in unranked.iter().enumerate() {
        assert_eq!(hit.rank, i as u32 + 1);
        assert!((hit.score.to_f64() - 1.0).abs() < 1e-10);
        assert!(hit.snippet.is_none());
    }

    // RankWithinCap ranks within the gather cap and normalizes into [0.05, 1.0].
    let capped = stores
        .search_with_options(
            request.clone(),
            TextSearchOptions {
                gather_mode: TextGatherMode::RankWithinCap,
                gather_limit: Some(6),
            },
        )
        .await
        .unwrap();
    assert_eq!(capped.len(), 4);
    for (i, hit) in capped.iter().enumerate() {
        assert_eq!(hit.rank, i as u32 + 1);
        assert!(hit.score.to_f64() >= 0.05 && hit.score.to_f64() <= 1.0);
    }

    // search_report returns hits and short_term_scan: None (short terms are indexed directly).
    let report = stores
        .search_report(
            request,
            TextSearchOptions::default(),
            DEFAULT_SHORT_TERM_SCAN_ROWS,
        )
        .await
        .unwrap();
    assert_eq!(report.hits.len(), 4);
    assert_eq!(report.short_term_scan, None);

    drop(stores);
    let mut cleanup = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .unwrap();
    drop_schema(&mut cleanup).await;
}

#[tokio::test]
async fn count_stats_rebuild_and_term_stats_match_index_state() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("text_stats");
    let writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open");
    let stores = PostgresStores::new(writer);

    let mut docs = Vec::new();
    let mut first_id = Uuid::nil();
    for i in 0..5u32 {
        let id = Uuid::new_v4();
        if i == 0 {
            first_id = id;
        }
        let mut doc = make_doc(
            id,
            "ns",
            Some(&format!("Common {i}")),
            if i < 2 {
                "common_token rare_token caf\u{E9}"
            } else {
                "common_token filler"
            },
        );
        if i == 0 {
            doc.kind = SubstrateKind::Entity;
            doc.record_kind = Some("term".to_owned());
        }
        docs.push(doc);
    }
    docs.push(make_doc(
        Uuid::new_v4(),
        "other_ns",
        Some("Other"),
        "common_token",
    ));
    stores.upsert_documents(docs).await.unwrap();

    assert_eq!(stores.count(TextFilter::default()).await.unwrap(), 6);
    assert_eq!(stores.count(ns_filter("ns")).await.unwrap(), 5);
    assert_eq!(
        stores
            .count(TextFilter {
                kinds: vec![SubstrateKind::Entity],
                record_kinds: vec!["term".to_owned()],
                namespaces: vec!["ns".to_owned()],
                ..TextFilter::default()
            })
            .await
            .unwrap(),
        1
    );

    let stats = stores.stats().await.unwrap();
    assert_eq!(stats.document_count, 6);
    assert!(!stats.needs_rebuild);
    assert!(stats.last_rebuild_at.is_none());

    let rebuilt = stores.rebuild(IndexRebuildScope::Full).await.unwrap();
    assert_eq!(rebuilt.document_count, 6);
    assert!(!rebuilt.needs_rebuild);
    assert!(rebuilt.last_rebuild_at.is_some());

    let scoped_rebuild = stores
        .rebuild(IndexRebuildScope::Entities(vec![first_id]))
        .await
        .unwrap();
    assert_eq!(scoped_rebuild.document_count, 6);
    assert!(scoped_rebuild.last_rebuild_at.is_some());

    let empty_ts = stores
        .term_stats(TextTermStatsRequest {
            terms: Vec::new(),
            filter: Some(ns_filter("ns")),
        })
        .await
        .unwrap();
    assert!(empty_ts.is_empty());

    let term_stats = stores
        .term_stats(TextTermStatsRequest {
            terms: vec![
                "rare_token".to_owned(),
                "common_token".to_owned(),
                "absent_token".to_owned(),
                "cafe\u{301}".to_owned(),
                "the".to_owned(),
            ],
            filter: Some(ns_filter("ns")),
        })
        .await
        .unwrap();
    assert_eq!(term_stats.len(), 5);
    assert_eq!(
        (
            term_stats[0].document_frequency,
            term_stats[0].document_count
        ),
        (2, 5)
    );
    assert_eq!(
        (
            term_stats[1].document_frequency,
            term_stats[1].document_count
        ),
        (5, 5)
    );
    assert!(term_stats[0].inverse_document_frequency > term_stats[1].inverse_document_frequency);
    assert_eq!(term_stats[2].document_frequency, 0);
    assert_eq!(
        (
            term_stats[3].term.as_str(),
            term_stats[3].document_frequency
        ),
        ("cafe\u{301}", 2)
    );
    assert_eq!(term_stats[4].document_frequency, 0);
    assert_eq!(term_stats[4].inverse_document_frequency, 0.0);

    drop(stores);
    let mut cleanup = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .unwrap();
    drop_schema(&mut cleanup).await;
}

#[tokio::test]
async fn read_only_store_serves_text_reads_and_refuses_text_writes() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("text_ro");
    let writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open rw");
    let rw_stores = PostgresStores::new(writer);
    let doc_id = Uuid::new_v4();
    rw_stores
        .upsert_document(make_doc(
            doc_id,
            "ns",
            Some("Read Only"),
            "Postgres text search works in read-only mode.",
        ))
        .await
        .unwrap();
    drop(rw_stores);

    let reader = PostgresStore::open(&url, &schema, OpenMode::ReadOnly)
        .await
        .expect("open ro");
    let ro_stores = PostgresStores::new(reader);

    // All reads succeed on ReadOnly.
    assert!(ro_stores
        .get_document("ns", doc_id)
        .await
        .unwrap()
        .is_some());
    assert_eq!(ro_stores.count(ns_filter("ns")).await.unwrap(), 1);
    assert_eq!(ro_stores.stats().await.unwrap().document_count, 1);
    let hits = ro_stores
        .search(TextSearchRequest {
            query: "read-only".to_owned(),
            mode: TextQueryMode::Plain,
            filter: Some(ns_filter("ns")),
            top_k: 5,
            snippet_chars: 16,
        })
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    let ts = ro_stores
        .term_stats(TextTermStatsRequest {
            terms: vec!["postgres".to_owned()],
            filter: Some(ns_filter("ns")),
        })
        .await
        .unwrap();
    assert_eq!(ts[0].document_frequency, 1);

    // Every write refuses with StorageError::Unsupported naming the operation.
    match ro_stores
        .upsert_document(make_doc(Uuid::new_v4(), "ns", None, "blocked"))
        .await
    {
        Err(StorageError::Unsupported { operation, .. }) => {
            assert_eq!(operation, "upsert_document")
        }
        other => panic!("expected read-only refusal, got {other:?}"),
    }
    match ro_stores
        .upsert_documents(vec![make_doc(Uuid::new_v4(), "ns", None, "blocked")])
        .await
    {
        Err(StorageError::Unsupported { operation, .. }) => {
            assert_eq!(operation, "upsert_documents")
        }
        other => panic!("expected read-only refusal, got {other:?}"),
    }
    match ro_stores.delete_document("ns", doc_id).await {
        Err(StorageError::Unsupported { operation, .. }) => {
            assert_eq!(operation, "delete_document")
        }
        other => panic!("expected read-only refusal, got {other:?}"),
    }
    match ro_stores.rebuild(IndexRebuildScope::Full).await {
        Err(StorageError::Unsupported { operation, .. }) => assert_eq!(operation, "rebuild"),
        other => panic!("expected read-only refusal, got {other:?}"),
    }

    drop(ro_stores);
    let mut cleanup = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .unwrap();
    drop_schema(&mut cleanup).await;
}
