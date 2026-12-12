use super::*;

#[test]
fn normalize_ranked_hits_maps_range_into_legacy_bounds() {
    let a = Uuid::new_v4();
    let b = Uuid::new_v4();
    let c = Uuid::new_v4();
    let hits = normalize_ranked_hits(vec![
        RawRankedHit {
            subject_id: a,
            raw_rank: 0.9,
            title: Some("A".to_owned()),
            snippet: None,
        },
        RawRankedHit {
            subject_id: b,
            raw_rank: 0.5,
            title: None,
            snippet: Some("mid".to_owned()),
        },
        RawRankedHit {
            subject_id: c,
            raw_rank: 0.1,
            title: None,
            snippet: None,
        },
    ]);
    assert_eq!(hits.len(), 3);
    assert_eq!(hits[0].rank, 1);
    assert_eq!(hits[1].rank, 2);
    assert_eq!(hits[2].rank, 3);
    assert_eq!(hits[0].score, DeterministicScore::from_f64(1.0));
    assert_eq!(hits[1].score, DeterministicScore::from_f64(0.525));
    assert_eq!(hits[2].score, DeterministicScore::from_f64(0.05));
}

#[test]
fn normalize_ranked_hits_scores_single_and_tied_hits_at_one() {
    let single = normalize_ranked_hits(vec![RawRankedHit {
        subject_id: Uuid::new_v4(),
        raw_rank: 0.25,
        title: None,
        snippet: None,
    }]);
    assert!((single[0].score.to_f64() - 1.0).abs() < 1e-12);

    let tied = normalize_ranked_hits(vec![
        RawRankedHit {
            subject_id: Uuid::new_v4(),
            raw_rank: 0.4,
            title: None,
            snippet: None,
        },
        RawRankedHit {
            subject_id: Uuid::new_v4(),
            raw_rank: 0.4,
            title: None,
            snippet: None,
        },
    ]);
    assert!((tied[0].score.to_f64() - 1.0).abs() < 1e-12);
    assert!((tied[1].score.to_f64() - 1.0).abs() < 1e-12);
}

#[test]
fn sanitize_query_input_folds_nfc_and_strips_nul() {
    assert_eq!(sanitize_query_input("cafe\u{301}"), "caf\u{E9}");
    assert_eq!(
        sanitize_query_input("\u{F963}\u{4EAC}\u{57CE}"),
        "\u{5317}\u{4EAC}\u{57CE}"
    );
    assert_eq!(sanitize_query_input("ab\0cd"), "abcd");
}

#[test]
fn query_binding_short_circuits_blank_queries() {
    for mode in [
        TextQueryMode::Plain,
        TextQueryMode::Phrase,
        TextQueryMode::AnyTerm,
    ] {
        assert!(QueryBinding::for_request("   \t\n ", &mode).is_none());
        assert!(QueryBinding::for_request("\0", &mode).is_none());
    }
}

#[test]
fn parse_tsquery_lexemes_extracts_quoted_stems() {
    assert_eq!(
        parse_tsquery_lexemes("'run' & 'migrat' <-> 'o''clock'"),
        vec!["run", "migrat", "o'clock"]
    );
    assert!(parse_tsquery_lexemes("").is_empty());
}

#[test]
fn snippet_projection_binds_terms_and_bounds_the_window_without_overflow() {
    let (_, _, target) = QueryBinding::for_request("can't $1", &TextQueryMode::Phrase).unwrap();
    let mut params = Vec::new();
    let terms = target.snippet_terms(0);
    let empty = target.snippet_select_sql(&terms, &0, &mut params);
    assert!(params.is_empty() && !empty.contains("d.body"));
    let max = snippet_budget(usize::MAX);
    assert!(max > 0 && max.checked_mul(2).unwrap().checked_add(2).is_some());
    let terms = target.snippet_terms(16);
    let mut params: Vec<(&(dyn ToSql + Sync), Type)> = vec![(&"filter", Type::TEXT)];
    let projection = target.snippet_select_sql(&terms, &16, &mut params);
    assert_eq!(params.len(), 5);
    assert!(projection.contains("$2") && projection.contains("$5"));
    assert!(!projection.contains("can't") && !projection.contains("$1"));
}

const CENTER: &str = "前置背景说明文字非常长用来测试摘要窗口是否正确定位中国北京城市规划方案的核心内容以及后续执行细节";

fn latin_fixture() -> String {
    format!(
        "{} Postgres connection pooler {}",
        "alpha bravo charlie delta ".repeat(25),
        "echo foxtrot golf hotel ".repeat(25)
    )
}

fn stemmed_fixture() -> String {
    format!(
        "The opening preface {} forward-only schema migration runs cleanly {}",
        "filler text here ".repeat(20),
        "trailing notes ".repeat(20)
    )
}

fn cjk_fixture() -> String {
    format!(
        "{}中国北京城市规划方案{}",
        "前置背景说明文字非常长用来测试摘要窗口是否正确定位".repeat(30),
        "后续执行细节以及跨区域轨道交通规划内容".repeat(30)
    )
}

// Run the production projection against a bound body so we can inspect
// the bytes returned by Postgres *before* the final Rust formatting.
// A title-only hit and an absent match both have no body anchor.
#[tokio::test]
async fn postgres_snippet_windows_match_whole_bodies_and_bound_wire_bytes() {
    use khive_storage::PostgresUrl;
    use TextQueryMode::{AnyTerm, Phrase, Plain};

    let Some(url) = std::env::var("KHIVE_TEST_POSTGRES_URL")
        .ok()
        .filter(|s| !s.is_empty())
    else {
        assert_ne!(
            std::env::var("KHIVE_TEST_POSTGRES_REQUIRED").as_deref(),
            Ok("1")
        );
        return;
    };
    let settings = crate::connect::settings(&PostgresUrl::parse(&url).unwrap()).unwrap();
    let client = crate::connect::connect(&settings).await.unwrap();
    let latin = latin_fixture();
    let stemmed = stemmed_fixture();
    let cjk = cjk_fixture();
    let live_latin = format!(
        "{} Postgres connection pooler runs stateless transactions {} end of document.",
        "alpha bravo charlie delta echo foxtrot ".repeat(20),
        "golf hotel india juliet kilo lima ".repeat(25)
    );
    let live_cjk = format!(
        "{}東京タワーの全文検索エンジンと日本語の索引構築手順{}末尾の補足説明。",
        "前置背景説明テキストを十分に長く並べて文字数上限の動作を検証する文章です。".repeat(20),
        "後続の運用記録と検索遅延に関する詳細な検証データを整理した内容です。".repeat(25)
    );
    let far = format!(
        "{} needle {}",
        "leading text ".repeat(10_000),
        "tail ".repeat(200)
    );
    let suffix = format!("{}終点", "前置🙂".repeat(40_000));
    let whole = format!("unpoolable {} POOL here", "filler ".repeat(80));
    let variant = format!("{} study tips", "preface ".repeat(80));
    type Case<'a> = (&'a str, &'a str, TextQueryMode, &'a [usize]);
    let entries: Vec<_> = (0..8)
        .map(|i| {
            let extra = " KV cache ".repeat(i % 3 + 1);
            format!("Rust KV systems guide {extra} document {i}")
        })
        .collect();
    let mut cases: Vec<Case<'_>> = vec![
        (&latin, "Postgres", Plain, &[1, 8, 16, 200, 1000]),
        (&whole, "pool", Plain, &[4, 20]),
        (&variant, "studies", Plain, &[20]),
        (&stemmed, "the migrations", Plain, &[32]),
        (&cjk, "北京", Plain, &[0, 1, 2, 16, 200, 1000]),
        (CENTER, "北京", Plain, &[16, 18]),
        (
            "长期基础设施建设与轨道交通方案说明",
            "北京",
            Plain,
            &[16, 18],
        ),
        (&live_latin, "Postgres", Plain, &[1, 16, 200, 1000]),
        (&live_cjk, "全文検索", Plain, &[1, 16, 200, 1000]),
        (&live_cjk, "全", Plain, &[1]),
        (
            "The quick brown fox jumps over the lazy dog.",
            "quick brown fox",
            Phrase,
            &[24],
        ),
        (
            "The quick brown fox jumps over the lazy dog.",
            "quick brown fox",
            Plain,
            &[24],
        ),
        (
            "The brown paint was quick to dry, unlike the fox.",
            "quick brown fox",
            Plain,
            &[24],
        ),
        (
            "Postgres text search works in read-only mode.",
            "read-only",
            Plain,
            &[16],
        ),
        (&far, "needle", Plain, &[0, 1, 6, 17, 101]),
        (&far, "title-only", Plain, &[16]),
        (&far, "absent", Plain, &[8]),
        (&far, "unrelated needle", AnyTerm, &[24]),
        (&suffix, "終 点", Phrase, &[1, 2, 15]),
        ("", "missing", Plain, &[16]),
    ];
    for entry in &entries {
        cases.push((entry, "KV", Plain, &[16]));
    }
    for (body, query, mode, budgets) in cases {
        let (binding, cte, target) = QueryBinding::for_request(query, &mode).unwrap();
        for &chars in budgets {
            let terms = target.snippet_terms(chars);
            let budget = snippet_budget(chars);
            let mut params: Vec<(&(dyn ToSql + Sync), Type)> =
                vec![binding.as_param(), (&body, Type::TEXT)];
            let projection = target.snippet_select_sql(&terms, &budget, &mut params);
            let sql = format!(
                "WITH q AS ({cte}) SELECT {projection}, \
                 to_tsvector('english', 'Title-only') @@ q.tsq FROM q, \
                 (VALUES ($2::text COLLATE \"C\")) AS d(body)"
            );
            let rows = client.query_typed(&sql, &params).await.unwrap();
            assert_eq!(rows.len(), 1);
            let raw: Option<String> = rows[0].get(0);
            let tsq: Option<String> = rows[0].get(1);
            let window = raw.as_deref().unwrap_or_default();
            if matches!(query, "title-only" | "absent") {
                assert_eq!(rows[0].get::<_, bool>(2), query == "title-only");
                assert!(body.starts_with(window));
            }
            assert!(window.chars().count() <= 2 * chars + 2, "{query} {chars}");
            assert!(window.len() <= 4 * (2 * chars + 2), "{query} {chars}");
            if chars == 0 {
                assert!(raw.is_none());
            }
            assert_eq!(
                target.finalize_snippet(raw, tsq.as_deref(), chars),
                target.finalize_snippet(Some(body.to_owned()), tsq.as_deref(), chars),
                "window differs from whole body for {query:?}, budget {chars}"
            );
        }
    }
}

#[test]
fn extract_snippet_respects_character_bounds_on_latin_and_cjk() {
    let latin = latin_fixture();
    for bound in [1usize, 8, 16, 200, 1000] {
        let snippet = extract_snippet(
            &latin,
            "Postgres",
            &TextQueryMode::Plain,
            &["postgr".to_owned()],
            bound,
        )
        .expect("latin snippet");
        let len = snippet.chars().count();
        assert!(
            len <= bound,
            "latin snippet length {len} exceeded bound {bound}: {snippet:?}"
        );
        assert!(len >= 1);
        if bound >= "Postgres".chars().count() {
            assert!(
                snippet.contains("Postgres"),
                "bound {bound} must retain match: {snippet:?}"
            );
        }
    }
    // Large bound does not saturate at 64 words like ts_headline MaxWords.
    let large_latin = extract_snippet(
        &latin,
        "Postgres",
        &TextQueryMode::Plain,
        &["postgr".to_owned()],
        1000,
    )
    .unwrap();
    assert!(
        large_latin.chars().count() > 900,
        "1000-char snippet on 1200+ char body should use its budget, got {}",
        large_latin.chars().count()
    );

    // Stemmed match fallback keeps matched stem visible and ignores stop words.
    let stemmed_body = stemmed_fixture();
    let stemmed_snip = extract_snippet(
        &stemmed_body,
        "the migrations",
        &TextQueryMode::Plain,
        &["migrat".to_owned()],
        32,
    )
    .unwrap();
    assert!(stemmed_snip.chars().count() <= 32, "{stemmed_snip:?}");
    assert!(stemmed_snip.contains("migration"), "{stemmed_snip:?}");

    let cjk = cjk_fixture();
    for bound in [1usize, 2, 16, 200, 1000] {
        let snippet =
            extract_snippet(&cjk, "北京", &TextQueryMode::Plain, &[], bound).expect("cjk");
        let len = snippet.chars().count();
        assert!(
            len <= bound,
            "cjk snippet length {len} exceeded bound {bound}: {snippet:?}"
        );
        assert!(len >= 1);
        if bound >= "北京".chars().count() {
            assert!(
                snippet.contains("北京"),
                "bound {bound} must retain CJK match: {snippet:?}"
            );
        }
    }
    assert_eq!(
        extract_snippet(&cjk, "北京", &TextQueryMode::Plain, &[], 0),
        None
    );
    assert_eq!(
        extract_snippet("", "北京", &TextQueryMode::Plain, &[], 16),
        None
    );
}

#[test]
fn bm25_idf_ranks_rarer_terms_higher() {
    assert!(bm25_idf(2, 100) > bm25_idf(50, 100));
    assert!(bm25_idf(0, 10) > 0.0);
}

#[test]
fn split_cjk_latin_boundaries_leaves_ascii_untouched_and_separates_mixed_runs() {
    let ascii = "khive-pack-memory 900 GB/s Postgres";
    assert!(matches!(
        split_cjk_latin_boundaries(ascii),
        Cow::Borrowed(_)
    ));
    assert_eq!(split_cjk_latin_boundaries(ascii), ascii);
    assert_eq!(
        split_cjk_latin_boundaries("東京とPostgresの連携"),
        "東京と Postgres の連携"
    );
    assert_eq!(
        split_cjk_latin_boundaries("KVキャッシュ量子化"),
        "KV キャッシュ量子化"
    );
    assert_eq!(
        split_cjk_latin_boundaries("한국어SQLite테스트"),
        "한국어 SQLite 테스트"
    );
    assert_eq!(
        split_cjk_latin_boundaries("khive-pack-memory設計"),
        "khive-pack-memory 設計"
    );
}

#[test]
fn ngram_tsvector_and_tsquery_preserve_positions_across_cjk_and_mixed_boundaries() {
    let tsv = build_ngram_tsvector("東京", "中国北京城市规划");
    assert!(tsv.contains("'東':1A"), "{tsv}");
    assert!(tsv.contains("'東京':1A"), "{tsv}");
    assert!(tsv.contains("'京':2A"), "{tsv}");
    // Body starts at 4 (gap at 3) so phrases do not bridge title -> body.
    assert!(tsv.contains("'中':4B"), "{tsv}");
    assert!(tsv.contains("'北京':6B"), "{tsv}");

    assert_eq!(
        build_ngram_tsquery("北京", &TextQueryMode::Plain).as_deref(),
        Some("('北京')")
    );
    assert_eq!(
        build_ngram_tsquery("北京城", &TextQueryMode::Plain).as_deref(),
        Some("('北京' <-> '京城')")
    );
    assert_eq!(
        build_ngram_tsquery("東京とPostgres", &TextQueryMode::Phrase).as_deref(),
        Some("'東京' <-> '京と' <2> 'postgres'")
    );
    assert_eq!(
        build_ngram_tsquery("한국어 검색 엔진", &TextQueryMode::Phrase).as_deref(),
        Some("'한국' <-> '국어' <2> '검색' <2> '엔진'")
    );
    assert_eq!(
        build_ngram_tsquery("北京 東京", &TextQueryMode::AnyTerm).as_deref(),
        Some("('北京') | ('東京')")
    );
}

#[test]
fn needs_multilingual_path_distinguishes_ascii_english_from_non_english() {
    assert!(!needs_multilingual_path("postgres connection pooler"));
    assert!(!needs_multilingual_path(
        "don\u{2019}t stop \u{2014} 900 GB/s"
    ));
    assert!(needs_multilingual_path("北京"));
    assert!(needs_multilingual_path("東京 Postgres"));
    assert!(needs_multilingual_path("한국어 검색"));
    assert!(needs_multilingual_path("bases de données"));
    assert!(needs_multilingual_path("поиск данных"));
    assert!(needs_multilingual_path("البحث النصي"));
}

#[test]
fn extract_snippet_centers_on_cjk_match_with_ellipses_inside_bound() {
    let body = CENTER;
    let snippet = extract_snippet(body, "北京", &TextQueryMode::Plain, &[], 16).expect("snippet");
    assert!(snippet.chars().count() <= 16, "{snippet}");
    assert!(snippet.contains("北京"), "{snippet}");
    assert!(snippet.starts_with("..."), "{snippet}");
    assert!(snippet.ends_with("..."), "{snippet}");
}
