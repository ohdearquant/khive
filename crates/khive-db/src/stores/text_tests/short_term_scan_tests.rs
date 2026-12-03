// The short-term scan (`short_term_scan.rs`): a query whose every term is
// shorter than three characters, which the trigram tokenizer cannot index.
// Every arm runs on the trigram store, the production tokenizer.

fn short_request(query: &str, mode: TextQueryMode, top_k: u32) -> TextSearchRequest {
    TextSearchRequest {
        query: query.to_string(),
        mode,
        filter: Some(ns_filter("test_ns")),
        top_k,
        snippet_chars: 0,
    }
}

async fn seed_short(store: &Fts5TextSearch, namespace: &str, body: &str) -> Uuid {
    let id = Uuid::new_v4();
    let mut document = make_document(id, "", body);
    document.namespace = namespace.to_string();
    store.upsert_document(document).await.unwrap();
    id
}

async fn short_report(
    store: &Fts5TextSearch,
    request: TextSearchRequest,
    rows: u32,
) -> TextSearchReport {
    store
        .search_report(request, TextSearchOptions::default(), rows)
        .await
        .unwrap()
}

fn report_ids(report: &TextSearchReport) -> Vec<Uuid> {
    report.hits.iter().map(|hit| hit.subject_id).collect()
}

fn scan_of(
    rows_examined: u32,
    row_bound: u32,
    stopped_at_bound: bool,
) -> Option<khive_storage::ShortTermScan> {
    Some(khive_storage::ShortTermScan {
        rows_examined,
        row_bound,
        stopped_at_bound,
    })
}

#[tokio::test]
async fn short_term_scan_finds_terms_shorter_than_three_characters() {
    let store = setup_trigram_store("sts_short");
    let city = seed_short(&store, "test_ns", "\u{5317}\u{4EAC}\u{57CE}").await;
    let opera = seed_short(&store, "test_ns", "\u{4EAC}\u{5267}").await;
    let crowd = seed_short(&store, "test_ns", "\u{4EBA}\u{4EBA}\u{4E50}").await;

    let off = short_report(
        &store,
        short_request("\u{5317}\u{4EAC}", TextQueryMode::AnyTerm, 10),
        0,
    )
    .await;
    assert!(
        off.hits.is_empty(),
        "MATCH alone finds no row for a two-character term"
    );
    assert_eq!(off.short_term_scan, None, "a bound of 0 turns the scan off");

    let two = short_report(
        &store,
        short_request("\u{5317}\u{4EAC}", TextQueryMode::AnyTerm, 10),
        DEFAULT_SHORT_TERM_SCAN_ROWS,
    )
    .await;
    assert_eq!(report_ids(&two), vec![city]);
    assert_eq!(
        two.short_term_scan,
        scan_of(3, DEFAULT_SHORT_TERM_SCAN_ROWS, false)
    );

    let one = short_report(
        &store,
        short_request("\u{4EAC}", TextQueryMode::AnyTerm, 10),
        DEFAULT_SHORT_TERM_SCAN_ROWS,
    )
    .await;
    assert_eq!(report_ids(&one), vec![opera, city], "newest first");

    let repeated = short_report(
        &store,
        short_request("\u{4EBA}\u{4EBA}", TextQueryMode::AnyTerm, 10),
        DEFAULT_SHORT_TERM_SCAN_ROWS,
    )
    .await;
    assert_eq!(report_ids(&repeated), vec![crowd]);

    let plain_search = store
        .search(short_request("\u{5317}\u{4EAC}", TextQueryMode::Plain, 10))
        .await
        .unwrap();
    assert_eq!(
        plain_search
            .iter()
            .map(|hit| hit.subject_id)
            .collect::<Vec<_>>(),
        vec![city],
        "search runs the scan under the default bound"
    );
}

/// The bound is on rows read, not on hits: a rare term in a row older than the
/// bound is not found, and the report says the scan stopped there.
#[tokio::test]
async fn short_term_scan_bound_counts_rows_read_and_reports_the_stop() {
    let store = setup_trigram_store("sts_bound");
    let old = seed_short(&store, "test_ns", "\u{5317}\u{4EAC}\u{57CE}").await;
    for index in 0..5 {
        seed_short(&store, "test_ns", &format!("newer unrelated row {index}")).await;
    }
    let request = || short_request("\u{5317}\u{4EAC}", TextQueryMode::AnyTerm, 10);

    let bounded = short_report(&store, request(), 5).await;
    assert!(
        bounded.hits.is_empty(),
        "the matching row is older than the bound"
    );
    assert_eq!(bounded.short_term_scan, scan_of(5, 5, true));

    let reaching = short_report(&store, request(), 6).await;
    assert_eq!(report_ids(&reaching), vec![old]);
    assert_eq!(reaching.short_term_scan, scan_of(6, 6, false));
}

#[tokio::test]
async fn short_term_scan_bound_counts_rows_of_other_namespaces() {
    let store = setup_trigram_store("sts_namespaces");
    let old = seed_short(&store, "test_ns", "\u{5317}\u{4EAC}\u{57CE}").await;
    for index in 0..5 {
        seed_short(&store, "other_ns", &format!("other namespace row {index}")).await;
    }
    let request = || short_request("\u{5317}\u{4EAC}", TextQueryMode::AnyTerm, 10);

    let bounded = short_report(&store, request(), 5).await;
    assert!(bounded.hits.is_empty());
    assert_eq!(bounded.short_term_scan, scan_of(5, 5, true));

    let reaching = short_report(&store, request(), 6).await;
    assert_eq!(report_ids(&reaching), vec![old]);
}

#[tokio::test]
async fn short_term_scan_does_not_report_a_stop_when_it_fills_its_hits() {
    let store = setup_trigram_store("sts_filled");
    for index in 0..2 {
        seed_short(&store, "test_ns", &format!("older unrelated row {index}")).await;
    }
    let mut matching = Vec::new();
    for _ in 0..3 {
        matching.push(seed_short(&store, "test_ns", "\u{4EAC}\u{5267}").await);
    }

    let report = short_report(
        &store,
        short_request("\u{4EAC}", TextQueryMode::AnyTerm, 2),
        3,
    )
    .await;
    assert_eq!(report_ids(&report), vec![matching[2], matching[1]]);
    assert_eq!(
        report.short_term_scan,
        scan_of(3, 3, false),
        "older rows exist, but the scan returned every hit it was asked for"
    );
}

#[tokio::test]
async fn short_term_scan_hits_score_below_every_match_hit_and_fall_newest_first() {
    let store = setup_trigram_store("sts_scores");
    let mut ids = Vec::new();
    for _ in 0..3 {
        ids.push(seed_short(&store, "test_ns", "\u{4EAC}\u{5267}").await);
    }
    let report = short_report(
        &store,
        short_request("\u{4EAC}", TextQueryMode::AnyTerm, 10),
        DEFAULT_SHORT_TERM_SCAN_ROWS,
    )
    .await;
    assert_eq!(report_ids(&report), vec![ids[2], ids[1], ids[0]]);
    let scores: Vec<f64> = report.hits.iter().map(|hit| hit.score.to_f64()).collect();
    assert!(
        scores.iter().all(|score| *score > 0.0 && *score < 0.05),
        "{scores:?}"
    );
    assert!(
        scores.windows(2).all(|pair| pair[0] > pair[1]),
        "{scores:?}"
    );
    let ranks: Vec<u32> = report.hits.iter().map(|hit| hit.rank).collect();
    assert_eq!(ranks, vec![1, 2, 3]);
}

#[tokio::test]
async fn short_term_scan_does_not_run_for_a_query_with_a_longer_term() {
    let store = setup_trigram_store("sts_mixed");
    seed_short(&store, "test_ns", "\u{5317}\u{4EAC}").await;
    let report = short_report(
        &store,
        short_request(
            "\u{5317}\u{4EAC} \u{5929}\u{5B89}\u{95E8}",
            TextQueryMode::AnyTerm,
            10,
        ),
        DEFAULT_SHORT_TERM_SCAN_ROWS,
    )
    .await;
    assert!(
        report.hits.is_empty(),
        "the short term contributes nothing to a mixed query"
    );
    assert_eq!(report.short_term_scan, None);
}

/// unicode61 indexes short terms, so MATCH answers them and the scan does
/// not run.
#[tokio::test]
async fn short_term_scan_does_not_run_on_a_table_outside_the_trigram_tokenizer() {
    let store = setup_memory_store("sts_unicode61");
    let word = seed_short(&store, "test_ns", "tuning the kv cache").await;
    seed_short(&store, "test_ns", "tuning the kvcache").await;
    let report = short_report(
        &store,
        short_request("kv", TextQueryMode::AnyTerm, 10),
        DEFAULT_SHORT_TERM_SCAN_ROWS,
    )
    .await;
    assert_eq!(report_ids(&report), vec![word], "the word match alone");
    assert_eq!(report.short_term_scan, None);
}

/// A punctuated token is one term, as MATCH quotes it: `GB/s` is four
/// characters, so the query is not short and `GBs` is not a hit.
#[tokio::test]
async fn short_term_scan_takes_a_punctuated_token_as_one_term() {
    let store = setup_trigram_store("sts_punctuated");
    let slash = seed_short(&store, "test_ns", "900 GB/s transfer").await;
    seed_short(&store, "test_ns", "900 GBs transfer").await;
    for mode in [
        TextQueryMode::Plain,
        TextQueryMode::AnyTerm,
        TextQueryMode::Phrase,
    ] {
        let report = short_report(
            &store,
            short_request("GB/s", mode.clone(), 10),
            DEFAULT_SHORT_TERM_SCAN_ROWS,
        )
        .await;
        assert_eq!(report_ids(&report), vec![slash], "{mode:?}");
        assert_eq!(report.short_term_scan, None, "{mode:?}");
    }

    let short = short_report(
        &store,
        short_request("B/", TextQueryMode::AnyTerm, 10),
        DEFAULT_SHORT_TERM_SCAN_ROWS,
    )
    .await;
    assert_eq!(
        report_ids(&short),
        vec![slash],
        "a short punctuated token keeps its punctuation"
    );
}

#[tokio::test]
async fn short_term_scan_keeps_the_filter_in_every_gather_mode() {
    let store = setup_trigram_store("sts_modes");
    let local = seed_short(&store, "test_ns", "\u{5317}\u{4EAC}\u{57CE}").await;
    seed_short(&store, "other_ns", "\u{5317}\u{4EAC}\u{57CE}").await;
    for gather_mode in [
        TextGatherMode::Ranked,
        TextGatherMode::Unranked,
        TextGatherMode::RankWithinCap,
    ] {
        let hits = store
            .search_with_options(
                short_request("\u{5317}\u{4EAC}", TextQueryMode::AnyTerm, 10),
                TextSearchOptions {
                    gather_mode,
                    gather_limit: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(
            hits.iter().map(|hit| hit.subject_id).collect::<Vec<_>>(),
            vec![local],
            "{gather_mode:?}"
        );
    }
}

#[tokio::test]
async fn short_term_scan_combines_terms_as_the_query_mode_says() {
    let store = setup_trigram_store("sts_combine");
    let north = seed_short(&store, "test_ns", "\u{5317}\u{4EAC}").await;
    let opera = seed_short(&store, "test_ns", "\u{4EAC}\u{5267}").await;
    let both = seed_short(&store, "test_ns", "\u{5317}\u{65B9}\u{5267}").await;
    let query = "\u{5317} \u{5267}";

    let any = short_report(
        &store,
        short_request(query, TextQueryMode::AnyTerm, 10),
        DEFAULT_SHORT_TERM_SCAN_ROWS,
    )
    .await;
    assert_eq!(report_ids(&any), vec![both, opera, north]);

    let all = short_report(
        &store,
        short_request(query, TextQueryMode::Plain, 10),
        DEFAULT_SHORT_TERM_SCAN_ROWS,
    )
    .await;
    assert_eq!(report_ids(&all), vec![both]);
}

#[tokio::test]
async fn short_term_scan_matches_ascii_without_case() {
    let store = setup_trigram_store("sts_ascii");
    let id = seed_short(&store, "test_ns", "tuning the KV cache").await;
    let report = short_report(
        &store,
        short_request("kv", TextQueryMode::AnyTerm, 10),
        DEFAULT_SHORT_TERM_SCAN_ROWS,
    )
    .await;
    assert_eq!(report_ids(&report), vec![id]);
}
