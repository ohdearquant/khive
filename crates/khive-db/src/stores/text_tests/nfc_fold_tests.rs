// Unicode NFC folding at write and at read (`fold_index_text`). Every arm
// runs on the trigram store, the production tokenizer. Text is written with
// escapes so that no editor or tool can normalize a fixture before it runs.

/// U+5317 U+4EAC U+57CE, the unified spelling.
const NFC_UNIFIED: &str = "\u{5317}\u{4EAC}\u{57CE}";
/// U+F963 U+4EAC U+57CE: U+F963 is the CJK compatibility form of U+5317 and
/// has a canonical singleton decomposition to it.
const NFC_COMPAT: &str = "\u{F963}\u{4EAC}\u{57CE}";

fn nfc_request(query: &str) -> TextSearchRequest {
    TextSearchRequest {
        query: query.to_string(),
        mode: TextQueryMode::Plain,
        filter: Some(ns_filter("test_ns")),
        top_k: 10,
        snippet_chars: 0,
    }
}

async fn nfc_ids(store: &Fts5TextSearch, query: &str) -> Vec<Uuid> {
    store
        .search(nfc_request(query))
        .await
        .unwrap()
        .into_iter()
        .map(|hit| hit.subject_id)
        .collect()
}

#[tokio::test]
async fn nfc_fold_compat_document_matches_unified_query() {
    let store = setup_trigram_store("nfc_compat_doc");
    let id = Uuid::new_v4();
    store
        .upsert_document(make_document(id, "", NFC_COMPAT))
        .await
        .unwrap();

    assert_eq!(nfc_ids(&store, NFC_UNIFIED).await, vec![id]);
    let stored = store.get_document("test_ns", id).await.unwrap().unwrap();
    assert_eq!(stored.body, NFC_UNIFIED, "the indexed body is written in NFC");
}

#[tokio::test]
async fn nfc_fold_unified_document_matches_compat_query() {
    let store = setup_trigram_store("nfc_compat_query");
    let id = Uuid::new_v4();
    store
        .upsert_document(make_document(id, "", NFC_UNIFIED))
        .await
        .unwrap();

    assert_eq!(nfc_ids(&store, NFC_COMPAT).await, vec![id]);
    for gather_mode in [TextGatherMode::Unranked, TextGatherMode::RankWithinCap] {
        let hits = store
            .search_with_options(
                nfc_request(NFC_COMPAT),
                TextSearchOptions {
                    gather_mode,
                    gather_limit: Some(10),
                },
            )
            .await
            .unwrap();
        assert_eq!(
            hits.iter().map(|hit| hit.subject_id).collect::<Vec<_>>(),
            vec![id],
            "{gather_mode:?} must fold the query as the ranked search does"
        );
    }
}

#[tokio::test]
async fn nfc_fold_batch_upsert_writes_folded_title_and_body() {
    let store = setup_trigram_store("nfc_batch");
    let id = Uuid::new_v4();
    let summary = store
        .upsert_documents(vec![make_document(id, NFC_COMPAT, NFC_COMPAT)])
        .await
        .unwrap();
    assert_eq!(summary.affected, 1);

    let stored = store.get_document("test_ns", id).await.unwrap().unwrap();
    assert_eq!(stored.title.as_deref(), Some(NFC_UNIFIED));
    assert_eq!(stored.body, NFC_UNIFIED);
    assert_eq!(nfc_ids(&store, NFC_UNIFIED).await, vec![id]);
}

#[tokio::test]
async fn nfc_fold_decomposed_query_matches_composed_title() {
    let store = setup_trigram_store("nfc_latin");
    let id = Uuid::new_v4();
    store
        .upsert_document(make_document(id, "caf\u{E9} opening hours", "menu"))
        .await
        .unwrap();

    assert_eq!(nfc_ids(&store, "cafe\u{301}").await, vec![id]);
}

#[tokio::test]
async fn nfc_fold_keeps_characters_without_a_canonical_equivalent_distinct() {
    let store = setup_trigram_store("nfc_distinct");
    let simplified = Uuid::new_v4();
    let traditional = Uuid::new_v4();
    store
        .upsert_document(make_document(simplified, "", "\u{53F0}\u{5317}\u{5E02}"))
        .await
        .unwrap();
    store
        .upsert_document(make_document(traditional, "", "\u{81FA}\u{5317}\u{5E02}"))
        .await
        .unwrap();

    assert_eq!(
        nfc_ids(&store, "\u{53F0}\u{5317}\u{5E02}").await,
        vec![simplified]
    );
    assert_eq!(
        nfc_ids(&store, "\u{81FA}\u{5317}\u{5E02}").await,
        vec![traditional]
    );
}

#[tokio::test]
async fn nfc_fold_term_stats_counts_the_folded_term() {
    let store = setup_trigram_store("nfc_term_stats");
    store
        .upsert_document(make_document(Uuid::new_v4(), "", NFC_UNIFIED))
        .await
        .unwrap();
    store
        .upsert_document(make_document(Uuid::new_v4(), "", "unrelated text"))
        .await
        .unwrap();

    let stats = store
        .term_stats(TextTermStatsRequest {
            terms: vec![NFC_COMPAT.to_string()],
            filter: Some(ns_filter("test_ns")),
        })
        .await
        .unwrap();

    assert_eq!(stats.len(), 1);
    assert_eq!(stats[0].term, NFC_COMPAT, "the caller's term is reported as given");
    assert_eq!(stats[0].document_frequency, 1);
    assert_eq!(stats[0].document_count, 2);
}
