mod no_vector;
mod ranking;

use chrono::{TimeZone, Utc};
use khive_db_postgres::{OpenMode, PostgresStore, PostgresStores, LEDGER_TABLE, MIGRATIONS};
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
        "idx_text_documents_search_ngram_tsv",
        "idx_entities_name_trgm",
        "idx_entities_name_lower_trgm",
        "idx_entity_aliases_alias_trgm",
        "idx_notes_name_trgm",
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

    let dropped_trgm_indexes = count(
        &mut store,
        &format!(
            "SELECT count(*) FROM pg_indexes \
             WHERE schemaname = '{schema}' \
               AND indexname IN ('idx_text_documents_title_trgm', 'idx_text_documents_body_trgm')"
        ),
    )
    .await;
    assert_eq!(
        dropped_trgm_indexes, 0,
        "unused title/body trigram indexes must not be created"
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
    crate::common::take_test_claim(&stores, "text-live-1", "holder").await;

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
    crate::common::take_test_claim(&stores, "text-live-2", "holder").await;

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
    crate::common::take_test_claim(&stores, "text-live-3", "holder").await;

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
    crate::common::take_test_claim(&stores, "text-live-4", "holder").await;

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
    crate::common::take_test_claim(&stores, "text-live-5", "holder").await;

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
    crate::common::take_test_claim(&rw_stores, "text-live-6", "holder").await;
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

#[tokio::test]
async fn pg_trgm_multibyte_cjk_behavior_under_server_collation() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("text_trgm_cjk");
    let mut store = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open");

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

    // Probe pg_trgm trigram extraction and similarity on multibyte CJK runs
    // under this database's collation. A 2-character interior substring (北京
    // inside 中国北京城市) shares zero pg_trgm trigrams and scores 0.0
    // similarity, whereas a 3-character interior substring (北京城) shares one
    // trigram with similarity below the default 0.3 / 0.6 operator thresholds.
    {
        let tx = store.read_transaction().await.unwrap();
        let rows = tx
            .query_typed(
                &format!(
                    "SELECT \
                        cardinality({trgm_schema}.show_trgm('中国北京城市')), \
                        cardinality({trgm_schema}.show_trgm('北京')), \
                        ({trgm_schema}.show_trgm('中国北京城市') && {trgm_schema}.show_trgm('北京')), \
                        {trgm_schema}.similarity('中国北京城市', '北京')::double precision, \
                        {trgm_schema}.word_similarity('北京', '中国北京城市')::double precision, \
                        ({trgm_schema}.show_trgm('北京城') && {trgm_schema}.show_trgm('北京')), \
                        ({trgm_schema}.show_trgm('中国北京城市') && {trgm_schema}.show_trgm('北京城')), \
                        {trgm_schema}.similarity('中国北京城市', '北京城')::double precision, \
                        {trgm_schema}.word_similarity('北京城', '中国北京城市')::double precision"
                ),
                &[],
            )
            .await
            .expect("probe pg_trgm multibyte behavior");
        let row = &rows[0];
        let run_trgm_count: i32 = row.get(0);
        let two_char_trgm_count: i32 = row.get(1);
        let interior_2char_overlap: bool = row.get(2);
        let interior_2char_sim: f64 = row.get(3);
        let interior_2char_wsim: f64 = row.get(4);
        let prefix_2char_overlap: bool = row.get(5);
        let interior_3char_overlap: bool = row.get(6);
        let interior_3char_sim: f64 = row.get(7);
        let interior_3char_wsim: f64 = row.get(8);
        tx.commit().await.unwrap();

        assert_eq!(run_trgm_count, 7);
        assert_eq!(two_char_trgm_count, 3);
        assert!(
            !interior_2char_overlap,
            "pg_trgm emits zero overlapping trigrams for a 2-char CJK interior substring"
        );
        assert_eq!(interior_2char_sim, 0.0);
        assert_eq!(interior_2char_wsim, 0.0);
        assert!(
            prefix_2char_overlap,
            "pg_trgm only overlaps 2-char CJK queries at word-start boundaries via space padding"
        );
        assert!(interior_3char_overlap);
        assert!(interior_3char_sim > 0.0 && interior_3char_sim < 0.3);
        assert!(interior_3char_wsim > 0.0 && interior_3char_wsim < 0.6);
    }

    // Contrast: PostgresStores::search over search_ngram_tsv matches 1-, 2-,
    // and 3-character substrings inside the same unspaced CJK run.
    let stores = PostgresStores::new(store);
    crate::common::take_test_claim(&stores, "text-live-7", "holder").await;
    let doc_id = Uuid::new_v4();
    stores
        .upsert_document(make_doc(
            doc_id,
            "ns",
            Some("规划记录"),
            "中国北京城市规划方案",
        ))
        .await
        .unwrap();
    for query in ["北", "北京", "北京城", "城市规划"] {
        let hits = stores
            .search(TextSearchRequest {
                query: query.to_owned(),
                mode: TextQueryMode::Plain,
                filter: Some(ns_filter("ns")),
                top_k: 5,
                snippet_chars: 0,
            })
            .await
            .unwrap();
        assert_eq!(hits.len(), 1, "expected hit for CJK substring {query:?}");
        assert_eq!(hits[0].subject_id, doc_id);
    }

    drop(stores);
    let mut cleanup = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .unwrap();
    drop_schema(&mut cleanup).await;
}

#[tokio::test]
async fn cjk_unspaced_substrings_match_in_chinese_japanese_and_korean() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("text_cjk_sub");
    let writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open");
    let stores = PostgresStores::new(writer);
    crate::common::take_test_claim(&stores, "text-live-8", "holder").await;

    let zh_title = Uuid::new_v4();
    let zh_body = Uuid::new_v4();
    let zh_nonadj = Uuid::new_v4();
    let ja_doc = Uuid::new_v4();
    let ja_iter = Uuid::new_v4();
    let ko_agglut = Uuid::new_v4();

    let docs = vec![
        make_doc(
            zh_title,
            "ns",
            Some("中国北京城市规划"),
            "长期基础设施建设与轨道交通方案说明",
        ),
        make_doc(
            zh_body,
            "ns",
            Some("城市交通记录"),
            "前置背景说明文字非常长用来测试摘要窗口是否正确定位中国北京城市规划方案的核心内容以及后续执行细节",
        ),
        make_doc(
            zh_nonadj,
            "ns",
            Some("地理笔记"),
            "北方的城市与南京的气候差异很大",
        ),
        make_doc(
            ja_doc,
            "ns",
            Some("検索基盤設計"),
            "東京タワーで全文検索エンジンとプーラーを構築する手順書",
        ),
        make_doc(
            ja_iter,
            "ns",
            Some("日常観察"),
            "日々の記録と様々な運用課題を整理したメモ",
        ),
        make_doc(
            ko_agglut,
            "ns",
            Some("저장소 설계"),
            "데이터베이스에서전문검색엔진을운영하는방법을정리했습니다",
        ),
    ];
    let summary = stores.upsert_documents(docs).await.unwrap();
    assert_eq!((summary.affected, summary.failed), (6, 0));

    // 2-character interior substring matches both title and body docs, ranks
    // title hit first, and rejects non-adjacent 北...京.
    let bj_hits = stores
        .search(TextSearchRequest {
            query: "北京".to_owned(),
            mode: TextQueryMode::Plain,
            filter: Some(ns_filter("ns")),
            top_k: 10,
            snippet_chars: 18,
        })
        .await
        .unwrap();
    assert_eq!(bj_hits.len(), 2);
    assert_eq!(bj_hits[0].subject_id, zh_title, "title match ranks first");
    assert_eq!(bj_hits[1].subject_id, zh_body);
    assert!(bj_hits.iter().all(|h| h.subject_id != zh_nonadj));
    let body_snippet = bj_hits[1]
        .snippet
        .as_deref()
        .expect("CJK body snippet must be populated");
    assert!(
        body_snippet.contains("北京"),
        "snippet must center on the CJK match: {body_snippet}"
    );
    assert!(body_snippet.starts_with("..."), "{body_snippet}");

    // NFC compatibility ideograph 2-char substring (U+F963 -> 北).
    let nfc_bj = stores
        .search(TextSearchRequest {
            query: "\u{F963}\u{4EAC}".to_owned(),
            mode: TextQueryMode::Plain,
            filter: Some(ns_filter("ns")),
            top_k: 10,
            snippet_chars: 0,
        })
        .await
        .unwrap();
    assert_eq!(nfc_bj.len(), 2);
    assert!(nfc_bj.iter().all(|h| h.snippet.is_none()));

    // Japanese unspaced Kanji + Katakana with prolonged sound mark ー + 々.
    for (query, expected) in [
        ("検索", ja_doc),
        ("全文検索", ja_doc),
        ("タワー", ja_doc),
        ("プーラー", ja_doc),
        ("日々", ja_iter),
        ("様々", ja_iter),
    ] {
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
        assert_eq!(hits.len(), 1, "expected 1 hit for Japanese query {query:?}");
        assert_eq!(hits[0].subject_id, expected);
    }

    // Korean agglutinative nouns inside an unspaced particle-suffixed run.
    for query in ["데이터베이스", "검색", "엔진", "운영"] {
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
        assert_eq!(hits.len(), 1, "expected 1 hit for Korean query {query:?}");
        assert_eq!(hits[0].subject_id, ko_agglut);
    }

    // term_stats serves CJK substrings accurately.
    let ts = stores
        .term_stats(TextTermStatsRequest {
            terms: vec![
                "北京".to_owned(),
                "検索".to_owned(),
                "데이터베이스".to_owned(),
            ],
            filter: Some(ns_filter("ns")),
        })
        .await
        .unwrap();
    assert_eq!(ts[0].document_frequency, 2);
    assert_eq!(ts[0].document_count, 6);
    assert!(ts[0].inverse_document_frequency > 0.0);
    assert_eq!(ts[1].document_frequency, 1);
    assert_eq!(ts[2].document_frequency, 1);

    // Gather modes (Unranked and RankWithinCap) also work on CJK queries.
    let unranked = stores
        .search_with_options(
            TextSearchRequest {
                query: "北京".to_owned(),
                mode: TextQueryMode::Plain,
                filter: Some(ns_filter("ns")),
                top_k: 5,
                snippet_chars: 16,
            },
            TextSearchOptions {
                gather_mode: TextGatherMode::Unranked,
                gather_limit: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(unranked.len(), 2);
    assert!(unranked.iter().all(|h| h.snippet.is_none()));

    let capped = stores
        .search_with_options(
            TextSearchRequest {
                query: "北京".to_owned(),
                mode: TextQueryMode::Plain,
                filter: Some(ns_filter("ns")),
                top_k: 2,
                snippet_chars: 16,
            },
            TextSearchOptions {
                gather_mode: TextGatherMode::RankWithinCap,
                gather_limit: Some(4),
            },
        )
        .await
        .unwrap();
    assert_eq!(capped.len(), 2);
    assert_eq!(capped[0].subject_id, zh_title);

    drop(stores);
    let mut cleanup = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .unwrap();
    drop_schema(&mut cleanup).await;
}

#[tokio::test]
async fn cjk_and_mixed_latin_search_across_plain_phrase_and_any_term_modes() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("text_cjk_modes");
    let writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open");
    let stores = PostgresStores::new(writer);
    crate::common::take_test_claim(&stores, "text-live-9", "holder").await;

    let ja_pg_adj = Uuid::new_v4();
    let ja_pg_split = Uuid::new_v4();
    let zh_rust = Uuid::new_v4();
    let ko_phrase = Uuid::new_v4();
    let ko_gap = Uuid::new_v4();
    let kv_mixed = Uuid::new_v4();
    let boundary_doc = Uuid::new_v4();

    let docs = vec![
        make_doc(
            ja_pg_adj,
            "ns",
            Some("東京Postgres連携"),
            "東京とPostgresの連携ガイドとプーラー設定",
        ),
        make_doc(
            ja_pg_split,
            "ns",
            Some("Postgres運用メモ"),
            "東京のサーバーでPostgresを安定稼働させる手順",
        ),
        make_doc(
            zh_rust,
            "ns",
            Some("北京Rust开发笔记"),
            "使用Rust构建北京城市数据索引服务",
        ),
        make_doc(
            ko_phrase,
            "ns",
            Some("한국어 검색 엔진"),
            "한국어 검색 엔진에서 SQLite와 Postgres를 비교합니다",
        ),
        make_doc(
            ko_gap,
            "ns",
            Some("한국어 엔진 비교"),
            "한국어 전문 검색 엔진 설계와 색인 최적화",
        ),
        make_doc(
            kv_mixed,
            "ns",
            Some("KVキャッシュ量子化"),
            "長文推論におけるKVキャッシュの圧縮と900GB/s接続の計測",
        ),
        make_doc(boundary_doc, "ns", Some("東京"), "連携だけを書いた本文"),
    ];
    let summary = stores.upsert_documents(docs).await.unwrap();
    assert_eq!((summary.affected, summary.failed), (7, 0));

    // Pure Latin queries find unspaced mixed CJK+Latin documents via search_tsv.
    for (latin_query, must_contain) in [
        ("Postgres", ja_pg_adj),
        ("Rust", zh_rust),
        ("KV", kv_mixed),
        ("SQLite", ko_phrase),
    ] {
        let hits = stores
            .search(TextSearchRequest {
                query: latin_query.to_owned(),
                mode: TextQueryMode::Plain,
                filter: Some(ns_filter("ns")),
                top_k: 10,
                snippet_chars: 0,
            })
            .await
            .unwrap();
        let ids: std::collections::HashSet<Uuid> = hits.iter().map(|h| h.subject_id).collect();
        assert!(
            ids.contains(&must_contain),
            "pure Latin query {latin_query:?} must match mixed CJK+Latin doc"
        );
    }

    // Mixed CJK+Latin Plain mode matches both docs containing 東京 and Postgres
    // regardless of order or intervening words.
    let mixed_plain = stores
        .search(TextSearchRequest {
            query: "東京 Postgres".to_owned(),
            mode: TextQueryMode::Plain,
            filter: Some(ns_filter("ns")),
            top_k: 10,
            snippet_chars: 0,
        })
        .await
        .unwrap();
    let mixed_plain_ids: std::collections::HashSet<Uuid> =
        mixed_plain.iter().map(|h| h.subject_id).collect();
    assert_eq!(
        mixed_plain_ids,
        std::collections::HashSet::from([ja_pg_adj, ja_pg_split])
    );

    // Mixed CJK+Latin Phrase mode matches adjacent 東京とPostgres (and title
    // 東京Postgres), rejecting 東京のサーバーでPostgres.
    let mixed_phrase = stores
        .search(TextSearchRequest {
            query: "東京とPostgres".to_owned(),
            mode: TextQueryMode::Phrase,
            filter: Some(ns_filter("ns")),
            top_k: 10,
            snippet_chars: 0,
        })
        .await
        .unwrap();
    assert_eq!(mixed_phrase.len(), 1);
    assert_eq!(mixed_phrase[0].subject_id, ja_pg_adj);

    let title_phrase = stores
        .search(TextSearchRequest {
            query: "東京 Postgres".to_owned(),
            mode: TextQueryMode::Phrase,
            filter: Some(ns_filter("ns")),
            top_k: 10,
            snippet_chars: 0,
        })
        .await
        .unwrap();
    assert_eq!(title_phrase.len(), 1);
    assert_eq!(title_phrase[0].subject_id, ja_pg_adj);

    // Mixed Latin+CJK Phrase mode: KVキャッシュ matches kv_mixed, while
    // non-adjacent "KV 量子化" matches Plain but NOT Phrase.
    let kv_phrase = stores
        .search(TextSearchRequest {
            query: "KVキャッシュ".to_owned(),
            mode: TextQueryMode::Phrase,
            filter: Some(ns_filter("ns")),
            top_k: 10,
            snippet_chars: 0,
        })
        .await
        .unwrap();
    assert_eq!(kv_phrase.len(), 1);
    assert_eq!(kv_phrase[0].subject_id, kv_mixed);

    let kv_plain_nonadj = stores
        .search(TextSearchRequest {
            query: "KV 量子化".to_owned(),
            mode: TextQueryMode::Plain,
            filter: Some(ns_filter("ns")),
            top_k: 10,
            snippet_chars: 0,
        })
        .await
        .unwrap();
    assert_eq!(kv_plain_nonadj.len(), 1);
    assert_eq!(kv_plain_nonadj[0].subject_id, kv_mixed);

    let kv_phrase_nonadj = stores
        .search(TextSearchRequest {
            query: "KV 量子化".to_owned(),
            mode: TextQueryMode::Phrase,
            filter: Some(ns_filter("ns")),
            top_k: 10,
            snippet_chars: 0,
        })
        .await
        .unwrap();
    assert!(
        kv_phrase_nonadj.is_empty(),
        "Phrase mode must reject non-adjacent mixed terms"
    );

    // Korean Phrase mode distinguishes 한국어 검색 엔진 from 한국어 전문 검색 엔진.
    let ko_phrase_hits = stores
        .search(TextSearchRequest {
            query: "한국어 검색 엔진".to_owned(),
            mode: TextQueryMode::Phrase,
            filter: Some(ns_filter("ns")),
            top_k: 10,
            snippet_chars: 0,
        })
        .await
        .unwrap();
    assert_eq!(ko_phrase_hits.len(), 1);
    assert_eq!(ko_phrase_hits[0].subject_id, ko_phrase);

    let ko_plain_hits = stores
        .search(TextSearchRequest {
            query: "한국어 검색 엔진".to_owned(),
            mode: TextQueryMode::Plain,
            filter: Some(ns_filter("ns")),
            top_k: 10,
            snippet_chars: 0,
        })
        .await
        .unwrap();
    let ko_plain_ids: std::collections::HashSet<Uuid> =
        ko_plain_hits.iter().map(|h| h.subject_id).collect();
    assert_eq!(
        ko_plain_ids,
        std::collections::HashSet::from([ko_phrase, ko_gap])
    );

    // Phrase query must not bridge across the title -> body boundary.
    let cross_boundary = stores
        .search(TextSearchRequest {
            query: "東京 連携".to_owned(),
            mode: TextQueryMode::Phrase,
            filter: Some(ns_filter("ns")),
            top_k: 10,
            snippet_chars: 0,
        })
        .await
        .unwrap();
    assert!(
        cross_boundary.is_empty(),
        "Phrase mode must not match title end + body start"
    );
    let cross_plain = stores
        .search(TextSearchRequest {
            query: "東京 連携".to_owned(),
            mode: TextQueryMode::Plain,
            filter: Some(ns_filter("ns")),
            top_k: 10,
            snippet_chars: 0,
        })
        .await
        .unwrap();
    let cross_plain_ids: std::collections::HashSet<Uuid> =
        cross_plain.iter().map(|h| h.subject_id).collect();
    assert_eq!(
        cross_plain_ids,
        std::collections::HashSet::from([ja_pg_adj, boundary_doc])
    );

    // AnyTerm OR-joins across Chinese, Japanese, Korean, and Latin terms.
    let any_hits = stores
        .search(TextSearchRequest {
            query: "北京Rust 한국어 キャッシュ".to_owned(),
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
        std::collections::HashSet::from([zh_rust, ko_phrase, ko_gap, kv_mixed])
    );

    drop(stores);
    let mut cleanup = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .unwrap();
    drop_schema(&mut cleanup).await;
}

#[tokio::test]
async fn non_english_alphabetic_scripts_search_without_english_stopword_loss() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("text_i18n");
    let writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open");
    let stores = PostgresStores::new(writer);
    crate::common::take_test_claim(&stores, "text-live-10", "holder").await;

    let fr_an = Uuid::new_v4();
    let fr_jour = Uuid::new_v4();
    let es_no = Uuid::new_v4();
    let es_si = Uuid::new_v4();
    let de_doc = Uuid::new_v4();
    let ru_doc = Uuid::new_v4();
    let el_doc = Uuid::new_v4();
    let ar_doc = Uuid::new_v4();
    let he_doc = Uuid::new_v4();
    let hi_doc = Uuid::new_v4();

    let docs = vec![
        make_doc(
            fr_an,
            "ns",
            Some("Bases de données"),
            "Un an de recherche sur les bases de données et l'or",
        ),
        make_doc(
            fr_jour,
            "ns",
            Some("Journal technique"),
            "Un jour de recherche sur les bases de données",
        ),
        make_doc(
            es_no,
            "ns",
            Some("Búsqueda textual"),
            "Error de búsqueda no encontrada en el índice principal",
        ),
        make_doc(
            es_si,
            "ns",
            Some("Búsqueda textual"),
            "Confirmación de búsqueda si encontrada en el índice principal",
        ),
        make_doc(
            de_doc,
            "ns",
            Some("Überprüfung der Straße"),
            "Vollständige Überprüfung der Datenbank in der großen Straße",
        ),
        make_doc(
            ru_doc,
            "ns",
            Some("Поисковый движок"),
            "Полнотекстовый поиск данных в базе Postgres",
        ),
        make_doc(
            el_doc,
            "ns",
            Some("Αναζήτηση κειμένου"),
            "Γρήγορη αναζήτηση κειμένου με ευρετήριο",
        ),
        make_doc(
            ar_doc,
            "ns",
            Some("البحث النصي"),
            "محرك البحث النصي في قاعدة البيانات",
        ),
        make_doc(
            he_doc,
            "ns",
            Some("חיפוש טקסט"),
            "מנוע חיפוש טקסט מלא למסד נתונים",
        ),
        make_doc(
            hi_doc,
            "ns",
            Some("हिन्दी खोज"),
            "तेज़ हिन्दी खोज इंजन का परीक्षण",
        ),
    ];
    let summary = stores.upsert_documents(docs).await.unwrap();
    assert_eq!((summary.affected, summary.failed), (10, 0));

    // French/Spanish phrases containing English stop words ("an", "no") keep
    // those words intact instead of collapsing into false positives.
    let fr_hits = stores
        .search(TextSearchRequest {
            query: "un an de recherche sur les bases de données".to_owned(),
            mode: TextQueryMode::Phrase,
            filter: Some(ns_filter("ns")),
            top_k: 10,
            snippet_chars: 0,
        })
        .await
        .unwrap();
    assert_eq!(fr_hits.len(), 1);
    assert_eq!(fr_hits[0].subject_id, fr_an);

    let es_hits = stores
        .search(TextSearchRequest {
            query: "búsqueda no encontrada".to_owned(),
            mode: TextQueryMode::Phrase,
            filter: Some(ns_filter("ns")),
            top_k: 10,
            snippet_chars: 0,
        })
        .await
        .unwrap();
    assert_eq!(es_hits.len(), 1);
    assert_eq!(es_hits[0].subject_id, es_no);

    // German, Russian, Greek, Arabic, Hebrew, and Devanagari queries match.
    for (query, mode, expected) in [
        ("Überprüfung Straße", TextQueryMode::Plain, de_doc),
        ("поиск данных", TextQueryMode::Phrase, ru_doc),
        ("αναζήτηση κειμένου", TextQueryMode::Phrase, el_doc),
        ("البحث النصي", TextQueryMode::Phrase, ar_doc),
        ("חיפוש טקסט", TextQueryMode::Phrase, he_doc),
        ("हिन्दी खोज", TextQueryMode::Phrase, hi_doc),
    ] {
        let hits = stores
            .search(TextSearchRequest {
                query: query.to_owned(),
                mode,
                filter: Some(ns_filter("ns")),
                top_k: 10,
                snippet_chars: 0,
            })
            .await
            .unwrap();
        assert_eq!(hits.len(), 1, "expected 1 hit for {query:?}");
        assert_eq!(hits[0].subject_id, expected);
    }

    // AnyTerm across Cyrillic, Arabic, and German.
    let multi_any = stores
        .search(TextSearchRequest {
            query: "поиск البيانات Straße".to_owned(),
            mode: TextQueryMode::AnyTerm,
            filter: Some(ns_filter("ns")),
            top_k: 10,
            snippet_chars: 0,
        })
        .await
        .unwrap();
    let multi_ids: std::collections::HashSet<Uuid> =
        multi_any.iter().map(|h| h.subject_id).collect();
    assert_eq!(
        multi_ids,
        std::collections::HashSet::from([ru_doc, ar_doc, de_doc])
    );

    drop(stores);
    let mut cleanup = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .unwrap();
    drop_schema(&mut cleanup).await;
}

#[tokio::test]
async fn snippet_respects_character_bounds_on_latin_and_cjk_text() {
    let Some(url) = live_url() else { return };
    let schema = fresh_schema("text_snip_bounds");
    let writer = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .expect("open");
    let stores = PostgresStores::new(writer);
    crate::common::take_test_claim(&stores, "text-live-11", "holder").await;

    let latin_id = Uuid::new_v4();
    let cjk_id = Uuid::new_v4();
    let latin_term = "Postgres";
    let cjk_term = "全文検索";

    let latin_body = format!(
        "{} {latin_term} connection pooler runs stateless transactions {} end of document.",
        "alpha bravo charlie delta echo foxtrot ".repeat(20),
        "golf hotel india juliet kilo lima ".repeat(25),
    );
    let cjk_body = format!(
        "{}東京タワーの{cjk_term}エンジンと日本語の索引構築手順{}末尾の補足説明。",
        "前置背景説明テキストを十分に長く並べて文字数上限の動作を検証する文章です。".repeat(20),
        "後続の運用記録と検索遅延に関する詳細な検証データを整理した内容です。".repeat(25),
    );
    assert!(latin_body.chars().count() > 1200);
    assert!(cjk_body.chars().count() > 1200);

    let summary = stores
        .upsert_documents(vec![
            make_doc(latin_id, "ns", Some("Latin Snippet Fixture"), &latin_body),
            make_doc(cjk_id, "ns", Some("日本語スニペット検証"), &cjk_body),
        ])
        .await
        .unwrap();
    assert_eq!((summary.affected, summary.failed), (2, 0));

    for bound in [1usize, 16, 200, 1000] {
        // Latin text (English search_tsv path).
        let latin_hits = stores
            .search(TextSearchRequest {
                query: latin_term.to_owned(),
                mode: TextQueryMode::Plain,
                filter: Some(ns_filter("ns")),
                top_k: 5,
                snippet_chars: bound,
            })
            .await
            .unwrap();
        assert_eq!(latin_hits.len(), 1);
        assert_eq!(latin_hits[0].subject_id, latin_id);
        let latin_snip = latin_hits[0]
            .snippet
            .as_deref()
            .expect("latin snippet present");
        let latin_len = latin_snip.chars().count();
        assert!(
            latin_len <= bound,
            "latin snippet length {latin_len} exceeded bound {bound}: {latin_snip:?}"
        );
        assert!(latin_len >= 1);
        if bound >= latin_term.chars().count() {
            assert!(
                latin_snip.contains(latin_term),
                "latin bound {bound} must keep {latin_term:?} visible: {latin_snip:?}"
            );
        }
        if bound == 1000 {
            assert!(
                latin_len > 900,
                "latin bound 1000 must not saturate at 64 words, got {latin_len}"
            );
        }

        // CJK text (multilingual search_ngram_tsv path).
        let cjk_hits = stores
            .search(TextSearchRequest {
                query: cjk_term.to_owned(),
                mode: TextQueryMode::Plain,
                filter: Some(ns_filter("ns")),
                top_k: 5,
                snippet_chars: bound,
            })
            .await
            .unwrap();
        assert_eq!(cjk_hits.len(), 1);
        assert_eq!(cjk_hits[0].subject_id, cjk_id);
        let cjk_snip = cjk_hits[0].snippet.as_deref().expect("cjk snippet present");
        let cjk_len = cjk_snip.chars().count();
        assert!(
            cjk_len <= bound,
            "cjk snippet length {cjk_len} exceeded bound {bound}: {cjk_snip:?}"
        );
        assert!(cjk_len >= 1);
        if bound >= cjk_term.chars().count() {
            assert!(
                cjk_snip.contains(cjk_term),
                "cjk bound {bound} must keep {cjk_term:?} visible: {cjk_snip:?}"
            );
        }
        if bound == 1000 {
            assert!(
                cjk_len > 900,
                "cjk bound 1000 must use its character budget, got {cjk_len}"
            );
        }
    }

    // 1-char CJK match fits inside bound=1 without splitting multi-byte UTF-8.
    let single_cjk = stores
        .search(TextSearchRequest {
            query: "全".to_owned(),
            mode: TextQueryMode::Plain,
            filter: Some(ns_filter("ns")),
            top_k: 5,
            snippet_chars: 1,
        })
        .await
        .unwrap();
    assert_eq!(single_cjk.len(), 1);
    let single_snip = single_cjk[0].snippet.as_deref().unwrap();
    assert_eq!(single_snip.chars().count(), 1);
    assert_eq!(single_snip, "全");

    // RankWithinCap honors the same character bound.
    let capped = stores
        .search_with_options(
            TextSearchRequest {
                query: latin_term.to_owned(),
                mode: TextQueryMode::Plain,
                filter: Some(ns_filter("ns")),
                top_k: 5,
                snippet_chars: 16,
            },
            TextSearchOptions {
                gather_mode: TextGatherMode::RankWithinCap,
                gather_limit: Some(5),
            },
        )
        .await
        .unwrap();
    assert_eq!(capped.len(), 1);
    let capped_snip = capped[0].snippet.as_deref().unwrap();
    assert!(capped_snip.chars().count() <= 16, "{capped_snip:?}");
    assert!(capped_snip.contains(latin_term), "{capped_snip:?}");

    drop(stores);
    let mut cleanup = PostgresStore::open(&url, &schema, OpenMode::ReadWrite)
        .await
        .unwrap();
    drop_schema(&mut cleanup).await;
}

#[tokio::test]
async fn migration_applies_002_on_schema_already_at_version_3() {
    let Some(url) = live_url() else { return };
    let witness_schema = fresh_schema("v3_witness");
    let target_schema = fresh_schema("v3_target");
    let mut witness = PostgresStore::open(&url, &witness_schema, OpenMode::ReadWrite)
        .await
        .expect("open witness");

    let target_q = format!("\"{target_schema}\"");
    let ledger = format!("{target_q}.{LEDGER_TABLE}");
    let mig1 = &MIGRATIONS[0];
    let mig2 = &MIGRATIONS[1];
    assert_eq!(mig1.version, 1);
    assert_eq!(mig2.version, 2);

    // Seed target_schema by hand with migration 001 and a stand-in version 3,
    // omitting 002. Timestamp version 1 < version 3 < now() so version 2's
    // arrival timestamp is strictly after version 3.
    {
        let tx = witness.write_transaction("seed_v3").await.expect("write");
        tx.batch_execute(&format!(
            "CREATE SCHEMA {target_q};
             CREATE TABLE {ledger} (
                 version BIGINT PRIMARY KEY,
                 name TEXT NOT NULL,
                 checksum TEXT NOT NULL,
                 applied_at TIMESTAMPTZ NOT NULL DEFAULT now()
             );"
        ))
        .await
        .expect("create target schema and ledger");
        tx.batch_execute(&mig1.render(&target_schema))
            .await
            .expect("apply 001 by hand");
        tx.query_typed(
            &format!(
                "INSERT INTO {ledger} (version, name, checksum, applied_at) \
                 VALUES (1, $1, $2, now() - interval '2 seconds')"
            ),
            &[
                (&mig1.name, tokio_postgres::types::Type::TEXT),
                (&mig1.checksum(), tokio_postgres::types::Type::TEXT),
            ],
        )
        .await
        .expect("record version 1");
        tx.batch_execute(&format!(
            "CREATE TABLE {target_q}.stand_in_v3 (id BIGINT PRIMARY KEY);"
        ))
        .await
        .expect("apply stand-in version 3 DDL");
        tx.query_typed(
            &format!(
                "INSERT INTO {ledger} (version, name, checksum, applied_at) \
                 VALUES (3, 'stand-in-v3', repeat('3', 64), now() - interval '1 second')"
            ),
            &[],
        )
        .await
        .expect("record stand-in version 3");
        tx.commit().await.expect("commit seed");
    }

    assert_eq!(
        count(
            &mut witness,
            &format!(
                "SELECT count(*) FROM information_schema.tables \
                 WHERE table_schema = '{target_schema}' AND table_name = 'text_documents'"
            ),
        )
        .await,
        0,
        "text_documents must not exist before migrating"
    );

    // Migrating with the current code applies missing migration 002 in its own
    // transaction; verify_schema then refuses the unknown stand-in version 3.
    match PostgresStore::open(&url, &target_schema, OpenMode::ReadWrite).await {
        Err(StorageError::Conflict {
            operation, message, ..
        }) => {
            assert_eq!(operation, "postgres_schema_version");
            assert!(
                message.contains("migration 3") && message.contains("does not know"),
                "unexpected conflict message: {message}"
            );
        }
        other => panic!("expected postgres_schema_version refusal for unknown v3, got {other:?}"),
    }

    // Migration 002 applied: text_documents and its indexes now exist.
    assert_eq!(
        count(
            &mut witness,
            &format!(
                "SELECT count(*) FROM information_schema.tables \
                 WHERE table_schema = '{target_schema}' AND table_name = 'text_documents'"
            ),
        )
        .await,
        1,
        "text_documents table must exist after migrating"
    );
    assert_eq!(
        count(
            &mut witness,
            &format!(
                "SELECT count(*) FROM pg_indexes \
                 WHERE schemaname = '{target_schema}' \
                   AND indexname IN (\
                       'idx_text_documents_search_tsv', \
                       'idx_text_documents_search_ngram_tsv', \
                       'idx_entities_name_trgm', \
                       'idx_entities_name_lower_trgm', \
                       'idx_entity_aliases_alias_trgm', \
                       'idx_notes_name_trgm'\
                   )"
            ),
        )
        .await,
        6,
        "migration 002 indexes must exist"
    );

    // Ledger history records versions 1 and 3, then 2 and the later migrations applied by the
    // read-write open, with 2 arriving strictly after 3.
    {
        let tx = witness.read_transaction().await.expect("read ledger");
        let rows = tx
            .query_typed(
                &format!(
                    "SELECT version, name, checksum \
                     FROM {ledger} \
                     ORDER BY applied_at ASC, version ASC"
                ),
                &[],
            )
            .await
            .expect("read history");
        let versions: Vec<i64> = rows.iter().map(|r| r.get(0)).collect();
        assert_eq!(
            versions,
            vec![1, 3, 2, 4, 5, 6, 7],
            "recorded version history must show migration 2 and the later migrations arriving after 3"
        );
        let v2_name: String = rows[2].get(1);
        let v2_checksum: String = rows[2].get(2);
        assert_eq!(v2_name, mig2.name);
        assert_eq!(v2_checksum, mig2.checksum());

        let strictly_after = tx
            .query_typed(
                &format!(
                    "SELECT (SELECT applied_at FROM {ledger} WHERE version = 2) \
                          > (SELECT applied_at FROM {ledger} WHERE version = 3)"
                ),
                &[],
            )
            .await
            .expect("compare applied_at");
        let arrived_after: bool = strictly_after[0].get(0);
        assert!(arrived_after, "version 2 applied_at must be > version 3");
        tx.commit().await.expect("commit read");
    }

    // Clean up both target_schema and witness_schema.
    {
        let tx = witness.write_transaction("drop_target").await.unwrap();
        tx.batch_execute(&format!("DROP SCHEMA {target_q} CASCADE"))
            .await
            .expect("drop target schema");
        tx.commit().await.unwrap();
    }
    drop_schema(&mut witness).await;
}
