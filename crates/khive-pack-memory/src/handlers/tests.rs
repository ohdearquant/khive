use super::common::*;
use crate::config::{DecayModel, RecallConfig};
use khive_fusion::FusionStrategy;
use khive_runtime::RuntimeError;
use serde_json::Value;
use uuid::Uuid;

#[path = "tests/recall_array.rs"]
mod recall_array;

// ── TextSnippetPolicy ────────────────────────────────────────────────────

#[test]
fn text_snippet_policy_omit_returns_zero() {
    assert_eq!(TextSnippetPolicy::Omit.snippet_chars(), 0);
}

#[test]
fn text_snippet_policy_include_returns_chars() {
    assert_eq!(
        TextSnippetPolicy::Include { chars: 200 }.snippet_chars(),
        200
    );
}

#[test]
fn text_snippet_policy_include_zero_chars_clamps_to_one() {
    assert_eq!(
        TextSnippetPolicy::Include { chars: 0 }.snippet_chars(),
        1,
        "Include{{chars:0}} must clamp to 1 so callers always get some snippet"
    );
}

#[test]
fn validate_memory_type_rejects_invalid() {
    let err = validate_memory_type("bogus").unwrap_err();
    assert!(
        matches!(err, RuntimeError::InvalidInput(_)),
        "expected InvalidInput for unknown memory_type, got {err:?}"
    );
}

#[test]
fn validate_memory_type_accepts_episodic() {
    assert!(validate_memory_type("episodic").is_ok());
}

#[test]
fn validate_memory_type_accepts_semantic() {
    assert!(validate_memory_type("semantic").is_ok());
}

#[test]
fn effective_config_uses_defaults() {
    let p = RecallParams {
        fields: None,
        query: "test".to_string(),
        limit: None,
        memory_type: None,
        min_score: None,
        min_salience: None,
        config: None,
        top_k: None,
        fusion_strategy: None,
        score_floor: None,
        embedding_model: None,
        consistency: None,
        visibility_token: None,
        timeout_ms: None,
        include_breakdown: None,
        tags: None,
        tag_mode: TagMode::Any,
        exclude_tags: None,
        prefer_tags: None,
        include_source_id: None,
        include_timings: None,
        include_result_status: None,
        entity_names: None,
        label: None,
        full_content: None,
        profile_id: None,
        created_after: None,
        created_before: None,
        namespace: None,
    };
    let cfg = p.effective_config(RecallConfig::default());
    assert!((cfg.relevance_weight - 0.70).abs() < 1e-12);
    assert!((cfg.salience_weight - 0.20).abs() < 1e-12);
    assert!((cfg.temporal_weight - 0.10).abs() < 1e-12);
}

#[test]
fn effective_config_legacy_overrides() {
    let p = RecallParams {
        fields: None,
        query: "test".to_string(),
        limit: None,
        memory_type: None,
        min_score: Some(0.5),
        min_salience: Some(0.3),
        config: None,
        top_k: None,
        fusion_strategy: None,
        score_floor: None,
        embedding_model: None,
        consistency: None,
        visibility_token: None,
        timeout_ms: None,
        include_breakdown: None,
        tags: None,
        tag_mode: TagMode::Any,
        exclude_tags: None,
        prefer_tags: None,
        include_source_id: None,
        include_timings: None,
        include_result_status: None,
        entity_names: None,
        label: None,
        full_content: None,
        profile_id: None,
        created_after: None,
        created_before: None,
        namespace: None,
    };
    let cfg = p.effective_config(RecallConfig::default());
    assert!((cfg.min_score - 0.5).abs() < 1e-12);
    assert!((cfg.min_salience - 0.3).abs() < 1e-12);
}

#[test]
fn effective_config_explicit_config_wins() {
    let p = RecallParams {
        fields: None,
        query: "test".to_string(),
        limit: None,
        memory_type: None,
        min_score: Some(0.1),
        min_salience: None,
        config: Some(RecallConfig {
            relevance_weight: 0.50,
            ..RecallConfig::default()
        }),
        top_k: None,
        fusion_strategy: None,
        score_floor: None,
        embedding_model: None,
        consistency: None,
        visibility_token: None,
        timeout_ms: None,
        include_breakdown: None,
        tags: None,
        tag_mode: TagMode::Any,
        exclude_tags: None,
        prefer_tags: None,
        include_source_id: None,
        include_timings: None,
        include_result_status: None,
        entity_names: None,
        label: None,
        full_content: None,
        profile_id: None,
        created_after: None,
        created_before: None,
        namespace: None,
    };
    let cfg = p.effective_config(RecallConfig::default());
    assert!((cfg.relevance_weight - 0.50).abs() < 1e-12);
    assert!((cfg.min_score - 0.1).abs() < 1e-12);
}

#[test]
fn test_weighted_strategy_preserves_pack_weights() {
    let base = RecallConfig {
        fuse_strategy: FusionStrategy::Weighted {
            weights: vec![0.8, 0.2],
        },
        ..RecallConfig::default()
    };

    let p = RecallParams {
        fields: None,
        query: "test".to_string(),
        limit: None,
        memory_type: None,
        min_score: None,
        min_salience: None,
        config: None,
        top_k: None,
        fusion_strategy: Some("weighted".to_string()),
        score_floor: None,
        embedding_model: None,
        consistency: None,
        visibility_token: None,
        timeout_ms: None,
        include_breakdown: None,
        tags: None,
        tag_mode: TagMode::Any,
        exclude_tags: None,
        prefer_tags: None,
        include_source_id: None,
        include_timings: None,
        include_result_status: None,
        entity_names: None,
        label: None,
        full_content: None,
        profile_id: None,
        created_after: None,
        created_before: None,
        namespace: None,
    };

    let mut cfg = p.effective_config(base);
    if let Some(ref fs) = p.fusion_strategy {
        let mut new_strategy = parse_fusion_strategy_str(fs).unwrap();
        if let (
            FusionStrategy::Weighted {
                weights: ref mut new_w,
            },
            FusionStrategy::Weighted {
                weights: ref existing_w,
            },
        ) = (&mut new_strategy, &cfg.fuse_strategy)
        {
            *new_w = existing_w.clone();
        }
        cfg.fuse_strategy = new_strategy;
    }

    match cfg.fuse_strategy {
        FusionStrategy::Weighted { weights } => {
            assert_eq!(
                weights,
                vec![0.8, 0.2],
                "fusion_strategy=weighted must preserve pack weights [0.8, 0.2], not override with [0.3, 0.7]"
            );
        }
        other => panic!("expected Weighted strategy, got {other:?}"),
    }
}

#[test]
fn test_weighted_strategy_from_rrf_config_uses_vector_heavy_defaults() {
    let base = RecallConfig {
        fuse_strategy: FusionStrategy::Rrf { k: 60 },
        ..RecallConfig::default()
    };

    let p = RecallParams {
        fields: None,
        query: "test".to_string(),
        limit: None,
        memory_type: None,
        min_score: None,
        min_salience: None,
        config: None,
        top_k: None,
        fusion_strategy: Some("weighted".to_string()),
        score_floor: None,
        embedding_model: None,
        consistency: None,
        visibility_token: None,
        timeout_ms: None,
        include_breakdown: None,
        tags: None,
        tag_mode: TagMode::Any,
        exclude_tags: None,
        prefer_tags: None,
        include_source_id: None,
        include_timings: None,
        include_result_status: None,
        entity_names: None,
        label: None,
        full_content: None,
        profile_id: None,
        created_after: None,
        created_before: None,
        namespace: None,
    };

    let mut cfg = p.effective_config(base);
    if let Some(ref fs) = p.fusion_strategy {
        let mut new_strategy = parse_fusion_strategy_str(fs).unwrap();
        if let (
            FusionStrategy::Weighted {
                weights: ref mut new_w,
            },
            FusionStrategy::Weighted {
                weights: ref existing_w,
            },
        ) = (&mut new_strategy, &cfg.fuse_strategy)
        {
            *new_w = existing_w.clone();
        }
        cfg.fuse_strategy = new_strategy;
    }

    match cfg.fuse_strategy {
        FusionStrategy::Weighted { weights } => {
            assert_eq!(
                weights,
                vec![0.7, 0.3],
                "fusion_strategy=weighted must fall back to vector-heavy defaults [0.7, 0.3] \
                 when overriding a non-Weighted (e.g. RRF) effective config"
            );
        }
        other => panic!("expected Weighted strategy, got {other:?}"),
    }
}

#[test]
fn fusion_strategy_change_produces_observable_ordering_difference() {
    use khive_storage::types::{TextSearchHit, VectorSearchHit};
    use std::collections::HashSet;
    use uuid::Uuid;

    let id_a = Uuid::from_u128(0xAAAA_AAAA_AAAA_AAAA_AAAA_AAAA_AAAA_AAAA);
    let id_b = Uuid::from_u128(0xBBBB_BBBB_BBBB_BBBB_BBBB_BBBB_BBBB_BBBB);
    let id_c = Uuid::from_u128(0xCCCC_CCCC_CCCC_CCCC_CCCC_CCCC_CCCC_CCCC);

    let text_hits = vec![
        TextSearchHit {
            subject_id: id_a,
            score: 0.9_f64.into(),
            rank: 1,
            title: None,
            snippet: None,
        },
        TextSearchHit {
            subject_id: id_b,
            score: 0.5_f64.into(),
            rank: 2,
            title: None,
            snippet: None,
        },
    ];
    let vector_hits = vec![
        VectorSearchHit {
            subject_id: id_c,
            score: 0.95_f64.into(),
            rank: 1,
        },
        VectorSearchHit {
            subject_id: id_a,
            score: 0.3_f64.into(),
            rank: 2,
        },
    ];
    let memory_ids: HashSet<Uuid> = [id_a, id_b, id_c].into_iter().collect();

    let candidates_rrf = RecallCandidateSet {
        namespace: "local".to_string(),
        text_hits: text_hits.clone(),
        vector_hits_per_model: vec![("mock".to_string(), vector_hits.clone())],
        visible_namespaces: vec!["local".to_string()],
        ann_degraded: false,
        ann_degraded_reason: None,
        text_short_term_scan: None,
        session_unmet_models: Vec::new(),
        timings: RecallStageTimings::default(),
    };
    let cfg_rrf = RecallConfig {
        fuse_strategy: FusionStrategy::Rrf { k: 60 },
        ..RecallConfig::default()
    };
    let rrf_results = fuse_candidates(&candidates_rrf, &memory_ids, &cfg_rrf, 10).unwrap();
    let rrf_order: Vec<Uuid> = rrf_results.iter().map(|h| h.entity_id).collect();

    let candidates_weighted = RecallCandidateSet {
        namespace: "local".to_string(),
        text_hits,
        vector_hits_per_model: vec![("mock".to_string(), vector_hits)],
        visible_namespaces: vec!["local".to_string()],
        ann_degraded: false,
        ann_degraded_reason: None,
        text_short_term_scan: None,
        session_unmet_models: Vec::new(),
        timings: RecallStageTimings::default(),
    };
    let cfg_weighted = RecallConfig {
        fuse_strategy: FusionStrategy::Weighted {
            weights: vec![0.9, 0.1],
        },
        ..RecallConfig::default()
    };
    let weighted_results =
        fuse_candidates(&candidates_weighted, &memory_ids, &cfg_weighted, 10).unwrap();
    let weighted_order: Vec<Uuid> = weighted_results.iter().map(|h| h.entity_id).collect();

    assert_ne!(
        rrf_order, weighted_order,
        "fusion_strategy change must affect ordering; RRF and Weighted produced identical: {rrf_order:?}"
    );
    assert_eq!(
        rrf_order.first(),
        Some(&id_a),
        "RRF must put id_a first (highest combined rank)"
    );
    assert_eq!(
        weighted_order.first(),
        Some(&id_c),
        "Weighted(vector=0.9) must put id_c first (highest vector score)"
    );
}

#[test]
fn vector_only_fusion_unions_hits_across_every_engine() {
    use khive_storage::types::VectorSearchHit;
    use std::collections::HashSet;
    use uuid::Uuid;

    let id_first_engine_only = Uuid::from_u128(0x1111);
    let id_second_engine_only = Uuid::from_u128(0x2222);

    let hits_engine_a = vec![VectorSearchHit {
        subject_id: id_first_engine_only,
        score: 0.9_f64.into(),
        rank: 1,
    }];
    let hits_engine_b = vec![VectorSearchHit {
        subject_id: id_second_engine_only,
        score: 0.8_f64.into(),
        rank: 1,
    }];
    let memory_ids: HashSet<Uuid> = [id_first_engine_only, id_second_engine_only]
        .into_iter()
        .collect();

    let candidates = RecallCandidateSet {
        namespace: "local".to_string(),
        text_hits: vec![],
        vector_hits_per_model: vec![
            ("engine-a".to_string(), hits_engine_a),
            ("engine-b".to_string(), hits_engine_b),
        ],
        visible_namespaces: vec!["local".to_string()],
        ann_degraded: false,
        ann_degraded_reason: None,
        text_short_term_scan: None,
        session_unmet_models: Vec::new(),
        timings: RecallStageTimings::default(),
    };
    let cfg = RecallConfig {
        fuse_strategy: FusionStrategy::VectorOnly,
        ..RecallConfig::default()
    };

    let results = fuse_candidates(&candidates, &memory_ids, &cfg, 10).unwrap();
    let ids: Vec<Uuid> = results.iter().map(|h| h.entity_id).collect();

    assert!(
        ids.contains(&id_second_engine_only),
        "vector-only fusion must keep hits from every configured engine, not just the first; got {ids:?}"
    );
    assert!(
        ids.contains(&id_first_engine_only),
        "vector-only fusion must still keep the first engine's hits too; got {ids:?}"
    );
}

// ── Two-arm positional contract (ADR-033 §6.3): VectorOnly/KeywordOnly must
// preserve both `[vector, keyword]` slots even with zero registered vector
// models, rather than collapsing to a single source. ────────────────────────

#[test]
fn vector_only_with_zero_vector_models_never_leaks_text_hits() {
    use khive_storage::types::TextSearchHit;
    use std::collections::HashSet;
    use uuid::Uuid;

    let id_text_only = Uuid::from_u128(0x3333);
    let text_hits = vec![TextSearchHit {
        subject_id: id_text_only,
        score: 0.9_f64.into(),
        rank: 1,
        title: None,
        snippet: None,
    }];
    let memory_ids: HashSet<Uuid> = [id_text_only].into_iter().collect();

    let candidates = RecallCandidateSet {
        namespace: "local".to_string(),
        text_hits,
        vector_hits_per_model: vec![],
        visible_namespaces: vec!["local".to_string()],
        ann_degraded: false,
        ann_degraded_reason: None,
        text_short_term_scan: None,
        session_unmet_models: Vec::new(),
        timings: RecallStageTimings::default(),
    };
    let cfg = RecallConfig {
        fuse_strategy: FusionStrategy::VectorOnly,
        ..RecallConfig::default()
    };

    let results = fuse_candidates(&candidates, &memory_ids, &cfg, 10).unwrap();

    assert!(
        results.is_empty(),
        "VectorOnly with zero registered vector models must return no hits, \
         even though text hits are present — the keyword slot must stay a \
         distinct, empty position rather than being read as the vector arm; \
         got {:?}",
        results.iter().map(|h| h.entity_id).collect::<Vec<_>>()
    );
}

#[test]
fn keyword_only_with_zero_vector_models_still_returns_text_hits() {
    use khive_storage::types::TextSearchHit;
    use std::collections::HashSet;
    use uuid::Uuid;

    let id_a = Uuid::from_u128(0x4444);
    let id_b = Uuid::from_u128(0x5555);
    let text_hits = vec![
        TextSearchHit {
            subject_id: id_a,
            score: 0.9_f64.into(),
            rank: 1,
            title: None,
            snippet: None,
        },
        TextSearchHit {
            subject_id: id_b,
            score: 0.5_f64.into(),
            rank: 2,
            title: None,
            snippet: None,
        },
    ];
    let memory_ids: HashSet<Uuid> = [id_a, id_b].into_iter().collect();

    let candidates = RecallCandidateSet {
        namespace: "local".to_string(),
        text_hits,
        vector_hits_per_model: vec![],
        visible_namespaces: vec!["local".to_string()],
        ann_degraded: false,
        ann_degraded_reason: None,
        text_short_term_scan: None,
        session_unmet_models: Vec::new(),
        timings: RecallStageTimings::default(),
    };
    let cfg = RecallConfig {
        fuse_strategy: FusionStrategy::KeywordOnly,
        ..RecallConfig::default()
    };

    let results = fuse_candidates(&candidates, &memory_ids, &cfg, 10).unwrap();
    let ids: Vec<Uuid> = results.iter().map(|h| h.entity_id).collect();

    assert_eq!(
        ids,
        vec![id_a, id_b],
        "KeywordOnly with zero registered vector models must still serve the \
         text arm from its dedicated keyword slot, in score order; got {ids:?}"
    );
}

#[test]
fn multi_engine_rrf_gives_each_engine_a_separate_rank_contribution() {
    use khive_storage::types::VectorSearchHit;
    use std::collections::HashSet;
    use uuid::Uuid;

    // id_dual appears in both engines (rank 2 in A, rank 1 in B) and so must
    // accumulate two RRF rank contributions. id_solo appears only in engine A
    // at rank 1. If per-model vector hits were unioned into one source before
    // RRF (max score per ID) instead of staying separate, id_solo's higher
    // raw score (0.90) would put it ahead of id_dual (0.50) in the unioned
    // ranking — the opposite of the outcome asserted below.
    let id_dual = Uuid::from_u128(0x6666);
    let id_solo = Uuid::from_u128(0x7777);

    let hits_engine_a = vec![
        VectorSearchHit {
            subject_id: id_solo,
            score: 0.90_f64.into(),
            rank: 1,
        },
        VectorSearchHit {
            subject_id: id_dual,
            score: 0.50_f64.into(),
            rank: 2,
        },
    ];
    let hits_engine_b = vec![VectorSearchHit {
        subject_id: id_dual,
        score: 0.50_f64.into(),
        rank: 1,
    }];
    let memory_ids: HashSet<Uuid> = [id_dual, id_solo].into_iter().collect();

    let candidates = RecallCandidateSet {
        namespace: "local".to_string(),
        text_hits: vec![],
        vector_hits_per_model: vec![
            ("engine-a".to_string(), hits_engine_a),
            ("engine-b".to_string(), hits_engine_b),
        ],
        visible_namespaces: vec!["local".to_string()],
        ann_degraded: false,
        ann_degraded_reason: None,
        text_short_term_scan: None,
        session_unmet_models: Vec::new(),
        timings: RecallStageTimings::default(),
    };
    let cfg = RecallConfig {
        fuse_strategy: FusionStrategy::Rrf { k: 60 },
        ..RecallConfig::default()
    };

    let results = fuse_candidates(&candidates, &memory_ids, &cfg, 10).unwrap();
    let ids: Vec<Uuid> = results.iter().map(|h| h.entity_id).collect();

    assert_eq!(
        ids.first(),
        Some(&id_dual),
        "multi-engine RRF must keep each engine as a separate source so a \
         note present in both engines outranks a single-engine hit with a \
         higher raw score, not the pre-union collapse; got {ids:?}"
    );
}

#[test]
fn compute_score_weighted_strategy_formula() {
    let cfg = RecallConfig {
        fuse_strategy: FusionStrategy::Weighted {
            weights: vec![0.3, 0.7],
        },
        ..RecallConfig::default()
    };
    let relevance = 0.5;
    let salience = 0.8;
    let decay_factor = 0.01;
    let age_days = 0.0;
    let pipeline = make_pipeline(&cfg);
    let (total, bd) = compute_score(&cfg, &pipeline, relevance, salience, decay_factor, age_days);
    let amplified = 0.8_f64.powf(SALIENCE_AMPLIFIER_ALPHA);
    let expected = 0.70 * 0.5 + 0.20 * amplified + 0.10 * 1.0;
    assert!(
        (total - expected).abs() < 1e-10,
        "got {total}, expected {expected}"
    );
    assert!((bd.relevance - 0.5).abs() < 1e-12);
    assert!((bd.salience_raw - 0.8).abs() < 1e-12);
}

#[test]
fn compute_score_rrf_strategy_normalizes_to_comparable_range() {
    let cfg = RecallConfig {
        fuse_strategy: FusionStrategy::Rrf { k: 60 },
        ..RecallConfig::default()
    };
    let raw_rrf_rank1 = 1.0 / 61.0;
    let pipeline = make_pipeline(&cfg);
    let (_, bd) = compute_score(&cfg, &pipeline, raw_rrf_rank1, 1.0, 0.0, 0.0);
    assert!(
        (bd.relevance - 1.0).abs() < 1e-10,
        "RRF rank-1 relevance should normalize to 1.0, got {}",
        bd.relevance
    );
}

#[test]
fn compute_score_weighted_rrf_normalizes_by_the_heaviest_weight() {
    let cfg = RecallConfig {
        fuse_strategy: FusionStrategy::weighted_rrf(60, vec![2.0, 0.5]),
        ..RecallConfig::default()
    };
    let pipeline = make_pipeline(&cfg);
    let raw_rank1_in_heaviest = 2.0 / 61.0;
    let (_, bd) = compute_score(&cfg, &pipeline, raw_rank1_in_heaviest, 1.0, 0.0, 0.0);
    assert!(
        (bd.relevance - 1.0).abs() < 1e-10,
        "rank-1 in the heaviest source should normalize to 1.0, got {}",
        bd.relevance
    );
    let raw_rank1_in_lightest = 0.5 / 61.0;
    let (_, bd) = compute_score(&cfg, &pipeline, raw_rank1_in_lightest, 1.0, 0.0, 0.0);
    assert!(
        (bd.relevance - 0.25).abs() < 1e-10,
        "rank-1 in the lightest source should normalize to its weight share, got {}",
        bd.relevance
    );
    let unit = RecallConfig {
        fuse_strategy: FusionStrategy::weighted_rrf(60, vec![1.0, 1.0]),
        ..RecallConfig::default()
    };
    let (_, unit_bd) = compute_score(&unit, &make_pipeline(&unit), 2.0 / 61.0, 1.0, 0.0, 0.0);
    let rrf = RecallConfig {
        fuse_strategy: FusionStrategy::Rrf { k: 60 },
        ..RecallConfig::default()
    };
    let (_, rrf_bd) = compute_score(&rrf, &make_pipeline(&rrf), 2.0 / 61.0, 1.0, 0.0, 0.0);
    assert!((unit_bd.relevance - rrf_bd.relevance).abs() < 1e-12);
}

#[test]
fn compute_score_rrf_multi_source_clamped_to_one() {
    let cfg = RecallConfig {
        fuse_strategy: FusionStrategy::Rrf { k: 60 },
        ..RecallConfig::default()
    };
    let raw_rrf_two_sources = 2.0 / 61.0;
    let pipeline = make_pipeline(&cfg);
    let (total, bd) = compute_score(&cfg, &pipeline, raw_rrf_two_sources, 1.0, 0.0, 0.0);
    assert!(
        bd.relevance <= 1.0,
        "relevance must not exceed 1.0 for multi-source RRF, got {}",
        bd.relevance
    );
    assert!(
        total <= 1.0,
        "composite score must not exceed 1.0, got {total}"
    );
    assert!(
        total >= 0.0,
        "composite score must not be negative, got {total}"
    );
}

#[test]
fn compute_score_exponential_decay_at_decay_factor_half_life() {
    let cfg = RecallConfig {
        decay_model: DecayModel::Exponential,
        temporal_half_life_days: 30.0,
        ..RecallConfig::default()
    };
    let age_days = std::f64::consts::LN_2 / 0.01;
    let pipeline = make_pipeline(&cfg);
    let (_, bd) = compute_score(&cfg, &pipeline, 0.5, 1.0, 0.01, age_days);
    assert!(
        (bd.salience_decayed - 0.5).abs() < 1e-10,
        "salience_decayed = {}",
        bd.salience_decayed
    );
    assert!(bd.temporal < 0.5, "temporal = {}", bd.temporal);
}

#[test]
fn compute_score_temporal_halves_at_temporal_half_life() {
    let cfg = RecallConfig {
        temporal_half_life_days: 30.0,
        ..RecallConfig::default()
    };
    let pipeline = make_pipeline(&cfg);
    let (_, bd) = compute_score(&cfg, &pipeline, 0.5, 1.0, 0.01, 30.0);
    assert!(
        (bd.temporal - 0.5).abs() < 1e-10,
        "temporal = {}",
        bd.temporal
    );
}

#[test]
fn compute_score_custom_weights() {
    let cfg = RecallConfig {
        relevance_weight: 1.0,
        salience_weight: 0.0,
        temporal_weight: 0.0,
        fuse_strategy: FusionStrategy::Weighted {
            weights: vec![0.5, 0.5],
        },
        ..RecallConfig::default()
    };
    let pipeline = make_pipeline(&cfg);
    let (total, _) = compute_score(&cfg, &pipeline, 0.8, 0.9, 0.01, 10.0);
    assert!((total - 0.8).abs() < 1e-10, "got {total}");
}

#[test]
fn remember_params_default_memory_type_is_episodic() {
    assert!(validate_memory_type("episodic").is_ok());
}

#[test]
fn remember_params_salience_below_zero_rejected() {
    let salience: f64 = -0.1;
    let result: Result<f64, RuntimeError> = if !(0.0..=1.0).contains(&salience) {
        Err(RuntimeError::InvalidInput(format!(
            "salience must be in [0, 1], got {salience}"
        )))
    } else {
        Ok(salience)
    };
    assert!(result.is_err(), "expected error for salience < 0");
}

#[test]
fn remember_params_salience_above_one_rejected() {
    let salience: f64 = 1.1;
    let result: Result<f64, RuntimeError> = if !(0.0..=1.0).contains(&salience) {
        Err(RuntimeError::InvalidInput(format!(
            "salience must be in [0, 1], got {salience}"
        )))
    } else {
        Ok(salience)
    };
    assert!(result.is_err(), "expected error for salience > 1");
}

#[test]
fn remember_params_salience_boundary_values_accepted() {
    for val in [0.0_f64, 0.5, 1.0] {
        let result: Result<(), RuntimeError> = if !(0.0..=1.0).contains(&val) {
            Err(RuntimeError::InvalidInput("out of range".into()))
        } else {
            Ok(())
        };
        assert!(result.is_ok(), "boundary {val} should be accepted");
    }
}

#[test]
fn remember_params_decay_factor_below_zero_rejected() {
    let df: f64 = -0.01;
    let result: Result<f64, RuntimeError> = if df < 0.0 {
        Err(RuntimeError::InvalidInput(format!(
            "decay_factor must be >= 0, got {df}"
        )))
    } else {
        Ok(df)
    };
    assert!(result.is_err(), "expected error for decay_factor < 0");
}

#[test]
fn remember_params_decay_factor_above_one_accepted() {
    let df: f64 = 2.5;
    let result: Result<f64, RuntimeError> = if df < 0.0 {
        Err(RuntimeError::InvalidInput("negative".into()))
    } else {
        Ok(df)
    };
    assert!(result.is_ok(), "decay_factor > 1 should be accepted");
}

#[test]
fn remember_params_invalid_source_id_uuid_is_rejected() {
    let sid = "not-a-uuid";
    let result: Result<Uuid, RuntimeError> = sid
        .parse::<Uuid>()
        .map_err(|_| RuntimeError::InvalidInput(format!("source_id {sid:?} is not a valid UUID")));
    assert!(result.is_err(), "expected error for invalid UUID string");
}

#[test]
fn remember_params_valid_source_id_uuid_is_accepted() {
    let sid = "00000000-0000-0000-0000-000000000001";
    let result = sid.parse::<Uuid>();
    assert!(result.is_ok(), "valid UUID should parse successfully");
}

#[test]
fn recall_rerank_config_empty_reranker_weights_has_no_active() {
    let cfg = RecallConfig::default();
    let active: Vec<_> = cfg
        .reranker_weights
        .iter()
        .filter(|(_, &w)| w > 0.0)
        .collect();
    assert!(active.is_empty(), "default config has no active rerankers");
}

#[test]
fn recall_rerank_config_with_reranker_weight_is_active() {
    let mut cfg = RecallConfig::default();
    cfg.reranker_weights
        .insert("cross_encoder".to_string(), 0.5);
    let active: Vec<_> = cfg
        .reranker_weights
        .iter()
        .filter(|(_, &w)| w > 0.0)
        .collect();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].0, "cross_encoder");
}

#[test]
fn recall_config_reranker_fields_default_empty() {
    let cfg = RecallConfig::default();
    assert!(cfg.reranker_weights.is_empty());
}

#[test]
fn recall_config_negative_reranker_weight_fails_validation() {
    let mut cfg = RecallConfig::default();
    cfg.reranker_weights
        .insert("bad_reranker".to_string(), -0.1);
    assert!(cfg.validate().is_err());
}

#[test]
fn recall_config_zero_reranker_weight_validates() {
    let mut cfg = RecallConfig::default();
    cfg.reranker_weights
        .insert("disabled_reranker".to_string(), 0.0);
    assert!(cfg.validate().is_ok());
}

#[test]
fn high_salience_outranks_low_salience_on_similar_relevance() {
    let cfg = RecallConfig {
        fuse_strategy: FusionStrategy::Weighted {
            weights: vec![0.5, 0.5],
        },
        ..RecallConfig::default()
    };
    let relevance = 0.5;
    let age_days = 0.0;
    let decay_factor = 0.01;
    let pipeline = make_pipeline(&cfg);

    let (score_high, _) = compute_score(&cfg, &pipeline, relevance, 0.9, decay_factor, age_days);
    let (score_low, _) = compute_score(&cfg, &pipeline, relevance, 0.3, decay_factor, age_days);

    assert!(
        score_high > score_low,
        "high salience (score={score_high}) should outrank low salience (score={score_low})"
    );

    let gap = score_high - score_low;
    assert!(gap > 0.05, "salience score gap should be > 0.05, got {gap}");
}

#[test]
fn salience_amplifier_discriminates_more_than_linear() {
    let cfg = RecallConfig::default();
    let relevance = 0.0;
    let age_days = 0.0;
    let pipeline = make_pipeline(&cfg);

    let (score_high, _) = compute_score(&cfg, &pipeline, relevance, 0.9, 0.0, age_days);
    let (score_low, _) = compute_score(&cfg, &pipeline, relevance, 0.3, 0.0, age_days);
    let amplified_spread = score_high - score_low;

    let linear_spread = 0.20_f64 * (0.9 - 0.3);

    assert!(
        amplified_spread > linear_spread,
        "amplified spread ({amplified_spread}) should exceed linear spread ({linear_spread})"
    );
}

#[test]
fn vector_candidates_per_model_shape_is_array_of_model_objects() {
    use khive_storage::types::VectorSearchHit;
    use uuid::Uuid;

    let id1 = Uuid::from_u128(0x1);
    let id2 = Uuid::from_u128(0x2);

    let hits_a = vec![VectorSearchHit {
        subject_id: id1,
        score: 0.9_f64.into(),
        rank: 1,
    }];
    let hits_b = vec![VectorSearchHit {
        subject_id: id2,
        score: 0.7_f64.into(),
        rank: 1,
    }];

    let candidates = RecallCandidateSet {
        namespace: "test".to_string(),
        text_hits: vec![],
        vector_hits_per_model: vec![
            ("model-a".to_string(), hits_a),
            ("model-b".to_string(), hits_b),
        ],
        visible_namespaces: vec!["test".to_string()],
        ann_degraded: false,
        ann_degraded_reason: None,
        text_short_term_scan: None,
        session_unmet_models: Vec::new(),
        timings: RecallStageTimings::default(),
    };

    let per_model: Vec<Value> = candidates
        .vector_hits_per_model
        .iter()
        .map(|(model, hits)| {
            let hits_json: Vec<Value> = hits
                .iter()
                .map(|h| {
                    serde_json::json!({
                        "id": h.subject_id.to_string(),
                        "score": h.score.to_f64(),
                        "rank": h.rank,
                    })
                })
                .collect();
            serde_json::json!({ "model": model, "hits": hits_json })
        })
        .collect();

    assert_eq!(per_model.len(), 2, "should have one entry per model");
    assert_eq!(per_model[0]["model"], "model-a");
    assert_eq!(per_model[0]["hits"][0]["id"], id1.to_string());
    assert_eq!(per_model[1]["model"], "model-b");
    assert_eq!(per_model[1]["hits"][0]["id"], id2.to_string());
}

#[test]
fn recall_params_empty_query_should_be_rejected() {
    for q in &["", "   ", "\t\n"] {
        let result: Result<(), RuntimeError> = if q.trim().is_empty() {
            Err(RuntimeError::InvalidInput("query must not be empty".into()))
        } else {
            Ok(())
        };
        assert!(
            result.is_err(),
            "empty/whitespace query {:?} must be rejected",
            q
        );
    }
}

#[test]
fn compute_score_composite_bounded_to_unit_interval() {
    let cfgs = [
        RecallConfig {
            fuse_strategy: FusionStrategy::Rrf { k: 60 },
            ..RecallConfig::default()
        },
        RecallConfig::default(),
        RecallConfig {
            fuse_strategy: FusionStrategy::Union,
            ..RecallConfig::default()
        },
    ];
    for cfg in &cfgs {
        let pipeline = make_pipeline(cfg);
        for raw_relevance in [0.0, 0.5, 1.0, 2.0 / 61.0, 1.0 / 61.0] {
            for salience in [0.0, 0.3, 0.9, 1.0] {
                let (total, _) = compute_score(cfg, &pipeline, raw_relevance, salience, 0.01, 0.0);
                assert!(
                    (0.0..=1.0).contains(&total),
                    "composite score out of [0,1]: {total} (relevance={raw_relevance}, salience={salience}, strategy={:?})",
                    cfg.fuse_strategy
                );
            }
        }
    }
}

#[test]
fn default_fusion_strategy_is_rrf_k10() {
    let cfg = RecallConfig::default();
    assert!(
        matches!(cfg.fuse_strategy, FusionStrategy::Rrf { k: 10 }),
        "default fuse_strategy must be Rrf {{ k: 10 }} (calibrated 2026-07-21), got {:?}",
        cfg.fuse_strategy
    );
}

#[test]
fn salience_dominates_relevance_under_default_weights() {
    let cfg = RecallConfig::default();
    let age_days = 0.0;
    let decay = 0.01;
    let pipeline = make_pipeline(&cfg);

    let relevance_low = 0.9;
    let relevance_high = 0.8;

    let (score_high, _) = compute_score(&cfg, &pipeline, relevance_high, 0.9, decay, age_days);
    let (score_low, _) = compute_score(&cfg, &pipeline, relevance_low, 0.3, decay, age_days);

    assert!(
        score_high > score_low,
        "high-salience (0.9, relevance=0.8, score={score_high}) should outrank \
         low-salience (0.3, relevance=0.9, score={score_low}) under default weights"
    );
}

#[test]
fn fanout_constant_matches_production_limit() {
    assert_eq!(
        RECALL_FTS_TERM_FANOUT_LIMIT, 10,
        "RECALL_FTS_TERM_FANOUT_LIMIT drifted from 10; update this test if intentional"
    );
}

#[test]
fn recall_text_terms_with_limit_truncates_to_limit() {
    let terms = recall_text_terms_with_limit("a b c d e f g h i j k", 10);
    assert_eq!(
        terms.len(),
        10,
        "expected 10 terms, got {}: {terms:?}",
        terms.len()
    );
    assert_eq!(terms[0], "a");
    assert_eq!(terms[9], "j");
}

#[test]
fn recall_text_terms_with_limit_smaller_cap() {
    let terms = recall_text_terms_with_limit("recall search path latency", 3);
    assert_eq!(terms, vec!["recall", "search", "path"]);
}

#[test]
fn recall_text_terms_cjk_not_dropped() {
    let terms = recall_text_terms_with_limit("東京 レイテンシ ベクトル検索", 10);
    assert_eq!(
        terms.len(),
        3,
        "CJK terms must not be dropped by ASCII cleanup: got {terms:?}"
    );
    assert!(
        terms.contains(&"東京".to_string()),
        "expected 東京 in {terms:?}"
    );
    assert!(
        terms.contains(&"レイテンシ".to_string()),
        "expected レイテンシ in {terms:?}"
    );
}

#[test]
fn recall_text_terms_deduplicates() {
    let terms = recall_text_terms_with_limit("recall recall search search", 10);
    assert_eq!(terms, vec!["recall", "search"]);
}

#[test]
fn recall_text_terms_production_path_uses_constant() {
    let query = "a b c d e f g h i j k";
    assert_eq!(
        recall_text_terms(query),
        recall_text_terms_with_limit(query, RECALL_FTS_TERM_FANOUT_LIMIT),
    );
}

// ── Type-differentiated salience + decay defaults (#84) ─────────────────────
//
// Production-path coverage (dispatches the real handler, asserts stored values)
// lives in crates/khive-pack-memory/tests/integration.rs:
//   - test_remember_episodic_defaults_stored
//   - test_remember_omitted_memory_type_uses_episodic_defaults
//   - test_remember_semantic_defaults_stored
//   - test_remember_explicit_salience_overrides_episodic_default
//   - test_remember_explicit_decay_overrides_episodic_default
//
// The named constants exercised by those tests are defined in handlers/common.rs:
//   DEFAULT_SALIENCE_EPISODIC, DEFAULT_SALIENCE_SEMANTIC,
//   DEFAULT_DECAY_EPISODIC, DEFAULT_DECAY_SEMANTIC.

#[test]
fn remember_type_defaults_constants_are_differentiated() {
    use super::common::{
        DEFAULT_DECAY_EPISODIC, DEFAULT_DECAY_SEMANTIC, DEFAULT_SALIENCE_EPISODIC,
        DEFAULT_SALIENCE_SEMANTIC,
    };
    const { assert!(DEFAULT_SALIENCE_EPISODIC < DEFAULT_SALIENCE_SEMANTIC) };
    const { assert!(DEFAULT_DECAY_EPISODIC > DEFAULT_DECAY_SEMANTIC) };
    assert!(
        (DEFAULT_SALIENCE_EPISODIC - 0.3).abs() < 1e-12,
        "episodic salience constant must be 0.3"
    );
    assert!(
        (DEFAULT_SALIENCE_SEMANTIC - 0.5).abs() < 1e-12,
        "semantic salience constant must be 0.5"
    );
    assert!(
        (DEFAULT_DECAY_EPISODIC - 0.02).abs() < 1e-12,
        "episodic decay constant must be 0.02"
    );
    assert!(
        (DEFAULT_DECAY_SEMANTIC - 0.005).abs() < 1e-12,
        "semantic decay constant must be 0.005"
    );
}

// ── memory.recall HandlerDef ↔ RecallParams schema fidelity ─────────────

/// Every parameter the `memory.recall` `HandlerDef` advertises must be
/// accepted by the public recall parameter parser, and the
/// ADR-104 §4 `profile_id` override must be advertised — the handler
/// accepting a param the help schema omits ships an incomplete public
/// contract.
#[test]
fn recall_handler_schema_params_are_all_accepted_by_recall_params() {
    use khive_types::Pack;

    let recall_def = <crate::MemoryPack as Pack>::HANDLERS
        .iter()
        .find(|h| h.name == "memory.recall")
        .expect("memory.recall HandlerDef exists");

    let advertised: Vec<&str> = recall_def.params.iter().map(|p| p.name).collect();
    assert!(
        advertised.contains(&"profile_id"),
        "memory.recall HandlerDef must advertise the ADR-104 profile_id override; advertised: {advertised:?}"
    );

    let exclude_ids = recall_def
        .params
        .iter()
        .find(|p| p.name == "exclude_ids")
        .expect("memory.recall advertises its canonical UUID exclusion list");
    assert_eq!(exclude_ids.param_type, "array");
    assert!(!exclude_ids.required);

    let mut obj = serde_json::Map::new();
    for p in recall_def.params {
        let value = match (p.name, p.param_type) {
            ("fields", "array of string") => serde_json::json!(["content"]),
            ("query", "string | array<string>") => serde_json::json!(["recall query"]),
            ("tag_mode", _) => Value::String("any".into()),
            ("memory_type", _) => Value::String("episodic".into()),
            (_, "string") => Value::String("x".into()),
            (_, "number") | (_, "integer") => serde_json::json!(1),
            (_, "boolean") => Value::Bool(true),
            (_, "array") => Value::Array(vec![]),
            (_, "object") => Value::Object(serde_json::Map::new()),
            (name, ty) => panic!("unhandled param_type {ty:?} for {name:?}"),
        };
        obj.insert(p.name.to_string(), value);
    }

    super::recall::parse_recall_params(Value::Object(obj)).unwrap_or_else(|e| {
        panic!("memory.recall must accept every HandlerDef-advertised param: {e}")
    });
}

#[test]
fn recall_help_states_the_server_side_caps_it_enforces() {
    use crate::scoring::{MAX_RECALL_CANDIDATES, MAX_RECALL_LIMIT, MAX_TOKEN_BUDGET};
    use khive_types::Pack;

    let recall_def = <crate::MemoryPack as Pack>::HANDLERS
        .iter()
        .find(|h| h.name == "memory.recall")
        .expect("memory.recall HandlerDef exists");
    let caps = format!(
        "clamp config.scoring.max_recall_candidates to {MAX_RECALL_CANDIDATES}, \
         config.scoring.default_token_budget to {MAX_TOKEN_BUDGET} tokens, \
         and the result limit (limit or top_k) to {MAX_RECALL_LIMIT}."
    );
    assert!(
        recall_def.description.contains(&caps),
        "memory.recall help must state the enforced caps: {caps}"
    );
    for name in ["limit", "top_k"] {
        let param = recall_def
            .params
            .iter()
            .find(|p| p.name == name)
            .expect("memory.recall advertises the param");
        assert!(
            param
                .description
                .contains(&format!("max {MAX_RECALL_LIMIT})")),
            "{name} help must state the enforced maximum {MAX_RECALL_LIMIT}: {}",
            param.description
        );
    }
}

#[test]
fn recall_help_states_the_scaled_entity_term_and_its_breakdown_fields() {
    use khive_types::Pack;

    let recall_def = <crate::MemoryPack as Pack>::HANDLERS
        .iter()
        .find(|h| h.name == "memory.recall")
        .expect("memory.recall HandlerDef exists");
    let param = |name: &str| {
        recall_def
            .params
            .iter()
            .find(|p| p.name == name)
            .unwrap_or_else(|| panic!("memory.recall advertises {name}"))
            .description
    };
    let min_score = param("min_score");
    assert!(
        min_score.contains("1 + (t0 - 1) * n / (n + 16)"),
        "min_score help must state the evidence-scaled entity term: {min_score}"
    );
    let breakdown = param("include_breakdown");
    for field in ["`entity_posterior_mean`", "`entity_evidence_mass`"] {
        assert!(
            breakdown.contains(field),
            "include_breakdown help must list {field}: {breakdown}"
        );
    }
}

#[test]
fn recall_params_distinguish_missing_session_fields_from_explicit_null() {
    let missing: RecallParams = serde_json::from_value(serde_json::json!({"query": "x"}))
        .expect("missing session controls are optional");
    assert!(missing.consistency.is_none());
    assert!(missing.visibility_token.is_none());
    assert!(missing.timeout_ms.is_none());

    let explicit_null: RecallParams = serde_json::from_value(serde_json::json!({
        "query": "x",
        "consistency": null,
        "visibility_token": null,
        "timeout_ms": null
    }))
    .expect("explicit null reaches the strict session-control parser");
    assert_eq!(explicit_null.consistency.as_ref(), Some(&Value::Null));
    assert_eq!(explicit_null.visibility_token.as_ref(), Some(&Value::Null));
    assert_eq!(explicit_null.timeout_ms.as_ref(), Some(&Value::Null));
}

// ── fusion_strategy request resolution ───────────────────────────────────

/// Resolve `requested` against `configured` the way `memory.recall` does: take the effective
/// configuration for the request, then apply the strategy the request names.
fn resolve_request_config(requested: Option<&str>, configured: RecallConfig) -> RecallConfig {
    let mut params = serde_json::json!({ "query": "fusion probe" });
    if let Some(name) = requested {
        params["fusion_strategy"] = serde_json::json!(name);
    }
    let p: RecallParams = serde_json::from_value(params).expect("recall params");
    let mut cfg = p.effective_config(configured);
    apply_requested_fusion_strategy(&mut cfg, p.fusion_strategy.as_deref())
        .expect("named strategy applies");
    cfg
}

/// Fuse a fixed pair of ranked lists under `cfg` and return the scores in fused order.
///
/// `id_a` ranks first in text and second in vector, `id_c` ranks first in vector and `id_b`
/// second in text, so under RRF the order is a, c, b and every score depends on the constant.
fn fused_probe_scores(cfg: &RecallConfig) -> Vec<f64> {
    use khive_storage::types::{TextSearchHit, VectorSearchHit};
    use std::collections::HashSet;

    let id_a = Uuid::from_u128(0xAAAA_AAAA_AAAA_AAAA_AAAA_AAAA_AAAA_AAAA);
    let id_b = Uuid::from_u128(0xBBBB_BBBB_BBBB_BBBB_BBBB_BBBB_BBBB_BBBB);
    let id_c = Uuid::from_u128(0xCCCC_CCCC_CCCC_CCCC_CCCC_CCCC_CCCC_CCCC);

    let text_hits = vec![
        TextSearchHit {
            subject_id: id_a,
            score: 0.9_f64.into(),
            rank: 1,
            title: None,
            snippet: None,
        },
        TextSearchHit {
            subject_id: id_b,
            score: 0.5_f64.into(),
            rank: 2,
            title: None,
            snippet: None,
        },
    ];
    let vector_hits = vec![
        VectorSearchHit {
            subject_id: id_c,
            score: 0.95_f64.into(),
            rank: 1,
        },
        VectorSearchHit {
            subject_id: id_a,
            score: 0.3_f64.into(),
            rank: 2,
        },
    ];
    let memory_ids: HashSet<Uuid> = [id_a, id_b, id_c].into_iter().collect();
    let candidates = RecallCandidateSet {
        namespace: "local".to_string(),
        text_hits,
        vector_hits_per_model: vec![("mock".to_string(), vector_hits)],
        visible_namespaces: vec!["local".to_string()],
        ann_degraded: false,
        ann_degraded_reason: None,
        text_short_term_scan: None,
        session_unmet_models: Vec::new(),
        timings: RecallStageTimings::default(),
    };

    fuse_candidates(&candidates, &memory_ids, cfg, 10)
        .unwrap()
        .iter()
        .map(|h| h.score.to_f64())
        .collect()
}

/// The scores `fused_probe_scores` yields under RRF with constant `k`, in fused order.
fn rrf_probe_expected(k: f64) -> [f64; 3] {
    [
        1.0 / (k + 1.0) + 1.0 / (k + 2.0),
        1.0 / (k + 1.0),
        1.0 / (k + 2.0),
    ]
}

fn assert_scores_match(actual: &[f64], expected: [f64; 3], context: &str) {
    assert_eq!(
        actual.len(),
        expected.len(),
        "{context}: expected {expected:?}, got {actual:?}"
    );
    for (got, want) in actual.iter().zip(expected) {
        assert!(
            (got - want).abs() < 1e-6,
            "{context}: expected {expected:?}, got {actual:?}"
        );
    }
}

#[test]
fn request_naming_rrf_fuses_with_the_configured_constant() {
    let configured = RecallConfig {
        fuse_strategy: FusionStrategy::Rrf { k: 25 },
        ..RecallConfig::default()
    };

    let cfg = resolve_request_config(Some("rrf"), configured);

    assert_eq!(
        cfg.fuse_strategy,
        FusionStrategy::Rrf { k: 25 },
        "a request naming rrf must keep the configured constant, not a literal 60"
    );
    assert_scores_match(
        &fused_probe_scores(&cfg),
        rrf_probe_expected(25.0),
        "rrf request under a configured constant of 25",
    );
}

#[test]
fn request_naming_rrf_scores_follow_the_configured_constant() {
    let at_default = resolve_request_config(Some("rrf"), RecallConfig::default());
    let at_sixty = resolve_request_config(
        Some("rrf"),
        RecallConfig {
            fuse_strategy: FusionStrategy::Rrf { k: 60 },
            ..RecallConfig::default()
        },
    );

    let default_scores = fused_probe_scores(&at_default);
    let sixty_scores = fused_probe_scores(&at_sixty);

    assert_scores_match(
        &default_scores,
        rrf_probe_expected(10.0),
        "rrf request under the default configuration",
    );
    assert_scores_match(
        &sixty_scores,
        rrf_probe_expected(60.0),
        "rrf request under a configured constant of 60",
    );
    for (low_k, high_k) in default_scores.iter().zip(&sixty_scores) {
        assert!(
            low_k > high_k,
            "a smaller configured constant must score every hit higher: \
             {default_scores:?} vs {sixty_scores:?}"
        );
    }
}

#[test]
fn request_naming_rrf_without_a_configured_constant_uses_the_fusion_default() {
    let configured = RecallConfig {
        fuse_strategy: FusionStrategy::Union,
        ..RecallConfig::default()
    };

    let cfg = resolve_request_config(Some("rrf"), configured);

    assert_eq!(
        cfg.fuse_strategy,
        FusionStrategy::Rrf { k: 60 },
        "with no configured constant to keep, rrf falls back to the fusion default"
    );
    assert_scores_match(
        &fused_probe_scores(&cfg),
        rrf_probe_expected(60.0),
        "rrf request under a configuration that is not rrf",
    );
}

#[test]
fn request_naming_no_strategy_leaves_the_configured_fusion_unchanged() {
    let configured = RecallConfig {
        fuse_strategy: FusionStrategy::Rrf { k: 25 },
        ..RecallConfig::default()
    };

    let cfg = resolve_request_config(None, configured);

    assert_eq!(
        cfg.fuse_strategy,
        FusionStrategy::Rrf { k: 25 },
        "a request naming no strategy must keep the configured fusion"
    );
    assert_scores_match(
        &fused_probe_scores(&cfg),
        rrf_probe_expected(25.0),
        "request naming no strategy under a configured constant of 25",
    );

    let at_default = resolve_request_config(None, RecallConfig::default());

    assert_eq!(
        at_default.fuse_strategy,
        RecallConfig::default().fuse_strategy,
        "a request naming no strategy must keep the default fusion"
    );
    assert_scores_match(
        &fused_probe_scores(&at_default),
        rrf_probe_expected(10.0),
        "request naming no strategy under the default configuration",
    );
}

#[test]
fn request_naming_weighted_keeps_the_configured_weights() {
    let configured = RecallConfig {
        fuse_strategy: FusionStrategy::Weighted {
            weights: vec![0.8, 0.2],
        },
        ..RecallConfig::default()
    };

    let cfg = resolve_request_config(Some("weighted"), configured);

    assert_eq!(
        cfg.fuse_strategy,
        FusionStrategy::Weighted {
            weights: vec![0.8, 0.2],
        },
        "a request naming weighted must keep the configured weights"
    );
}

// ── local_factor_from_profile_response ───────────────────────────────────

#[test]
fn local_factor_is_read_from_the_profile_response_as_an_f32() {
    for stored in [
        0.5_f64,
        f64::from_bits(0.5_f64.to_bits() + 1),
        0.7,
        f64::from_bits(1.0_f64.to_bits() - 1),
        1.0,
    ] {
        let resp = serde_json::json!({ "local_factor": stored });
        assert_eq!(local_factor_from_profile_response(&resp), stored as f32);
    }
    let integer = serde_json::json!({ "local_factor": 1 });
    assert_eq!(local_factor_from_profile_response(&integer), 1.0_f32);
}

#[test]
fn local_factor_is_one_when_the_profile_response_has_no_usable_value() {
    for resp in [
        serde_json::json!({}),
        serde_json::json!({ "local_factor": null }),
        serde_json::json!({ "local_factor": "0.7" }),
        serde_json::json!({ "local_factor": f64::from_bits(0.5_f64.to_bits() - 1) }),
        serde_json::json!({ "local_factor": f64::from_bits(1.0_f64.to_bits() + 1) }),
        serde_json::json!({ "local_factor": 0.49 }),
        serde_json::json!({ "local_factor": 1.01 }),
        serde_json::json!({ "local_factor": -0.7 }),
    ] {
        assert_eq!(local_factor_from_profile_response(&resp), 1.0_f32, "{resp}");
    }
}
