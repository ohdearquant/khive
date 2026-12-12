use super::{parse_relation, UpdateParams};
use serde_json::{json, Value};

fn list_items(response: &serde_json::Value) -> &[serde_json::Value] {
    response["items"]
        .as_array()
        .expect("list response must contain an items array")
}

// F009 (CRIT): error text must be derived from EdgeRelation::ALL, not a hardcoded list.
// Error text must name every relation, derived_from and precedes included.
#[test]
fn parse_relation_error_lists_all_relations() {
    let err = parse_relation("not_a_relation").unwrap_err();
    let msg = format!("{err}");
    for relation in khive_types::EdgeRelation::ALL {
        assert!(
            msg.contains(relation.as_str()),
            "F009: parse_relation error must list {relation}; got: {msg}"
        );
    }
}

// Wire-level tri-state nullable f64 for `update`: absent→None (preserve), null→Some(None)
// (clear), number→Some(Some(v)) (set). Regression: `Option<Value>` used to collapse
// absent and null into the same None, so JSON null couldn't distinguish clear/preserve.
#[test]
fn update_params_tri_state_salience() {
    let absent: UpdateParams = serde_json::from_value(json!({"id": "x", "kind": "note"})).unwrap();
    assert_eq!(
        absent.salience, None,
        "absent salience key must deserialize to outer None (preserve)"
    );

    let cleared: UpdateParams =
        serde_json::from_value(json!({"id": "x", "kind": "note", "salience": null})).unwrap();
    assert_eq!(
        cleared.salience,
        Some(None),
        "salience=null must deserialize to Some(None) (clear)"
    );

    let set: UpdateParams =
        serde_json::from_value(json!({"id": "x", "kind": "note", "salience": 0.5})).unwrap();
    assert_eq!(
        set.salience,
        Some(Some(0.5)),
        "salience=0.5 must deserialize to Some(Some(0.5)) (set)"
    );
}

#[test]
fn update_params_tri_state_decay_factor() {
    let absent: UpdateParams = serde_json::from_value(json!({"id": "x", "kind": "note"})).unwrap();
    assert_eq!(
        absent.decay_factor, None,
        "absent decay_factor key must deserialize to outer None (preserve)"
    );

    let cleared: UpdateParams =
        serde_json::from_value(json!({"id": "x", "kind": "note", "decay_factor": null})).unwrap();
    assert_eq!(
        cleared.decay_factor,
        Some(None),
        "decay_factor=null must deserialize to Some(None) (clear)"
    );

    let set: UpdateParams =
        serde_json::from_value(json!({"id": "x", "kind": "note", "decay_factor": 0.6})).unwrap();
    assert_eq!(
        set.decay_factor,
        Some(Some(0.6)),
        "decay_factor=0.6 must deserialize to Some(Some(0.6)) (set)"
    );
}

// resolve_kind_spec must recognise "proposal" as KindSpec::Proposal
#[test]
fn resolve_kind_spec_proposal() {
    use super::{resolve_kind_spec, KindSpec};
    use crate::KgPack;
    use khive_runtime::VerbRegistryBuilder;

    let rt = khive_runtime::KhiveRuntime::memory().expect("in-memory runtime");
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");

    let spec = resolve_kind_spec("proposal", &registry).expect("should resolve proposal");
    assert_eq!(
        spec,
        KindSpec::Proposal,
        "kind=proposal must resolve to KindSpec::Proposal"
    );

    let spec_upper = resolve_kind_spec("Proposal", &registry).expect("should be case-insensitive");
    assert_eq!(
        spec_upper,
        KindSpec::Proposal,
        "kind=Proposal (mixed case) must resolve"
    );
}

// propose param deserialization
#[test]
fn propose_params_deserialization() {
    use super::ProposeParams;
    let p: ProposeParams = serde_json::from_value(json!({
        "title": "Add RoPE",
        "description": "Add RoPE entity to the graph",
        "changeset": {
            "kind": "add_entity",
            "entity": {"kind": "concept", "name": "RoPE"}
        },
        "reviewers": ["alice"],
    }))
    .expect("ProposeParams must deserialize");
    assert_eq!(p.title, "Add RoPE");
    assert_eq!(p.reviewers, vec!["alice"]);
    assert!(p.parent_id.is_none());
    assert!(p.expiry.is_none());
}

// review param deserialization with all valid decisions
#[test]
fn review_params_decisions() {
    use super::ReviewParams;
    for decision in ["approve", "reject", "comment", "request_changes"] {
        let p: ReviewParams = serde_json::from_value(json!({
            "id": "00000000-0000-0000-0000-000000000001",
            "decision": decision,
        }))
        .expect("ReviewParams must deserialize");
        assert_eq!(p.decision, decision);
    }
}

// CRIT-2 regression: ReviewParams must not accept an `actor` field.
// The actor is always derived from the NamespaceToken at dispatch time.
// If a client passes actor=<other_id>, the field is ignored (unknown fields
// are allowed by serde default, so the struct simply lacks the field).
#[test]
fn review_params_no_actor_field() {
    use super::ReviewParams;
    // Baseline: ReviewParams works without actor.
    let p: ReviewParams = serde_json::from_value(json!({
        "id": "00000000-0000-0000-0000-000000000001",
        "decision": "approve",
    }))
    .expect("ReviewParams must deserialize without actor");
    assert_eq!(p.id, "00000000-0000-0000-0000-000000000001");
    assert_eq!(p.decision, "approve");
}

// CRIT-2 regression: WithdrawParams must not accept an `actor` field.
#[test]
fn withdraw_params_no_actor_field() {
    use super::WithdrawParams;
    let p: WithdrawParams = serde_json::from_value(json!({
        "id": "00000000-0000-0000-0000-000000000002",
    }))
    .expect("WithdrawParams must deserialize without actor");
    assert_eq!(p.id, "00000000-0000-0000-0000-000000000002");
    assert!(p.rationale.is_none());
}

// CRIT-2 regression: ProposeParams must not accept an `actor` field.
#[test]
fn propose_params_no_actor_field() {
    use super::ProposeParams;
    let p: ProposeParams = serde_json::from_value(json!({
        "title": "Fix RoPE",
        "description": "Fix RoPE entity",
        "changeset": {"kind": "add_entity", "entity": {"kind": "concept", "name": "RoPE"}},
    }))
    .expect("ProposeParams must deserialize without actor");
    assert_eq!(p.title, "Fix RoPE");
}

// KG keeps 31 public verbs and one operator-only proposal cleanup handler.
#[test]
fn kg_pack_exposes_31_verbs_and_cleanup_subhandler() {
    use crate::KgPack;
    use khive_types::{Pack, Visibility};
    let handlers = KgPack::HANDLERS;
    assert_eq!(
        handlers.len(),
        32,
        "KG handler inventory must stay explicit"
    );
    let public: Vec<_> = handlers
        .iter()
        .filter(|handler| handler.visibility == Visibility::Verb)
        .collect();
    assert_eq!(public.len(), 31, "KG must retain 31 public verbs");
    let subhandlers: Vec<_> = handlers
        .iter()
        .filter(|handler| handler.visibility == Visibility::Subhandler)
        .map(|handler| handler.name)
        .collect();
    assert_eq!(subhandlers, ["kg.proposal_cleanup"]);
    assert_eq!(handlers.len(), public.len() + subhandlers.len());
    let names: Vec<&str> = handlers.iter().map(|h| h.name).collect();
    assert!(names.contains(&"attach"), "attach must be in KG_HANDLERS");
    assert!(names.contains(&"count"), "count must be in KG_HANDLERS");
    assert!(names.contains(&"propose"), "propose must be in KG_HANDLERS");
    assert!(names.contains(&"review"), "review must be in KG_HANDLERS");
    assert!(
        names.contains(&"withdraw"),
        "withdraw must be in KG_HANDLERS"
    );
    assert!(names.contains(&"verbs"), "verbs must be in KG_HANDLERS");
    assert!(names.contains(&"stats"), "stats must be in KG_HANDLERS");
    assert!(
        names.contains(&"stream.truncate"),
        "stream.truncate must be in KG_HANDLERS"
    );
    assert!(
        names.contains(&"context"),
        "context must be in KG_HANDLERS (ADR-089)"
    );
    assert!(
        names.contains(&"resolve"),
        "resolve must be in KG_HANDLERS (unified-verb draft ADR Slice 1)"
    );
    assert!(
        names.contains(&"db_diagnostics"),
        "db_diagnostics must be in KG_HANDLERS (ADR-091 operator surface)"
    );
}

// ---- Wave 4 regression tests ----

// CC-2 regression: ListParams must accept a `tags` field.
#[test]
fn list_params_accepts_tags() {
    use super::ListParams;
    let p: ListParams = serde_json::from_value(json!({
        "kind": "entity",
        "tags": ["rust", "systems"],
    }))
    .expect("ListParams must accept tags");
    assert_eq!(
        p.tags,
        Some(vec!["rust".to_string(), "systems".to_string()])
    );
}

// CC-2 regression: ListParams with no tags field produces None (not empty vec).
#[test]
fn list_params_no_tags_is_none() {
    use super::ListParams;
    let p: ListParams = serde_json::from_value(json!({"kind": "entity"})).unwrap();
    assert!(
        p.tags.is_none(),
        "absent tags must be None so the entity filter is not applied"
    );
}

// ue-kg-deep C3 regression: UpdateParams must capture entity_kind so the
// handler can return an explicit error instead of silently discarding it.
#[test]
fn update_params_captures_entity_kind() {
    use super::UpdateParams;
    let p: UpdateParams = serde_json::from_value(json!({
        "id": "00000000-0000-0000-0000-000000000001",
        "entity_kind": "dataset",
    }))
    .expect("UpdateParams must deserialize with entity_kind present");
    assert!(
        p.entity_kind.is_some(),
        "entity_kind field must be captured (not silently discarded)"
    );
}

// ue-kg-deep C3 regression: absent entity_kind → None (preserves normal update flow).
#[test]
fn update_params_entity_kind_absent_is_none() {
    use super::UpdateParams;
    let p: UpdateParams = serde_json::from_value(json!({
        "id": "00000000-0000-0000-0000-000000000001",
        "name": "NewName",
    }))
    .unwrap();
    assert!(
        p.entity_kind.is_none(),
        "absent entity_kind must be None so normal updates are not rejected"
    );
}

// ue-kg-deep C4 regression: SearchParams must accept a `min_score` field.
#[test]
fn search_params_accepts_min_score() {
    use super::SearchParams;
    let p: SearchParams = serde_json::from_value(json!({
        "kind": "entity",
        "query": "transformer",
        "min_score": 0.1,
    }))
    .expect("SearchParams must accept min_score");
    assert_eq!(p.min_score, Some(0.1));
}

// SearchParams must accept a `tags` field.
#[test]
fn search_tags_params_accepts_tags() {
    use super::SearchParams;
    let p: SearchParams = serde_json::from_value(json!({
        "kind": "entity",
        "query": "language models",
        "tags": ["rust", "ml"],
    }))
    .expect("SearchParams must accept tags");
    assert_eq!(
        p.tags.as_deref(),
        Some(&["rust".to_string(), "ml".to_string()][..])
    );
}

// Absent tags → None (no filter applied).
#[test]
fn search_params_tags_absent_is_none() {
    use super::SearchParams;
    let p: SearchParams = serde_json::from_value(json!({
        "kind": "entity",
        "query": "language models",
    }))
    .unwrap();
    assert!(
        p.tags.is_none(),
        "absent tags must be None; no filter applied by default"
    );
}

// tags_match_any — OR semantics, case-insensitive.
#[test]
fn tags_match_any_or_semantics() {
    use super::tags_match_any;
    let entity = vec!["Rust".to_string(), "systems".to_string()];
    assert!(tags_match_any(&entity, &["rust".to_string()]));
    assert!(tags_match_any(
        &entity,
        &["systems".to_string(), "ml".to_string()]
    ));
    assert!(!tags_match_any(&entity, &["python".to_string()]));
    assert!(tags_match_any(&entity, &[]));
}

// ue-kg-deep C4 regression: absent min_score → None (no floor applied, returns all hits).
#[test]
fn search_params_min_score_absent_is_none() {
    use super::SearchParams;
    let p: SearchParams = serde_json::from_value(json!({
        "kind": "entity",
        "query": "transformer",
    }))
    .unwrap();
    assert!(
        p.min_score.is_none(),
        "absent min_score must be None; no floor applied by default"
    );
}

// SearchParams must accept an `order_by` field at the wire boundary; the
// handler owns which values are valid.
#[test]
fn search_params_accepts_order_by() {
    use super::SearchParams;
    let p: SearchParams = serde_json::from_value(json!({
        "kind": "note",
        "query": "transformer",
        "order_by": "updated_at",
    }))
    .expect("SearchParams must accept order_by");
    assert_eq!(p.order_by.as_deref(), Some("updated_at"));
}

// Absent order_by -> None, which the handler reads as the score order, so a
// caller who never heard of the parameter keeps today's behaviour.
#[test]
fn search_params_order_by_absent_is_none() {
    use super::SearchParams;
    let p: SearchParams = serde_json::from_value(json!({
        "kind": "note",
        "query": "transformer",
    }))
    .unwrap();
    assert!(
        p.order_by.is_none(),
        "absent order_by must be None; the relevance order is the default"
    );
}

// ---- Recursive walk_timestamps unit tests ----

#[test]
fn walk_timestamps_converts_top_level_created_at() {
    use super::walk_timestamps;
    let micros = 1779757074693195i64;
    let mut v = json!({ "created_at": micros, "name": "test" });
    walk_timestamps(&mut v);
    let s = v["created_at"].as_str().expect("must be string");
    assert!(s.len() >= 20 && s.contains('T'), "must be ISO-8601: {s}");
    assert_eq!(v["name"], json!("test"), "name must be unchanged");
}

#[test]
fn walk_timestamps_converts_nested_object_timestamp() {
    use super::walk_timestamps;
    let micros = 1_779_757_074_693_195u64;
    let mut v = json!({
        "payload": {
            "result": { "applied_at": micros }
        }
    });
    walk_timestamps(&mut v);
    let s = v["payload"]["result"]["applied_at"]
        .as_str()
        .expect("payload.result.applied_at must be string");
    assert!(s.len() >= 20 && s.contains('T'), "must be ISO-8601: {s}");
}

#[test]
fn walk_timestamps_converts_array_element_timestamps() {
    use super::walk_timestamps;
    let micros1 = 1_779_757_074_000_000u64;
    let micros2 = 1_779_757_075_000_000u64;
    let mut v = json!({
        "payload": {
            "steps": [
                { "updated_at": micros1 },
                { "updated_at": micros2 }
            ]
        }
    });
    walk_timestamps(&mut v);
    let steps = v["payload"]["steps"].as_array().unwrap();
    for step in steps {
        let s = step["updated_at"]
            .as_str()
            .expect("array element updated_at must be string");
        assert!(s.len() >= 20 && s.contains('T'), "must be ISO-8601: {s}");
    }
}

#[test]
fn walk_timestamps_handles_i64_branch() {
    use super::walk_timestamps;
    // i64 — covers legacy fields and the as_i64() branch of the conversion.
    let micros: i64 = 1_234_567_890_000_000;
    let mut v = json!({ "applied_at": micros });
    walk_timestamps(&mut v);
    let s = v["applied_at"].as_str().expect("must be string");
    assert!(s.contains('T'), "must be ISO-8601: {s}");
}

#[test]
fn walk_timestamps_leaves_strings_unchanged() {
    use super::walk_timestamps;
    let iso = "2026-05-26T00:00:00+00:00";
    let mut v = json!({ "created_at": iso });
    walk_timestamps(&mut v);
    assert_eq!(v["created_at"].as_str().unwrap(), iso);
}

#[test]
fn walk_timestamps_leaves_null_unchanged() {
    use super::walk_timestamps;
    let mut v = json!({ "deleted_at": null, "created_at": 1779757074693195i64 });
    walk_timestamps(&mut v);
    assert_eq!(v["deleted_at"], json!(null));
    assert!(
        v["created_at"].as_str().is_some(),
        "created_at must be converted"
    );
}

#[test]
fn walk_timestamps_non_timestamp_number_untouched() {
    use super::walk_timestamps;
    // A key that is NOT in TIMESTAMP_KEYS — must not be touched.
    let mut v = json!({ "count": 42, "created_at": 1779757074693195i64 });
    walk_timestamps(&mut v);
    assert_eq!(
        v["count"],
        json!(42),
        "non-timestamp number must be unchanged"
    );
    assert!(v["created_at"].as_str().is_some());
}

#[test]
fn walk_timestamps_u64_max_left_unchanged() {
    use super::walk_timestamps;
    // u64::MAX overflows i64 — the value must be left as a number (not
    // converted), because checked try_from rejects it gracefully.
    let mut v = json!({ "created_at": u64::MAX });
    walk_timestamps(&mut v);
    // The value must remain a number — not turned into a string.
    assert!(
        v["created_at"].is_number(),
        "out-of-range u64 timestamp must be left unchanged, got: {:?}",
        v["created_at"]
    );
}

#[test]
fn normalize_entity_timestamps_converts_i64_to_iso() {
    use super::normalize_entity_timestamps;
    // 2026-05-26T00:57:54.693195Z → micros since epoch
    let micros = 1779757074693195i64;
    let v = json!({ "created_at": micros, "updated_at": micros, "name": "test" });
    let out = normalize_entity_timestamps(v);
    let created = out["created_at"]
        .as_str()
        .expect("created_at must be a string");
    let updated = out["updated_at"]
        .as_str()
        .expect("updated_at must be a string");
    // Both must look like ISO-8601 (start with 4-digit year, contain 'T').
    assert!(
        created.len() >= 20 && created.contains('T'),
        "created_at must be ISO-8601, got: {created:?}"
    );
    assert!(
        updated.len() >= 20 && updated.contains('T'),
        "updated_at must be ISO-8601, got: {updated:?}"
    );
    // name must be unchanged.
    assert_eq!(out["name"], json!("test"));
}

#[test]
fn normalize_entity_timestamps_leaves_string_unchanged() {
    use super::normalize_entity_timestamps;
    let iso = "2026-05-26T00:57:54.693195+00:00";
    let v = json!({ "created_at": iso, "updated_at": iso });
    let out = normalize_entity_timestamps(v);
    // Already a string — must not be double-converted.
    assert_eq!(out["created_at"].as_str().unwrap(), iso);
}

#[test]
fn normalize_entity_timestamps_leaves_null_unchanged() {
    use super::normalize_entity_timestamps;
    let v = json!({ "created_at": 1779757074693195i64, "deleted_at": null });
    let out = normalize_entity_timestamps(v);
    assert!(
        out["created_at"].as_str().is_some(),
        "created_at must be converted"
    );
    assert_eq!(out["deleted_at"], json!(null), "null must remain null");
}

#[test]
fn normalize_entity_timestamps_array_converts_each_element() {
    use super::normalize_entity_timestamps_array;
    let micros = 1779757074693195i64;
    let v = json!([
        { "created_at": micros, "name": "a" },
        { "created_at": micros, "name": "b" },
    ]);
    let out = normalize_entity_timestamps_array(v);
    let arr = out.as_array().unwrap();
    for item in arr {
        assert!(
            item["created_at"].as_str().is_some(),
            "each element's created_at must be ISO string"
        );
    }
}

// ---- Link endpoint validation should suggest valid relations ----------------

// Unit test: valid_relations_for_entity_pair returns expected relations for known pairs.
#[test]
fn valid_relations_concept_to_concept_includes_extends() {
    use super::valid_relations_for_entity_pair;
    use khive_runtime::KhiveRuntime;

    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    let rels = valid_relations_for_entity_pair(&rt, "concept", None, "concept", None);
    assert!(
        rels.contains(&"extends"),
        "#486: concept->concept must include extends; got: {rels:?}"
    );
    assert!(
        rels.contains(&"competes_with"),
        "#486: concept->concept must include competes_with; got: {rels:?}"
    );
    assert!(
        rels.contains(&"composed_with"),
        "#486: concept->concept must include composed_with; got: {rels:?}"
    );
    assert!(
        rels.contains(&"instance_of"),
        "#486: concept->concept must include instance_of (wildcard src); got: {rels:?}"
    );
}

// Unit test: unsupported endpoint pair returns empty vec (not a panic).
#[test]
fn valid_relations_unsupported_pair_returns_empty() {
    use super::valid_relations_for_entity_pair;
    use khive_runtime::KhiveRuntime;

    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    let rels = valid_relations_for_entity_pair(&rt, "person", None, "dataset", None);
    assert!(
        rels.is_empty(),
        "#486: person->dataset has no base-contract relations; got: {rels:?}"
    );
}

// Issue #543/#621: generative hint/validator divergence sweep. See docs/api/entity-kind-validation.md#test-coverage-hintvalidator-divergence-sweep-issue-543.
#[tokio::test]
async fn valid_relations_hint_matches_real_validator_acceptance_across_all_entity_kind_pairs() {
    use crate::vocab::EntityKind as KgEntityKind;
    use crate::KgPack;
    use khive_runtime::{KhiveRuntime, Namespace, VerbRegistryBuilder};
    use khive_storage::EdgeRelation;

    async fn accepted_relations_for(
        rt: &KhiveRuntime,
        src_kind: &str,
        tgt_kind: &str,
    ) -> Vec<&'static str> {
        let token = rt.authorize(Namespace::local()).unwrap();
        let mut accepted = Vec::new();
        for relation in EdgeRelation::ALL {
            // annotates is entity-invalid; see docs/api/entity-kind-validation.md.
            if relation == EdgeRelation::Annotates {
                continue;
            }
            let src = rt
                .create_entity_with_embedding_report(
                    &token,
                    src_kind,
                    None,
                    "src",
                    None,
                    None,
                    vec![],
                )
                .await
                .map(|(record, _report)| record)
                .expect("create source entity");
            let tgt = rt
                .create_entity_with_embedding_report(
                    &token,
                    tgt_kind,
                    None,
                    "tgt",
                    None,
                    None,
                    vec![],
                )
                .await
                .map(|(record, _report)| record)
                .expect("create target entity");
            let result = rt.link(&token, src.id, tgt.id, relation, 1.0, None).await;
            if result.is_ok() {
                accepted.push(relation.as_str());
            }
        }
        accepted.sort_unstable();
        accepted.dedup();
        accepted
    }

    // kg pack alone: base allowlist + KG_EDGE_RULES (person->org, person->project,
    // org->org additions from issue #60).
    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    let registry = builder.build().expect("kg registry builds");
    rt.install_edge_rules(registry.all_edge_rules());

    for src in KgEntityKind::ALL {
        for tgt in KgEntityKind::ALL {
            let (src_kind, tgt_kind) = (src.name(), tgt.name());
            let expected = accepted_relations_for(&rt, src_kind, tgt_kind).await;
            let hinted =
                super::valid_relations_for_entity_pair(&rt, src_kind, None, tgt_kind, None);
            assert_eq!(
                hinted, expected,
                "#543: hint set for {src_kind}->{tgt_kind} must equal the real \
                 validator's acceptance set; hinted={hinted:?} expected={expected:?}"
            );
        }
    }
}

// #621: `valid_relations_for_entity_pair` only
// matched `EndpointKind::EntityOfKind` pack rules, silently omitting
// `EndpointKind::EntityOfType` rules such as khive-pack-formal's typed
// `concept/theorem -> concept/definition` `depends_on` rule
// (`crates/khive-pack-formal/src/vocab.rs:29-38`) — exactly the #543
// divergence class this PR fixes. This test proves the fix: with `kg,formal`
// installed, the hint for the typed pair includes `depends_on`, and a
// generative cross-check against the real validator confirms the hint set is
// exactly the validator's acceptance set for that typed pair.
#[tokio::test]
async fn valid_relations_hint_covers_formal_pack_entity_of_type_rules() {
    use crate::KgPack;
    use khive_pack_formal::FormalPack;
    use khive_runtime::{KhiveRuntime, Namespace, VerbRegistryBuilder};
    use khive_storage::EdgeRelation;

    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    builder.register(FormalPack::new(rt.clone()));
    let registry = builder.build().expect("kg+formal registry builds");
    rt.install_edge_rules(registry.all_edge_rules());

    let hinted = super::valid_relations_for_entity_pair(
        &rt,
        "concept",
        Some("theorem"),
        "concept",
        Some("definition"),
    );
    assert!(
        hinted.contains(&"depends_on"),
        "#621: hint for concept/theorem->concept/definition must \
         include depends_on from khive-pack-formal's EntityOfType rule; \
         got: {hinted:?}"
    );

    // Generative cross-check on the same typed pair: create real typed
    // entities, call the real validator across all relations, and assert the
    // hint equals the actual acceptance set — not just a presence check.
    let token = rt.authorize(Namespace::local()).unwrap();
    let mut expected = Vec::new();
    for relation in EdgeRelation::ALL {
        if relation == EdgeRelation::Annotates {
            continue;
        }
        let src = rt
            .create_entity_with_embedding_report(
                &token,
                "concept",
                Some("theorem"),
                "src",
                None,
                None,
                vec![],
            )
            .await
            .map(|(record, _report)| record)
            .expect("create typed source entity");
        let tgt = rt
            .create_entity_with_embedding_report(
                &token,
                "concept",
                Some("definition"),
                "tgt",
                None,
                None,
                vec![],
            )
            .await
            .map(|(record, _report)| record)
            .expect("create typed target entity");
        if rt
            .link(&token, src.id, tgt.id, relation, 1.0, None)
            .await
            .is_ok()
        {
            expected.push(relation.as_str());
        }
    }
    expected.sort_unstable();
    expected.dedup();

    assert_eq!(
        hinted, expected,
        "#621: hint set for typed concept/theorem->concept/definition \
         must equal the real validator's acceptance set; hinted={hinted:?} \
         expected={expected:?}"
    );
}

// GTD's task->task depends_on rule is NoteOfKind-scoped, not an entity-pair
// rule, so it structurally cannot appear in (and is correctly absent from)
// this entity-pair hint path — a task/task mismatch produces a different
// validation error ("must be an entity for relation ...") that never reaches
// `enrich_allowlist_error` in the first place. This pure-function check
// complements `gtd_task_mismatch_bypasses_enriched_hint_on_real_link_path`
// below, which proves the same boundary on the real `handle_link` path.
#[tokio::test]
async fn valid_relations_hint_does_not_cover_gtd_note_scoped_rules() {
    use crate::KgPack;
    use khive_pack_gtd::GtdPack;
    use khive_runtime::{KhiveRuntime, VerbRegistryBuilder};

    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    builder.register(GtdPack::new(rt.clone()));
    let registry = builder.build().expect("kg+gtd registry builds");
    rt.install_edge_rules(registry.all_edge_rules());

    // No entity kind is named "task" (it's a note kind) so no (src_kind,
    // tgt_kind) entity pair can ever surface GTD's depends_on rule here.
    let hinted = super::valid_relations_for_entity_pair(&rt, "project", None, "project", None);
    assert!(
        !hinted.is_empty(),
        "sanity: project->project must still have base-rule hints"
    );
    // The composed pack_edge_rules() DOES include GTD's rule at runtime, but
    // it is NoteOfKind("task") on both ends, so it can never satisfy the
    // entity-substrate match this hint function requires — confirmed by
    // checking no entity-kind pair yields "depends_on" from a NoteOfKind
    // source.
    assert!(
        rt.pack_edge_rules().iter().any(|r| matches!(
            (r.relation, r.source, r.target),
            (
                khive_storage::EdgeRelation::DependsOn,
                khive_types::EndpointKind::NoteOfKind("task"),
                khive_types::EndpointKind::NoteOfKind("task"),
            )
        )),
        "GTD's task->task depends_on rule must be present in the composed \
         runtime rule set (proves it's reachable, not just absent by omission)"
    );
}

// #621: proves the GTD boundary on the REAL
// `KgPack::handle_link` path with real task notes, not just rule presence in
// `pack_edge_rules()`. A task->task relation outside GTD's declared
// `depends_on` must fail with the substrate-mismatch error ("must be an
// entity for relation ...") and must NOT carry the enriched
// "Valid relations:" hint -- proving `enrich_allowlist_error` is never
// reached for a note/note mismatch. The GTD-declared relation
// (`depends_on`) between the same two notes must still succeed.
#[tokio::test]
async fn gtd_task_mismatch_bypasses_enriched_hint_on_real_link_path() {
    use crate::KgPack;
    use khive_pack_gtd::GtdPack;
    use khive_runtime::{KhiveRuntime, Namespace, VerbRegistryBuilder};

    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    builder.register(GtdPack::new(rt.clone()));
    let registry = builder.build().expect("kg+gtd registry builds");
    rt.install_edge_rules(registry.all_edge_rules());

    let token = rt.authorize(Namespace::local()).unwrap();
    let src = rt
        .create_note(&token, "task", None, "task A", None, None, vec![])
        .await
        .expect("create task note A");
    let tgt = rt
        .create_note(&token, "task", None, "task B", None, None, vec![])
        .await
        .expect("create task note B");

    let pack = KgPack::new(rt.clone());

    // "extends" is a valid relation string but not GTD's task->task rule
    // (only depends_on is declared NoteOfKind for task->task).
    let params = serde_json::json!({
        "source_id": src.id.to_string(),
        "target_id": tgt.id.to_string(),
        "relation": "extends",
    });
    let result = pack.handle_link(&token, params, &registry).await;
    assert!(result.is_err(), "task->task extends must be rejected");
    let err_msg = format!("{}", result.unwrap_err());
    assert!(
        err_msg.contains("must be an entity"),
        "expected the substrate-mismatch error (only annotates crosses \
         substrates), got: {err_msg}"
    );
    assert!(
        !err_msg.contains("Valid relations:"),
        "a note/note mismatch must NOT be enriched with the entity-pair hint \
         -- enrich_allowlist_error is only reachable for entity/entity \
         mismatches; got: {err_msg}"
    );

    // Sanity: the actual GTD-declared relation succeeds on the same two notes
    // via the real link path.
    let params_ok = serde_json::json!({
        "source_id": src.id.to_string(),
        "target_id": tgt.id.to_string(),
        "relation": "depends_on",
    });
    assert!(
        pack.handle_link(&token, params_ok, &registry).await.is_ok(),
        "task->task depends_on must be accepted by the real link path"
    );
}

// Integration test: link with invalid relation returns error containing valid relations.
#[tokio::test]
async fn link_invalid_relation_error_suggests_valid_relations() {
    use crate::KgPack;
    use khive_runtime::{KhiveRuntime, VerbRegistryBuilder};

    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    let token = rt.authorize(khive_runtime::Namespace::local()).unwrap();

    let src_val = rt
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "ConceptA",
            None,
            None,
            vec![],
        )
        .await
        .map(|(record, _report)| record)
        .expect("create source entity");
    let tgt_val = rt
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "ConceptB",
            None,
            None,
            vec![],
        )
        .await
        .map(|(record, _report)| record)
        .expect("create target entity");

    let pack = KgPack::new(rt.clone());
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    let registry = builder.build().expect("kg registry builds");
    rt.install_edge_rules(registry.all_edge_rules());

    // "depends_on" is a valid relation string but NOT in the concept->concept allowlist.
    let params = json!({
        "source_id": src_val.id.to_string(),
        "target_id": tgt_val.id.to_string(),
        "relation": "depends_on",
    });
    let result = pack.handle_link(&token, params, &registry).await;
    assert!(
        result.is_err(),
        "#486: depends_on on concept->concept should fail"
    );
    let err_msg = format!("{}", result.unwrap_err());
    // The enriched error must mention valid relations.
    assert!(
        err_msg.contains("Valid relations:"),
        "#486: error must contain 'Valid relations:'; got: {err_msg}"
    );
    // concept->concept includes extends; verify it appears in the suggestion.
    assert!(
        err_msg.contains("extends"),
        "#486: valid relations for concept->concept must include 'extends'; got: {err_msg}"
    );
    // The error should name the endpoint kinds.
    assert!(
        err_msg.contains("concept"),
        "#486: error must mention endpoint kinds; got: {err_msg}"
    );
}

#[tokio::test]
async fn link_invalid_relation_error_attributes_each_resolved_kind_to_short_id() {
    use crate::KgPack;
    use khive_runtime::{KhiveRuntime, VerbRegistryBuilder};

    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    let token = rt.authorize(khive_runtime::Namespace::local()).unwrap();
    let source = rt
        .create_entity_with_embedding_report(&token, "document", None, "Source", None, None, vec![])
        .await
        .map(|(record, _report)| record)
        .expect("create source document");
    let target = rt
        .create_entity_with_embedding_report(&token, "concept", None, "Target", None, None, vec![])
        .await
        .map(|(record, _report)| record)
        .expect("create target concept");
    let source_short: String = source.id.to_string().chars().take(8).collect();
    let target_short: String = target.id.to_string().chars().take(8).collect();

    let pack = KgPack::new(rt.clone());
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    let registry = builder.build().expect("kg registry builds");
    rt.install_edge_rules(registry.all_edge_rules());

    let error = pack
        .handle_link(
            &token,
            json!({
                "source_id": source.id.to_string(),
                "target_id": target.id.to_string(),
                "relation": "extends",
            }),
            &registry,
        )
        .await
        .expect_err("document->concept extends must be rejected")
        .to_string();

    assert!(
        error.contains(&format!("source {source_short} resolved as document")),
        "source id must be attributed to its resolved kind: {error}"
    );
    assert!(
        error.contains(&format!("target {target_short} resolved as concept")),
        "target id must be attributed to its resolved kind: {error}"
    );
}

#[tokio::test]
async fn link_invalid_relation_error_attributes_typed_entity_subtypes() {
    use crate::KgPack;
    use khive_pack_formal::FormalPack;
    use khive_runtime::{KhiveRuntime, VerbRegistryBuilder};

    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    let token = rt.authorize(khive_runtime::Namespace::local()).unwrap();
    let source = rt
        .create_entity_with_embedding_report(
            &token,
            "concept",
            Some("theorem"),
            "Src theorem",
            None,
            None,
            vec![],
        )
        .await
        .map(|(record, _report)| record)
        .expect("create typed source");
    let target = rt
        .create_entity_with_embedding_report(
            &token,
            "concept",
            Some("definition"),
            "Tgt definition",
            None,
            None,
            vec![],
        )
        .await
        .map(|(record, _report)| record)
        .expect("create typed target");
    let source_short: String = source.id.to_string().chars().take(8).collect();
    let target_short: String = target.id.to_string().chars().take(8).collect();

    let pack = KgPack::new(rt.clone());
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    builder.register(FormalPack::new(rt.clone()));
    let registry = builder.build().expect("kg+formal registry builds");
    rt.install_edge_rules(registry.all_edge_rules());

    let error = pack
        .handle_link(
            &token,
            json!({
                "source_id": source.id.to_string(),
                "target_id": target.id.to_string(),
                "relation": "implements",
            }),
            &registry,
        )
        .await
        .expect_err("concept/theorem->concept/definition implements must be rejected")
        .to_string();

    assert!(
        error.contains(&format!(
            "source {source_short} resolved as concept/theorem"
        )),
        "source label must carry the typed subtype: {error}"
    );
    assert!(
        error.contains(&format!(
            "target {target_short} resolved as concept/definition"
        )),
        "target label must carry the typed subtype: {error}"
    );
    assert!(
        error.contains("for concept/theorem\u{2192}concept/definition"),
        "relation description must name the typed pair: {error}"
    );
}

#[tokio::test]
async fn bulk_link_errors_receive_endpoint_attribution_in_both_modes() {
    use crate::KgPack;
    use khive_runtime::{KhiveRuntime, VerbRegistryBuilder};

    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    let token = rt.authorize(khive_runtime::Namespace::local()).unwrap();
    let concept_a = rt
        .create_entity_with_embedding_report(&token, "concept", None, "A", None, None, vec![])
        .await
        .map(|(record, _report)| record)
        .expect("create concept a");
    let concept_b = rt
        .create_entity_with_embedding_report(&token, "concept", None, "B", None, None, vec![])
        .await
        .map(|(record, _report)| record)
        .expect("create concept b");
    let document = rt
        .create_entity_with_embedding_report(&token, "document", None, "Doc", None, None, vec![])
        .await
        .map(|(record, _report)| record)
        .expect("create document");
    let doc_short: String = document.id.to_string().chars().take(8).collect();

    let pack = KgPack::new(rt.clone());
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    let registry = builder.build().expect("kg registry builds");
    rt.install_edge_rules(registry.all_edge_rules());

    // Entry 0 is legal, entry 1 is a duplicate of entry 0 (skipped by dedup,
    // shifting spec positions off caller indices), entry 2 is the allowlist
    // rejection — proving the attribution names the CALLER's entry index,
    // not the post-dedup spec position.
    let links = json!([
        {
            "source_id": concept_a.id.to_string(),
            "target_id": concept_b.id.to_string(),
            "relation": "extends",
        },
        {
            "source_id": concept_a.id.to_string(),
            "target_id": concept_b.id.to_string(),
            "relation": "extends",
        },
        {
            "source_id": document.id.to_string(),
            "target_id": concept_a.id.to_string(),
            "relation": "extends",
        },
    ]);

    let atomic_err = pack
        .handle_link(&token, json!({"links": links, "atomic": true}), &registry)
        .await
        .expect_err("atomic bulk with an illegal entry must be rejected")
        .to_string();
    assert!(
        atomic_err.contains("entry 2:"),
        "atomic error must name the caller's entry index across dedup skips: {atomic_err}"
    );
    assert!(
        atomic_err.contains(&format!("source {doc_short} resolved as document")),
        "atomic error must attribute the offending resolved endpoints: {atomic_err}"
    );

    let non_atomic = pack
        .handle_link(&token, json!({"links": links, "atomic": false}), &registry)
        .await
        .expect("non-atomic bulk returns per-entry errors");
    assert_eq!(
        non_atomic["created"], 1,
        "legal entry must still be created"
    );
    assert_eq!(non_atomic["failed"], 1, "illegal entry must fail");
    let entry_err = non_atomic["errors"][0]["error"]
        .as_str()
        .expect("error string");
    assert_eq!(
        non_atomic["errors"][0]["index"], 2,
        "non-atomic error must keep the caller's entry index"
    );
    assert!(
        entry_err.contains(&format!("source {doc_short} resolved as document")),
        "non-atomic error must attribute the resolved endpoints: {entry_err}"
    );
}

fn configured_kg_endpoint_test_surface() -> (
    khive_runtime::KhiveRuntime,
    khive_runtime::NamespaceToken,
    crate::KgPack,
    khive_runtime::VerbRegistry,
) {
    use crate::KgPack;
    use khive_runtime::{KhiveRuntime, Namespace, VerbRegistryBuilder};

    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    let registry = builder.build().expect("kg registry builds");
    rt.install_edge_rules(registry.all_edge_rules());
    let token = rt.authorize(Namespace::local()).expect("authorize local");
    let pack = KgPack::new(rt.clone());
    (rt, token, pack, registry)
}

async fn seed_entity_with_id(
    rt: &khive_runtime::KhiveRuntime,
    token: &khive_runtime::NamespaceToken,
    id: uuid::Uuid,
    kind: &str,
    name: &str,
) {
    let mut entity = khive_storage::Entity::new(token.namespace().as_str(), kind, name);
    entity.id = id;
    rt.entities(token)
        .expect("entity store")
        .upsert_entity(entity)
        .await
        .expect("seed fixed-id entity");
}

// #1606: symmetric relations use canonical UUID order for persistence and bulk
// duplicate detection, but validation diagnostics must retain caller order. The
// fixed IDs force target < source, which exposed both bulk modes reporting the
// reverse project->concept legal set before this regression fix.
#[tokio::test]
async fn bulk_link_symmetric_rejection_preserves_requested_pair_in_both_modes() {
    let (rt, token, pack, registry) = configured_kg_endpoint_test_surface();
    let concept_id =
        uuid::Uuid::parse_str("ffffffff-ffff-ffff-ffff-ffffffffffff").expect("high UUID");
    let project_id = uuid::Uuid::nil();
    assert!(project_id < concept_id, "test must exercise UUID reversal");
    seed_entity_with_id(&rt, &token, concept_id, "concept", "Concept source").await;
    seed_entity_with_id(&rt, &token, project_id, "project", "Project target").await;

    for atomic in [true, false] {
        let params = json!({
            "links": [{
                "source_id": concept_id.to_string(),
                "target_id": project_id.to_string(),
                "relation": "competes_with",
            }],
            "atomic": atomic,
        });
        let message = if atomic {
            pack.handle_link(&token, params, &registry)
                .await
                .expect_err("atomic bulk must reject concept competes_with project")
                .to_string()
        } else {
            let response = pack
                .handle_link(&token, params, &registry)
                .await
                .expect("non-atomic bulk reports entry failures in-band");
            response["errors"][0]["error"]
                .as_str()
                .expect("entry error string")
                .to_string()
        };

        // Bulk allowlist errors are now enriched like the singleton path; the
        // #1606 invariant is unchanged — the diagnostic must name the
        // caller-ordered pair, never the UUID-canonical reverse pair.
        assert!(
            message.contains("No valid relations exist for concept\u{2192}project"),
            "atomic={atomic} must diagnose the caller-ordered pair; got: {message}"
        );
        assert!(
            !message.contains("project\u{2192}concept") && !message.contains("project -> concept"),
            "atomic={atomic} must not diagnose the UUID-canonical reverse pair; got: {message}"
        );
    }
}

// #1606: attached edges always originate at the newly-created entity. A nil
// target UUID deterministically sorts before every v4 create UUID, proving that
// persistence canonicalization cannot reverse the pair used in the error.
#[tokio::test]
async fn create_attached_symmetric_edge_rejection_preserves_new_entity_as_source() {
    let (rt, token, pack, registry) = configured_kg_endpoint_test_surface();
    let project_id = uuid::Uuid::nil();
    seed_entity_with_id(&rt, &token, project_id, "project", "Project target").await;

    let response = pack
        .handle_create(
            &token,
            json!({
                "kind": "concept",
                "name": "Concept source",
                "skip_dedup_check": true,
                "edges": [{
                    "target_id": project_id.to_string(),
                    "relation": "competes_with",
                }],
            }),
            &registry,
        )
        .await
        .expect("entity creation succeeds with attached-edge failure reported in-band");

    let created_id = uuid::Uuid::parse_str(response["id"].as_str().expect("created entity id"))
        .expect("created entity UUID");
    assert!(
        project_id < created_id,
        "test must exercise persistence canonicalization"
    );
    let message = response["edge_errors"][0]["error"]
        .as_str()
        .expect("attached-edge error string");
    assert!(
        message.contains(
            "currently legal relations for concept -> project under the loaded endpoint rules: none"
        ),
        "attached-edge error must diagnose new entity -> requested target; got: {message}"
    );
    assert!(
        !message.contains("currently legal relations for project -> concept"),
        "attached-edge error must not diagnose the UUID-canonical reverse pair; got: {message}"
    );
}

// ── Regression: ensure_note_kind must not disclose foreign note metadata ───────

#[tokio::test]
async fn ensure_note_kind_rejects_foreign_note_before_kind_check() {
    use super::ensure_note_kind;
    use khive_runtime::{KhiveRuntime, RuntimeError};
    use khive_types::Namespace;

    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    let ns_a = rt.authorize(Namespace::parse("ns-a").unwrap()).unwrap();
    let ns_b = rt.authorize(Namespace::parse("ns-b").unwrap()).unwrap();
    let foreign = rt
        .create_note(&ns_b, "observation", None, "foreign", None, None, vec![])
        .await
        .unwrap();

    // All expected_kind values must yield opaque NotFound — no kind leakage.
    for expected in [Some("observation"), Some("task"), None] {
        let err = ensure_note_kind(&rt, &ns_a, foreign.id, expected)
            .await
            .unwrap_err();
        assert!(
            matches!(err, RuntimeError::NotFound(_)),
            "foreign note preflight must be NotFound, got {err:?}"
        );
        assert!(
            err.to_string().contains("not found in this namespace"),
            "error message must be opaque, got {err}"
        );
    }
}

#[tokio::test]
async fn list_thread_filter_distinguishes_full_uuid_and_rejects_ambiguous_prefix() {
    use crate::KgPack;
    use khive_runtime::{KhiveRuntime, Namespace, VerbRegistryBuilder};

    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    let token = rt.authorize(Namespace::local()).unwrap();
    let first_thread = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
    let second_thread = "aaaaaaaa-cccc-dddd-eeee-ffffffffffff";

    // The thread-prefix resolver scans ONLY message notes (PR #1623 round 3),
    // so both seed rows are messages — a same-shaped observation row below
    // proves the message-scope binding excludes it.
    for (content, thread_id) in [
        ("first shared-prefix thread", first_thread),
        ("second shared-prefix thread", second_thread),
    ] {
        rt.create_note(
            &token,
            "message",
            None,
            content,
            None,
            Some(serde_json::json!({"thread_id": thread_id})),
            vec![],
        )
        .await
        .expect("create threaded note");
    }
    rt.create_note(
        &token,
        "observation",
        None,
        "non-message decoy sharing the same prefix",
        None,
        Some(serde_json::json!({"thread_id": "aaaaaaaa-9999-4000-8000-000000000003"})),
        vec![],
    )
    .await
    .expect("create decoy observation");

    let pack = KgPack::new(rt.clone());
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt));
    let registry = builder.build().expect("registry build");

    let exact = pack
        .handle_list(
            &token,
            serde_json::json!({"kind": "note", "thread_id": first_thread}),
            &registry,
        )
        .await
        .expect("full thread UUID filter");
    let exact = list_items(&exact);
    assert_eq!(exact.len(), 1, "full UUID must identify only one thread");
    assert_eq!(exact[0]["properties"]["thread_id"], first_thread);

    let error = pack
        .handle_list(
            &token,
            serde_json::json!({"kind": "note", "thread_id": "aaaaaaaa"}),
            &registry,
        )
        .await
        .expect_err(
            "shared prefix across two MESSAGE threads must be ambiguous; the \
                     observation decoy must not be counted",
        );
    let message = error.to_string();
    assert!(message.contains("ambiguous thread_id prefix"), "{message}");
    assert!(message.contains("one exact thread"), "{message}");
}

// Regression: list(kind=note, thread_id=<filter>) must not panic when a stored
// thread_id contains a multi-byte UTF-8 character whose second byte falls at
// byte index 8. The old code used `stored[..8]` (a byte-index slice) which
// panics when byte 8 is not a char boundary. Non-UUID legacy labels now take
// exact-match-only behavior, so the malformed stored value safely cannot match
// an unrelated filter.
#[tokio::test]
async fn list_note_thread_filter_non_ascii_stored_no_panic() {
    use crate::KgPack;
    use khive_runtime::{KhiveRuntime, Namespace, VerbRegistryBuilder};

    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    let token = rt.authorize(Namespace::local()).unwrap();

    // "1234567α": 7 ASCII bytes then α (U+03B1, 2 bytes) = 9 total bytes.
    // Byte index 8 is the second byte of α, not a char boundary.
    // The old code reached stored[..8] here and panicked.
    let non_ascii_thread = "1234567\u{03B1}";

    rt.create_note(
        &token,
        "observation",
        None,
        "note with non-ASCII thread_id",
        None,
        Some(serde_json::json!({"thread_id": non_ascii_thread})),
        vec![],
    )
    .await
    .expect("create note with non-ASCII thread_id");

    let pack = KgPack::new(rt.clone());
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");

    // Filter with a different non-UUID string so exact equality fails. On the
    // old code, stored[..8] on "1234567α" panicked; now it safely returns no
    // match without entering UUID-prefix logic.
    let result = pack
        .handle_list(
            &token,
            serde_json::json!({"kind": "note", "thread_id": "1234567z"}),
            &registry,
        )
        .await;

    assert!(
        result.is_ok(),
        "list with non-ASCII stored thread_id must not panic; got: {:?}",
        result.err()
    );
    let response = result.unwrap();
    assert!(
        list_items(&response).is_empty(),
        "no note should match an unrelated legacy thread label"
    );
}

// Complement: exact-match on a non-ASCII thread_id must still return the note
// (the exact-equality branch fires before any byte slicing).
#[tokio::test]
async fn list_note_thread_filter_non_ascii_exact_match() {
    use crate::KgPack;
    use khive_runtime::{KhiveRuntime, Namespace, VerbRegistryBuilder};

    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    let token = rt.authorize(Namespace::local()).unwrap();

    let non_ascii_thread = "1234567\u{03B1}";

    rt.create_note(
        &token,
        "observation",
        None,
        "note with non-ASCII thread_id exact",
        None,
        Some(serde_json::json!({"thread_id": non_ascii_thread})),
        vec![],
    )
    .await
    .expect("create note");

    let pack = KgPack::new(rt.clone());
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");

    let result = pack
        .handle_list(
            &token,
            serde_json::json!({"kind": "note", "thread_id": non_ascii_thread}),
            &registry,
        )
        .await
        .expect("exact-match list must succeed");

    let arr = list_items(&result);
    assert_eq!(
        arr.len(),
        1,
        "exact-match on non-ASCII thread_id must return the note"
    );
}

// ---- Weight validation tests (KG-AUD-002) ----

#[test]
fn validate_weight_rejects_negative() {
    use super::validate_weight;
    let err = validate_weight(Some(-0.1)).unwrap_err();
    assert!(
        err.to_string().contains("[0.0, 1.0]"),
        "error must mention valid range; got: {err}"
    );
}

#[test]
fn validate_weight_rejects_above_one() {
    use super::validate_weight;
    let err = validate_weight(Some(1.1)).unwrap_err();
    assert!(
        err.to_string().contains("[0.0, 1.0]"),
        "error must mention valid range; got: {err}"
    );
}

#[test]
fn validate_weight_rejects_nan() {
    use super::validate_weight;
    let err = validate_weight(Some(f64::NAN)).unwrap_err();
    assert!(
        err.to_string().contains("finite"),
        "error must mention finite; got: {err}"
    );
}

#[test]
fn validate_weight_rejects_infinity() {
    use super::validate_weight;
    let err = validate_weight(Some(f64::INFINITY)).unwrap_err();
    assert!(
        err.to_string().contains("finite"),
        "error must mention finite; got: {err}"
    );
}

#[test]
fn validate_weight_accepts_valid_range() {
    use super::validate_weight;
    assert_eq!(validate_weight(None).unwrap(), 1.0);
    assert_eq!(validate_weight(Some(0.0)).unwrap(), 0.0);
    assert_eq!(validate_weight(Some(0.5)).unwrap(), 0.5);
    assert_eq!(validate_weight(Some(1.0)).unwrap(), 1.0);
}

// Regression: update(id=<note>, description=...) must return an explicit error,
// not silently drop the field and return ok:true with stale content.
// The silent-drop was the original bug: description is an entity-only field;
// passing it on a note caused updated_at to bump while content stayed unchanged.
#[tokio::test]
async fn update_note_with_entity_field_description_returns_error() {
    use crate::KgPack;
    use khive_runtime::{KhiveRuntime, VerbRegistryBuilder};

    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    let token = rt.authorize(khive_runtime::Namespace::local()).unwrap();

    // Create a note with known content.
    let note = rt
        .create_note(
            &token,
            "observation",
            None,
            "original content",
            None,
            None,
            vec![],
        )
        .await
        .expect("create note");

    let pack = KgPack::new(rt.clone());
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");

    // Attempt to update the note using the entity-only field `description`.
    let result = pack
        .handle_update(
            &token,
            json!({ "id": note.id.to_string(), "description": "should be rejected" }),
            &registry,
        )
        .await;

    assert!(
        result.is_err(),
        "update note with entity-only field 'description' must return an error, got ok"
    );
    let err_msg = format!("{}", result.unwrap_err());
    assert!(
        err_msg.contains("description"),
        "error must name the invalid field 'description'; got: {err_msg}"
    );
    assert!(
        err_msg.contains("content"),
        "error must list 'content' as a valid note field; got: {err_msg}"
    );

    // Confirm note content is unchanged after the rejected update.
    let unchanged = rt
        .notes(&token)
        .unwrap()
        .get_note(note.id)
        .await
        .unwrap()
        .expect("note must still exist");
    assert_eq!(
        unchanged.content, "original content",
        "note content must be unchanged after rejected update"
    );
}

// Regression (symmetric): update(id=<entity>, content=...) must return an
// explicit error — `content` is a note-only field.
#[tokio::test]
async fn update_entity_with_note_field_content_returns_error() {
    use crate::KgPack;
    use khive_runtime::{KhiveRuntime, VerbRegistryBuilder};

    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    let token = rt.authorize(khive_runtime::Namespace::local()).unwrap();

    let entity = rt
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "MyEntity",
            None,
            None,
            vec![],
        )
        .await
        .map(|(record, _report)| record)
        .expect("create entity");

    let pack = KgPack::new(rt.clone());
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");

    let result = pack
        .handle_update(
            &token,
            json!({ "id": entity.id.to_string(), "content": "should be rejected" }),
            &registry,
        )
        .await;

    assert!(
        result.is_err(),
        "update entity with note-only field 'content' must return an error, got ok"
    );
    let err_msg = format!("{}", result.unwrap_err());
    assert!(
        err_msg.contains("content"),
        "error must name the invalid field 'content'; got: {err_msg}"
    );
    assert!(
        err_msg.contains("description"),
        "error must list 'description' as a valid entity field; got: {err_msg}"
    );

    // Confirm entity name is unchanged after the rejected update.
    let unchanged = rt
        .get_entity(&token, entity.id)
        .await
        .expect("get_entity must not fail");
    assert_eq!(
        unchanged.name, "MyEntity",
        "entity name must be unchanged after rejected update"
    );
}

// Regression (edge branch): update(id=<edge>, description=...) must return an
// explicit error — edges only accept relation, weight, properties.
#[tokio::test]
async fn update_edge_with_non_edge_field_returns_error() {
    use crate::KgPack;
    use khive_runtime::{KhiveRuntime, VerbRegistryBuilder};
    use khive_types::EdgeRelation;

    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    let token = rt.authorize(khive_runtime::Namespace::local()).unwrap();

    let src = rt
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "SrcConcept",
            None,
            None,
            vec![],
        )
        .await
        .map(|(record, _report)| record)
        .expect("create source entity");
    let tgt = rt
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "TgtConcept",
            None,
            None,
            vec![],
        )
        .await
        .map(|(record, _report)| record)
        .expect("create target entity");
    let edge = rt
        .link(&token, src.id, tgt.id, EdgeRelation::Extends, 0.8, None)
        .await
        .expect("create edge");

    let pack = KgPack::new(rt.clone());
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");

    // Attempt to update the edge using the non-edge field `description`.
    let result = pack
        .handle_update(
            &token,
            json!({ "id": edge.id.to_string(), "description": "should be rejected" }),
            &registry,
        )
        .await;

    assert!(
        result.is_err(),
        "update edge with non-edge field 'description' must return an error, got ok"
    );
    let err_msg = format!("{}", result.unwrap_err());
    assert!(
        err_msg.contains("description"),
        "error must name the invalid field 'description'; got: {err_msg}"
    );
    assert!(
        err_msg.contains("relation"),
        "error must list 'relation' as a valid edge field; got: {err_msg}"
    );

    // Confirm the edge is unchanged after the rejected update.
    let unchanged = rt
        .get_edge(&token, edge.id.into())
        .await
        .expect("get_edge must not fail")
        .expect("edge must still exist");
    assert_eq!(
        unchanged.weight, 0.8,
        "edge weight must be unchanged after rejected update"
    );
}

// khive#1213: `update(id=<edge>, relation="competes_with", ...)` that collides with an
// already soft-deleted canonical survivor must return that survivor as-is — including its
// non-null `deleted_at` — rather than resurrecting the tombstone (ADR-039 DO NOTHING).
#[tokio::test]
async fn update_edge_symmetric_conflict_returns_tombstoned_survivor_with_deleted_at() {
    use crate::KgPack;
    use khive_runtime::{KhiveRuntime, VerbRegistryBuilder};
    use khive_types::EdgeRelation;

    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    let token = rt.authorize(khive_runtime::Namespace::local()).unwrap();

    let a = rt
        .create_entity_with_embedding_report(&token, "concept", None, "A", None, None, vec![])
        .await
        .map(|(record, _report)| record)
        .expect("create a");
    let b = rt
        .create_entity_with_embedding_report(&token, "concept", None, "B", None, None, vec![])
        .await
        .map(|(record, _report)| record)
        .expect("create b");

    let requested = rt
        .link(&token, a.id, b.id, EdgeRelation::Extends, 0.2, None)
        .await
        .expect("create requested edge");

    let canonical = rt
        .link(&token, a.id, b.id, EdgeRelation::CompetesWith, 0.6, None)
        .await
        .expect("create canonical edge");
    rt.delete_edge(&token, canonical.id.into(), false)
        .await
        .expect("soft-delete canonical edge");

    let pack = KgPack::new(rt.clone());
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");

    let result = pack
        .handle_update(
            &token,
            json!({
                "id": requested.id.to_string(),
                "relation": "competes_with",
                "weight": 0.9,
            }),
            &registry,
        )
        .await
        .expect("update must succeed by absorbing into the tombstoned survivor");

    let returned_id = result["id"].as_str().expect("returned id");
    assert_eq!(
        returned_id,
        canonical.id.to_string(),
        "the returned edge must be the surviving canonical row, not the discarded request: {result}"
    );
    assert!(
        !result["deleted_at"].is_null(),
        "the returned edge must retain the survivor's non-null deleted_at — absorbing a \
         conflicting update must not resurrect a tombstone: {result}"
    );
    assert_eq!(
        result["weight"], 0.6,
        "the survivor's own weight must be preserved, not overwritten by the discarded \
         request's patch: {result}"
    );
}

#[tokio::test]
async fn update_note_tags_replaces_created_tags_and_preserves_unrelated_properties() {
    let (_, token, pack, registry) = configured_kg_pack().await;
    let note = pack
        .handle_create(
            &token,
            json!({
                "kind": "observation",
                "content": "note content unchanged",
                "tags": ["queued", "old"],
                "properties": {"keep": {"value": 7}},
            }),
            &registry,
        )
        .await
        .expect("create note");
    assert_eq!(note["properties"]["tags"], json!(["queued", "old"]));

    let updated = pack
        .handle_update(
            &token,
            json!({"id": note["id"], "tags": ["active", "rust"]}),
            &registry,
        )
        .await
        .expect("replace note tags");
    assert_eq!(updated["properties"]["tags"], json!(["active", "rust"]));
    let fetched = pack
        .handle_get(&token, &token, json!({"id": note["id"]}), &registry)
        .await
        .expect("read updated note");
    assert_eq!(
        fetched["properties"],
        json!({"tags": ["active", "rust"], "keep": {"value": 7}})
    );
    assert_eq!(fetched["content"], "note content unchanged");
    assert_eq!(fetched["tags"], json!(["active", "rust"]));
}

#[tokio::test]
async fn update_note_omitted_tags_preserves_tags_while_patching_other_fields() {
    let (_, token, pack, registry) = configured_kg_pack().await;
    let note = pack
        .handle_create(
            &token,
            json!({
                "kind": "observation", "content": "before", "tags": ["queued"],
                "properties": {"keep": 7},
            }),
            &registry,
        )
        .await
        .unwrap();
    pack.handle_update(
        &token,
        json!({"id": note["id"], "content": "after", "properties": {"added": true}}),
        &registry,
    )
    .await
    .expect("update other fields without tags");
    let fetched = pack
        .handle_get(&token, &token, json!({"id": note["id"]}), &registry)
        .await
        .unwrap();
    assert_eq!(fetched["content"], "after");
    assert_eq!(
        fetched["properties"],
        json!({"tags": ["queued"], "keep": 7, "added": true})
    );
}

#[tokio::test]
async fn update_note_empty_tags_clears_created_tags() {
    let (_, token, pack, registry) = configured_kg_pack().await;
    let note = pack
        .handle_create(
            &token,
            json!({"kind": "observation", "content": "clear tags", "tags": ["queued"], "properties": {"keep": 7}}),
            &registry,
        )
        .await
        .unwrap();
    pack.handle_update(&token, json!({"id": note["id"], "tags": []}), &registry)
        .await
        .expect("clear note tags");
    let fetched = pack
        .handle_get(&token, &token, json!({"id": note["id"]}), &registry)
        .await
        .unwrap();
    assert_eq!(fetched["properties"], json!({"tags": [], "keep": 7}));
    assert_eq!(fetched["tags"], json!([]));
}

#[tokio::test]
async fn update_entity_tags_still_replace_preserve_and_clear() {
    let (_, token, pack, registry) = configured_kg_pack().await;
    let entity = pack
        .handle_create(
            &token,
            json!({
                "kind": "concept", "name": "tagged entity", "tags": ["queued", "old"],
                "properties": {"keep": 7}, "skip_dedup_check": true,
            }),
            &registry,
        )
        .await
        .unwrap();
    for (patch, expected) in [
        (
            json!({"id": entity["id"], "tags": ["active"]}),
            json!(["active"]),
        ),
        (
            json!({"id": entity["id"], "name": "renamed entity"}),
            json!(["active"]),
        ),
        (json!({"id": entity["id"], "tags": []}), json!([])),
    ] {
        pack.handle_update(&token, patch, &registry).await.unwrap();
        let fetched = pack
            .handle_get(&token, &token, json!({"id": entity["id"]}), &registry)
            .await
            .unwrap();
        assert_eq!(fetched["tags"], expected);
        assert_eq!(fetched["properties"], json!({"keep": 7}));
    }
}

#[tokio::test]
async fn update_note_properties_tags_route_still_replaces_and_clears() {
    let (_, token, pack, registry) = configured_kg_pack().await;
    let note = pack
        .handle_create(
            &token,
            json!({"kind": "observation", "content": "nested tags", "tags": ["queued"], "properties": {"keep": 7}}),
            &registry,
        )
        .await
        .unwrap();
    for tags in [json!(["nested"]), json!([])] {
        pack.handle_update(
            &token,
            json!({"id": note["id"], "properties": {"tags": tags, "added": true}}),
            &registry,
        )
        .await
        .expect("patch existing properties.tags route");
        let fetched = pack
            .handle_get(&token, &token, json!({"id": note["id"]}), &registry)
            .await
            .unwrap();
        assert_eq!(
            fetched["properties"],
            json!({"tags": tags, "keep": 7, "added": true})
        );
    }
}

#[tokio::test]
async fn update_note_top_level_tags_override_properties_tags_including_empty() {
    let (_, token, pack, registry) = configured_kg_pack().await;
    for tags in [json!(["top-level"]), json!([])] {
        let note = pack
            .handle_create(
                &token,
                json!({"kind": "observation", "content": "conflicting tags", "tags": ["queued"], "properties": {"keep": 7}}),
                &registry,
            )
            .await
            .unwrap();
        pack.handle_update(
            &token,
            json!({"id": note["id"], "tags": tags, "properties": {"tags": ["nested"], "added": true}}),
            &registry,
        )
        .await
        .expect("top-level tags win over nested tags");
        let fetched = pack
            .handle_get(&token, &token, json!({"id": note["id"]}), &registry)
            .await
            .unwrap();
        assert_eq!(
            fetched["properties"],
            json!({"tags": tags, "keep": 7, "added": true})
        );
    }
}

#[tokio::test]
async fn update_note_tags_are_normalized_before_hook_and_hook_changes_are_preserved() {
    use khive_runtime::{
        KhiveRuntime, KindHook, NamespaceToken, PackRuntime, RuntimeError, VerbRegistry,
        VerbRegistryBuilder,
    };
    use khive_types::{HandlerDef, Pack};
    use serde_json::Value;
    use std::sync::{Arc, Mutex};

    #[derive(Debug, Default)]
    struct TagHook(Mutex<Vec<Value>>);

    #[async_trait::async_trait]
    impl KindHook for TagHook {
        async fn prepare_create(
            &self,
            _: &KhiveRuntime,
            _: &mut Value,
        ) -> Result<(), RuntimeError> {
            Ok(())
        }

        async fn normalize_note_update(
            &self,
            _: &KhiveRuntime,
            _: &NamespaceToken,
            _: &khive_storage::Note,
            args: &mut Value,
        ) -> Result<(), RuntimeError> {
            self.0.lock().unwrap().push(args.clone());
            args["properties"]["tags"] = json!(["hook-approved"]);
            args["properties"]["hook_seen"] = json!(true);
            Ok(())
        }
    }

    struct TagHookPack(Arc<TagHook>);

    impl Pack for TagHookPack {
        const NAME: &'static str = "tag-update-test";
        const NOTE_KINDS: &'static [&'static str] = &["tag_hook_note"];
        const ENTITY_KINDS: &'static [&'static str] = &[];
        const HANDLERS: &'static [HandlerDef] = &[];
    }

    #[async_trait::async_trait]
    impl PackRuntime for TagHookPack {
        fn name(&self) -> &str {
            Self::NAME
        }
        fn note_kinds(&self) -> &'static [&'static str] {
            Self::NOTE_KINDS
        }
        fn entity_kinds(&self) -> &'static [&'static str] {
            Self::ENTITY_KINDS
        }
        fn handlers(&self) -> &'static [HandlerDef] {
            Self::HANDLERS
        }
        fn kind_hook(&self, kind: &str) -> Option<Arc<dyn KindHook>> {
            (kind == "tag_hook_note").then(|| self.0.clone() as Arc<dyn KindHook>)
        }
        async fn dispatch(
            &self,
            _: &str,
            _: Value,
            _: &VerbRegistry,
            _: &NamespaceToken,
        ) -> Result<Value, RuntimeError> {
            unreachable!()
        }
    }

    let (rt, token, pack, _) = configured_kg_pack().await;
    let hook = Arc::new(TagHook::default());
    let mut builder = VerbRegistryBuilder::new();
    builder.register(crate::KgPack::new(rt));
    builder.register(TagHookPack(hook.clone()));
    let registry = builder.build().unwrap();
    for tags in [json!(["top-level"]), json!([])] {
        let note = pack
            .handle_create(
                &token,
                json!({"kind": "tag_hook_note", "content": "hook tags", "tags": ["queued"], "properties": {"keep": 7}}),
                &registry,
            )
            .await
            .unwrap();
        pack.handle_update(
            &token,
            json!({"id": note["id"], "tags": tags, "properties": {"tags": ["nested"], "added": true}}),
            &registry,
        )
        .await
        .unwrap();
        let seen = hook.0.lock().unwrap().last().unwrap().clone();
        assert!(seen.get("tags").is_none());
        assert_eq!(seen["properties"], json!({"tags": tags, "added": true}));
        let fetched = pack
            .handle_get(&token, &token, json!({"id": note["id"]}), &registry)
            .await
            .unwrap();
        assert_eq!(
            fetched["properties"],
            json!({"tags": ["hook-approved"], "keep": 7, "added": true, "hook_seen": true})
        );
    }
    assert_eq!(hook.0.lock().unwrap().len(), 2);
}

// MEDIUM regression: update(entity_id, salience=...) must return an explicit
// error — salience is a note-only field and was silently dropped on entities.
#[tokio::test]
async fn update_entity_with_note_field_salience_returns_error() {
    use crate::KgPack;
    use khive_runtime::{KhiveRuntime, VerbRegistryBuilder};

    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    let token = rt.authorize(khive_runtime::Namespace::local()).unwrap();

    let entity = rt
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "SalienceEntity",
            None,
            None,
            vec![],
        )
        .await
        .map(|(record, _report)| record)
        .expect("create entity");

    let pack = KgPack::new(rt.clone());
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");

    let result = pack
        .handle_update(
            &token,
            json!({ "id": entity.id.to_string(), "salience": 0.9 }),
            &registry,
        )
        .await;

    assert!(
        result.is_err(),
        "update entity with note-only field 'salience' must return an error, got ok"
    );
    let err_msg = format!("{}", result.unwrap_err());
    assert!(
        err_msg.contains("salience"),
        "error must name the invalid field 'salience'; got: {err_msg}"
    );
    assert!(
        err_msg.contains("description"),
        "error must list 'description' as a valid entity field; got: {err_msg}"
    );

    // Confirm entity name is unchanged.
    let unchanged = rt
        .get_entity(&token, entity.id)
        .await
        .expect("get_entity must not fail");
    assert_eq!(
        unchanged.name, "SalienceEntity",
        "entity name must be unchanged after rejected update"
    );
}

// ── #764: create's embedding_content wiring ─────────────────────────────────

struct WarningEmbeddingService;

#[async_trait::async_trait]
impl lattice_embed::EmbeddingService for WarningEmbeddingService {
    async fn embed(
        &self,
        texts: &[String],
        _model: lattice_embed::EmbeddingModel,
    ) -> Result<Vec<Vec<f32>>, lattice_embed::EmbedError> {
        Ok(vec![vec![1.0]; texts.len()])
    }

    fn supports_model(&self, _model: lattice_embed::EmbeddingModel) -> bool {
        true
    }

    fn name(&self) -> &'static str {
        "warning-test"
    }
}

struct WarningEmbedderProvider;

#[async_trait::async_trait]
impl khive_runtime::EmbedderProvider for WarningEmbedderProvider {
    fn name(&self) -> &str {
        "warning-test"
    }

    fn dimensions(&self) -> usize {
        1
    }

    async fn build(
        &self,
    ) -> Result<std::sync::Arc<dyn lattice_embed::EmbeddingService>, khive_runtime::RuntimeError>
    {
        Ok(std::sync::Arc::new(WarningEmbeddingService))
    }
}

struct BarrierEmbeddingService {
    started: std::sync::Arc<tokio::sync::Notify>,
    release: std::sync::Arc<tokio::sync::Notify>,
}

#[async_trait::async_trait]
impl lattice_embed::EmbeddingService for BarrierEmbeddingService {
    async fn embed(
        &self,
        texts: &[String],
        _model: lattice_embed::EmbeddingModel,
    ) -> Result<Vec<Vec<f32>>, lattice_embed::EmbedError> {
        self.started.notify_one();
        self.release.notified().await;
        Ok(vec![vec![1.0]; texts.len()])
    }

    fn supports_model(&self, _model: lattice_embed::EmbeddingModel) -> bool {
        true
    }

    fn name(&self) -> &'static str {
        "registry-snapshot-barrier"
    }
}

struct BarrierEmbedderProvider {
    started: std::sync::Arc<tokio::sync::Notify>,
    release: std::sync::Arc<tokio::sync::Notify>,
}

#[async_trait::async_trait]
impl khive_runtime::EmbedderProvider for BarrierEmbedderProvider {
    fn name(&self) -> &str {
        "registry-snapshot-barrier"
    }

    fn dimensions(&self) -> usize {
        1
    }

    async fn build(
        &self,
    ) -> Result<std::sync::Arc<dyn lattice_embed::EmbeddingService>, khive_runtime::RuntimeError>
    {
        Ok(std::sync::Arc::new(BarrierEmbeddingService {
            started: std::sync::Arc::clone(&self.started),
            release: std::sync::Arc::clone(&self.release),
        }))
    }
}

struct LateShortBudgetProvider;

#[async_trait::async_trait]
impl khive_runtime::EmbedderProvider for LateShortBudgetProvider {
    fn name(&self) -> &str {
        "multilingual-e5-base"
    }

    fn dimensions(&self) -> usize {
        1
    }

    async fn build(
        &self,
    ) -> Result<std::sync::Arc<dyn lattice_embed::EmbeddingService>, khive_runtime::RuntimeError>
    {
        Ok(std::sync::Arc::new(WarningEmbeddingService))
    }
}

#[tokio::test]
async fn create_dispatch_emits_embedding_truncation_advisory() {
    use crate::KgPack;
    use khive_runtime::{KhiveRuntime, VerbRegistryBuilder};

    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    rt.register_embedder(WarningEmbedderProvider);
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt));
    let registry = builder.build().expect("registry build");

    let truncated = registry
        .dispatch(
            "create",
            json!({
                "kind": "concept",
                "name": "warning target",
                "description": "x".repeat(lattice_embed::MAX_TEXT_BYTES),
                "skip_dedup_check": true,
            }),
        )
        .await
        .expect("over-limit create");
    let warnings = truncated["warnings"].as_array().expect("warnings array");
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].as_str().unwrap().contains("truncated"));

    let updated = registry
        .dispatch(
            "update",
            json!({
                "kind": "entity",
                "id": truncated["id"],
                "description": "y".repeat(lattice_embed::MAX_TEXT_BYTES + 1),
            }),
        )
        .await
        .expect("over-limit update");
    assert_eq!(
        updated["description"].as_str().map(str::len),
        Some(lattice_embed::MAX_TEXT_BYTES + 1),
        "the stored and FTS-indexed source remains complete"
    );
    assert!(
        updated["warnings"]
            .as_array()
            .is_some_and(|warnings| warnings.len() == 1),
        "a successful over-limit update must report actual truncation: {updated:?}"
    );

    let normal = registry
        .dispatch(
            "create",
            json!({
                "kind": "concept",
                "name": "normal target",
                "skip_dedup_check": true,
            }),
        )
        .await
        .expect("normal create");
    assert!(
        normal.get("warnings").is_none(),
        "normal input must not emit an advisory"
    );
}

#[tokio::test]
async fn create_dispatch_uses_registry_snapshot_taken_before_embedding() {
    use crate::KgPack;
    use khive_runtime::{KhiveRuntime, VerbRegistryBuilder};

    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    let started = std::sync::Arc::new(tokio::sync::Notify::new());
    let release = std::sync::Arc::new(tokio::sync::Notify::new());
    rt.register_embedder(BarrierEmbedderProvider {
        started: std::sync::Arc::clone(&started),
        release: std::sync::Arc::clone(&release),
    });
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");

    let create = registry.dispatch(
        "create",
        json!({
            "kind": "concept",
            "name": "x".repeat(lattice_embed::MAX_TEXT_BYTES),
            "skip_dedup_check": true,
        }),
    );
    let mutate_registry = async {
        started.notified().await;
        rt.register_embedder(LateShortBudgetProvider);
        release.notify_one();
    };
    let (response, ()) = tokio::join!(create, mutate_registry);
    let response = response.expect("create using the captured registry model set");

    assert!(
        response.get("warnings").is_none(),
        "the late E5 provider was outside this write's dispatch snapshot, so it must not affect the warning: {response:?}"
    );
}

/// A note create with a proper-prefix `embedding_content` must succeed and
/// store the full `content`; the override is a runtime-layer concern
/// (covered by `khive-runtime`'s own unit tests) — this proves the handler
/// forwards the field rather than dropping or misrouting it.
#[tokio::test]
async fn create_note_forwards_embedding_content_and_stores_full_content() {
    use crate::KgPack;
    use khive_runtime::{KhiveRuntime, Namespace, VerbRegistryBuilder};

    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");
    let _token = rt.authorize(Namespace::local()).expect("authorize local");

    let full = "head sentinel plus a long tail sentinel beyond any cap";
    let head = &full[.."head sentinel".len()];

    let resp = registry
        .dispatch(
            "create",
            json!({
                "kind": "observation",
                "content": full,
                "embedding_content": head,
            }),
        )
        .await
        .expect("proper-prefix embedding_content must be accepted");
    assert_eq!(
        resp["content"], full,
        "stored content must be the full text"
    );
}

/// `embedding_content` is only meaningful for a singleton `kind=note` create;
/// supplying it alongside an entity kind must be rejected before any write.
#[tokio::test]
async fn create_entity_rejects_embedding_content() {
    use crate::KgPack;
    use khive_runtime::{KhiveRuntime, Namespace, VerbRegistryBuilder};

    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");
    let _token = rt.authorize(Namespace::local()).expect("authorize local");

    let err = registry
        .dispatch(
            "create",
            json!({
                "kind": "project",
                "name": "should-not-be-created",
                "embedding_content": "irrelevant",
            }),
        )
        .await
        .expect_err("embedding_content on an entity create must be rejected");
    assert!(
        format!("{err}").contains("embedding_content"),
        "error must name the offending field: {err}"
    );

    let list = registry
        .dispatch("list", json!({"kind": "project", "limit": 10}))
        .await
        .expect("list ok");
    assert_eq!(
        list_items(&list).len(),
        0,
        "rejected create must leave no entity behind"
    );
}

/// `embedding_content` is not supported for bulk `items` create — supplying
/// it at the top level alongside `items` must be rejected before any write.
#[tokio::test]
async fn create_bulk_items_rejects_top_level_embedding_content() {
    use crate::KgPack;
    use khive_runtime::{KhiveRuntime, Namespace, VerbRegistryBuilder};

    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");
    let _token = rt.authorize(Namespace::local()).expect("authorize local");

    let err = registry
        .dispatch(
            "create",
            json!({
                "items": [{"kind": "concept", "name": "should-not-be-created"}],
                "embedding_content": "irrelevant",
            }),
        )
        .await
        .expect_err("embedding_content alongside bulk items must be rejected");
    assert!(
        format!("{err}").contains("embedding_content"),
        "error must name the offending field: {err}"
    );
}

// Shared by the `decision precedes decision` tests below: builds the KG
// registry and installs its composed edge rules (the same rule set the
// production MCP server runs under), so negative cases prove the
// `decision`->`decision` exception stays kind-specific rather than merely
// exercising the base entity-only rule against an unconfigured runtime.
async fn configured_kg_pack() -> (
    khive_runtime::KhiveRuntime,
    khive_runtime::NamespaceToken,
    crate::KgPack,
    khive_runtime::VerbRegistry,
) {
    use crate::KgPack;
    use khive_runtime::VerbRegistryBuilder;

    let rt = khive_runtime::KhiveRuntime::memory().expect("in-memory runtime");
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    let registry = builder.build().expect("kg registry builds");
    rt.install_edge_rules(registry.all_edge_rules());
    let token = rt.authorize(khive_runtime::Namespace::local()).unwrap();
    let pack = KgPack::new(rt.clone());
    (rt, token, pack, registry)
}

#[tokio::test]
async fn create_and_delete_return_post_commit_degradations_with_committed_ids() {
    use uuid::Uuid;

    let (rt, token, pack, registry) = configured_kg_pack().await;
    let mut writer = rt.sql().writer().await.unwrap();
    writer
        .execute_script(
            "CREATE TRIGGER reject_note_created_event BEFORE INSERT ON events \
             WHEN NEW.kind = 'note_created' \
             BEGIN SELECT RAISE(ABORT, 'injected created-event failure'); END;"
                .into(),
        )
        .await
        .unwrap();
    drop(writer);

    let created = pack
        .handle_create(
            &token,
            json!({
                "kind": "observation",
                "content": "committed note with degraded telemetry",
                "skip_dedup_check": true,
            }),
            &registry,
        )
        .await
        .expect("create response must retain the committed id");
    let id = Uuid::parse_str(created["id"].as_str().unwrap()).unwrap();
    assert_eq!(
        created["post_commit_degradations"][0]["stage"],
        "event_append"
    );
    assert!(rt
        .notes(&token)
        .unwrap()
        .get_note(id)
        .await
        .unwrap()
        .is_some());
    let entity = pack
        .handle_create(
            &token,
            json!({
                "kind": "concept",
                "name": "entity to delete with failed index cleanup",
                "skip_dedup_check": true,
            }),
            &registry,
        )
        .await
        .unwrap();
    let entity_id = Uuid::parse_str(entity["id"].as_str().unwrap()).unwrap();

    // Backend text acquisition recreates dropped FTS tables. Abort the actual
    // per-document cleanup instead, after its row/index write.
    let mut writer = rt.sql().writer().await.unwrap();
    writer
        .execute_script(
            "CREATE TRIGGER reject_note_fts_cleanup BEFORE DELETE ON fts_notes_rowids \
             BEGIN SELECT RAISE(ABORT, 'injected fts_notes cleanup failure'); END; \
             CREATE TRIGGER reject_entity_fts_cleanup BEFORE DELETE ON fts_entities_rowids \
             BEGIN SELECT RAISE(ABORT, 'injected fts_entities cleanup failure'); END;"
                .into(),
        )
        .await
        .unwrap();
    drop(writer);
    let deleted = pack
        .handle_delete(&token, json!({"id": id.to_string()}), &registry)
        .await
        .expect("delete response must retain the committed result");
    assert_eq!(deleted["deleted"], true);
    assert_eq!(deleted["id"], id.to_string());
    assert_eq!(
        deleted["post_commit_degradations"][0]["stage"],
        "fts_cleanup"
    );
    assert!(deleted["post_commit_degradations"][0]["error"]
        .as_str()
        .is_some_and(|error| error.contains("injected fts_notes cleanup failure")));
    let deleted_entity = pack
        .handle_delete(&token, json!({"id": entity_id.to_string()}), &registry)
        .await
        .expect("entity delete response must retain the committed result");
    assert_eq!(deleted_entity["deleted"], true);
    assert_eq!(deleted_entity["id"], entity_id.to_string());
    assert_eq!(
        deleted_entity["post_commit_degradations"][0]["stage"],
        "fts_cleanup"
    );
    assert!(deleted_entity["post_commit_degradations"][0]["error"]
        .as_str()
        .is_some_and(|error| error.contains("injected fts_entities cleanup failure")));
}

// khive#2087: `link` is an observable upsert. A live natural-key conflict is
// an explicit replacement, while a tombstone requires caller opt-in before it
// can be resurrected. Typed lifecycle events must project the affected edge id
// so the event surface can answer `observed=[edge_id]`.
#[tokio::test]
async fn link_reports_replace_and_explicit_resurrection_with_edge_observations() {
    use khive_storage::{event::EventFilter, PageRequest};
    use khive_types::EventKind;
    use uuid::Uuid;

    let (rt, token, pack, registry) = configured_kg_pack().await;
    let source = rt
        .create_entity_with_embedding_report(&token, "concept", None, "source", None, None, vec![])
        .await
        .map(|(record, _report)| record)
        .expect("create source");
    let target = rt
        .create_entity_with_embedding_report(&token, "concept", None, "target", None, None, vec![])
        .await
        .map(|(record, _report)| record)
        .expect("create target");

    let created = pack
        .handle_link(
            &token,
            json!({
                "source_id": source.id,
                "target_id": target.id,
                "relation": "extends",
                "weight": 0.4,
                "metadata": {"phase": "created"},
            }),
            &registry,
        )
        .await
        .expect("initial link");
    assert_eq!(created["mutation"], "created");
    let edge_id = Uuid::parse_str(created["id"].as_str().expect("edge id")).expect("UUID");

    let created_events = rt
        .events(&token)
        .expect("event store")
        .query_events(
            EventFilter {
                kinds: vec![EventKind::LinkCreated],
                observed: vec![edge_id],
                ..Default::default()
            },
            PageRequest {
                offset: 0,
                limit: 10,
            },
        )
        .await
        .expect("query LinkCreated by edge observation");
    let all_events = rt
        .events(&token)
        .expect("event store")
        .query_events(
            EventFilter::default(),
            PageRequest {
                offset: 0,
                limit: 10,
            },
        )
        .await
        .expect("query all events");
    assert_eq!(
        created_events.items.len(),
        1,
        "LinkCreated must be visible through its edge observation; all events: {:?}",
        all_events.items
    );
    assert_eq!(created_events.items[0].target_id, Some(edge_id));

    let updated = pack
        .handle_link(
            &token,
            json!({
                "source_id": source.id,
                "target_id": target.id,
                "relation": "extends",
                "weight": 0.7,
                "metadata": {"phase": "updated"},
            }),
            &registry,
        )
        .await
        .expect("live natural-key replacement");
    assert_eq!(updated["mutation"], "updated");
    assert_eq!(updated["id"], created["id"]);
    assert_eq!(updated["metadata"], json!({"phase": "updated"}));

    assert!(rt
        .delete_edge(&token, edge_id, false)
        .await
        .expect("soft-delete edge"));
    let tombstone = rt
        .get_edge_including_deleted(&token, edge_id)
        .await
        .expect("read tombstone")
        .expect("tombstone exists");
    assert!(tombstone.deleted_at.is_some());

    let refusal = pack
        .handle_link(
            &token,
            json!({
                "source_id": source.id,
                "target_id": target.id,
                "relation": "extends",
                "weight": 0.9,
                "metadata": {"phase": "must-not-apply"},
            }),
            &registry,
        )
        .await
        .expect_err("implicit resurrection must be refused");
    assert!(
        refusal.to_string().contains("resurrect=true"),
        "refusal must explain the explicit opt-in: {refusal}"
    );
    let preserved = rt
        .get_edge_including_deleted(&token, edge_id)
        .await
        .expect("read refused tombstone")
        .expect("tombstone remains");
    assert_eq!(preserved.deleted_at, tombstone.deleted_at);
    assert_eq!(preserved.metadata, tombstone.metadata);

    let resurrected = pack
        .handle_link(
            &token,
            json!({
                "source_id": source.id,
                "target_id": target.id,
                "relation": "extends",
                "weight": 0.9,
                "metadata": {"phase": "resurrected"},
                "resurrect": true,
            }),
            &registry,
        )
        .await
        .expect("explicit resurrection");
    assert_eq!(resurrected["mutation"], "resurrected");
    assert_eq!(resurrected["id"], created["id"]);
    assert!(resurrected["deleted_at"].is_null());

    let mutation_events = rt
        .events(&token)
        .expect("event store")
        .query_events(
            EventFilter {
                kinds: vec![EventKind::EdgeUpdated],
                observed: vec![edge_id],
                ..Default::default()
            },
            PageRequest {
                offset: 0,
                limit: 10,
            },
        )
        .await
        .expect("query EdgeUpdated by edge observation");
    assert_eq!(mutation_events.items.len(), 2);
    assert!(mutation_events
        .items
        .iter()
        .any(|event| event.payload["mutation"] == "resurrected"
            && !event.payload["previous"]["deleted_at"].is_null()));
}

// ADR-087 Amendment 1 §A9: decision chains use `decision precedes decision`
// note-to-note edges from each earlier decision to the next. KG_EDGE_RULES
// additively extends the base entity-only `precedes` contract to
// `decision`->`decision` note pairs, mirroring the GTD pack's `task`->`task`
// `depends_on` rule.
#[tokio::test]
async fn link_accepts_decision_precedes_decision() {
    let (rt, token, pack, registry) = configured_kg_pack().await;

    let round1 = rt
        .create_note(
            &token,
            "decision",
            None,
            "round 1 decision",
            None,
            None,
            vec![],
        )
        .await
        .expect("create round-1 decision note");
    let round2 = rt
        .create_note(
            &token,
            "decision",
            None,
            "round 2 decision",
            None,
            None,
            vec![],
        )
        .await
        .expect("create round-2 decision note");

    let params = serde_json::json!({
        "source_id": round1.id.to_string(),
        "target_id": round2.id.to_string(),
        "relation": "precedes",
    });
    assert!(
        pack.handle_link(&token, params, &registry).await.is_ok(),
        "decision->decision precedes must be accepted"
    );
}

#[tokio::test]
async fn link_rejects_decision_precedes_observation() {
    let (rt, token, pack, registry) = configured_kg_pack().await;

    let decision = rt
        .create_note(&token, "decision", None, "a decision", None, None, vec![])
        .await
        .expect("create decision note");
    let observation = rt
        .create_note(
            &token,
            "observation",
            None,
            "an observation",
            None,
            None,
            vec![],
        )
        .await
        .expect("create observation note");

    let params = serde_json::json!({
        "source_id": decision.id.to_string(),
        "target_id": observation.id.to_string(),
        "relation": "precedes",
    });
    assert!(
        pack.handle_link(&token, params, &registry).await.is_err(),
        "decision->observation precedes must be rejected"
    );
}

#[tokio::test]
async fn link_rejects_observation_precedes_decision() {
    let (rt, token, pack, registry) = configured_kg_pack().await;

    let observation = rt
        .create_note(
            &token,
            "observation",
            None,
            "an observation",
            None,
            None,
            vec![],
        )
        .await
        .expect("create observation note");
    let decision = rt
        .create_note(&token, "decision", None, "a decision", None, None, vec![])
        .await
        .expect("create decision note");

    let params = serde_json::json!({
        "source_id": observation.id.to_string(),
        "target_id": decision.id.to_string(),
        "relation": "precedes",
    });
    assert!(
        pack.handle_link(&token, params, &registry).await.is_err(),
        "observation->decision precedes must be rejected"
    );
}

#[tokio::test]
async fn link_entity_precedes_entity_unaffected_by_decision_note_rule() {
    let (rt, token, pack, registry) = configured_kg_pack().await;

    let src = rt
        .create_entity_with_embedding_report(&token, "project", None, "step 1", None, None, vec![])
        .await
        .map(|(record, _report)| record)
        .expect("create source entity");
    let tgt = rt
        .create_entity_with_embedding_report(&token, "project", None, "step 2", None, None, vec![])
        .await
        .map(|(record, _report)| record)
        .expect("create target entity");

    let params = serde_json::json!({
        "source_id": src.id.to_string(),
        "target_id": tgt.id.to_string(),
        "relation": "precedes",
    });
    assert!(
        pack.handle_link(&token, params, &registry).await.is_ok(),
        "entity->entity precedes must remain accepted under the composed rule set (base ADR-002 contract)"
    );
}

// ── #969 regression: `reason` must survive the public dispatch route ───────
//
// The runtime-level tests in khive-runtime/src/curation.rs call
// `merge_entity_with_reason` / `merge_note_with_reason` directly, bypassing
// `handle_merge`'s MergeParams deserialization and kind resolution. These
// tests dispatch `merge` through the registry (the same route the MCP
// `request` tool uses) so a regression that drops `MergeParams.reason` at
// the handler boundary is caught even though the direct-fn tests stay green.

#[tokio::test]
async fn merge_entity_reason_forwarded_through_registry_dispatch() {
    use crate::KgPack;
    use khive_runtime::{KhiveRuntime, Namespace, VerbRegistryBuilder};
    use khive_types::EventKind;

    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");
    let token = rt.authorize(Namespace::local()).expect("authorize local");

    let into = rt
        .create_entity_with_embedding_report(&token, "concept", None, "Into", None, None, vec![])
        .await
        .map(|(record, _report)| record)
        .expect("create into entity");
    let from = rt
        .create_entity_with_embedding_report(&token, "concept", None, "From", None, None, vec![])
        .await
        .map(|(record, _report)| record)
        .expect("create from entity");

    registry
        .dispatch(
            "merge",
            json!({
                "kind": "entity",
                "into_id": into.id.to_string(),
                "from_id": from.id.to_string(),
                "reason": "duplicate via dispatch",
                "force": true,
            }),
        )
        .await
        .expect("merge dispatch must succeed");

    let events = rt
        .events(&token)
        .unwrap()
        .query_events(
            khive_storage::EventFilter {
                kinds: vec![EventKind::EntityMerged],
                ..Default::default()
            },
            khive_storage::types::PageRequest {
                offset: 0,
                limit: 10,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        events.items.len(),
        1,
        "merge dispatch must emit exactly one EntityMerged event"
    );
    assert_eq!(
        events.items[0].payload.get("reason").and_then(|v| v.as_str()),
        Some("duplicate via dispatch"),
        "reason supplied through the registry dispatch route must land in the EntityMerged payload; got: {:?}",
        events.items[0].payload
    );
    assert_eq!(
        events.items[0]
            .payload
            .get("force")
            .and_then(|v| v.as_bool()),
        Some(true),
        "force=true must be durable in the EntityMerged payload; got: {:?}",
        events.items[0].payload
    );
}

#[tokio::test]
async fn merge_note_reason_forwarded_through_registry_dispatch() {
    use crate::KgPack;
    use khive_runtime::{KhiveRuntime, Namespace, VerbRegistryBuilder};
    use khive_types::EventKind;

    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");
    let token = rt.authorize(Namespace::local()).expect("authorize local");

    let into = rt
        .create_note(&token, "observation", None, "into note", None, None, vec![])
        .await
        .expect("create into note");
    let from = rt
        .create_note(&token, "observation", None, "from note", None, None, vec![])
        .await
        .expect("create from note");

    registry
        .dispatch(
            "merge",
            json!({
                "kind": "note",
                "into_id": into.id.to_string(),
                "from_id": from.id.to_string(),
                "reason": "duplicate via dispatch",
            }),
        )
        .await
        .expect("merge dispatch must succeed");

    let events = rt
        .events(&token)
        .unwrap()
        .query_events(
            khive_storage::EventFilter {
                kinds: vec![EventKind::NoteMerged],
                ..Default::default()
            },
            khive_storage::types::PageRequest {
                offset: 0,
                limit: 10,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        events.items.len(),
        1,
        "merge dispatch must emit exactly one NoteMerged event"
    );
    assert_eq!(
        events.items[0].payload.get("reason").and_then(|v| v.as_str()),
        Some("duplicate via dispatch"),
        "reason supplied through the registry dispatch route must land in the NoteMerged payload; got: {:?}",
        events.items[0].payload
    );
}

#[tokio::test]
async fn get_fields_projects_canonical_note_by_key_and_id_without_changing_the_full_read() {
    let (_, _, _, registry) = configured_kg_pack().await;
    let note = registry
        .dispatch(
            "create",
            json!({
                "kind": "observation", "key": "projection", "content": "body",
                "tags": ["tag"], "properties": {"hidden": true},
            }),
        )
        .await
        .expect("keyed note");
    let args = json!({"id": note["id"]});
    let full = registry.dispatch("get", args.clone()).await.unwrap();
    assert_eq!(full["properties"]["hidden"], true);
    for mut selector in [
        args.clone(),
        json!({"key": "projection", "kind": "observation"}),
    ] {
        selector["fields"] = json!(["kind", "tags", "attachments", "display_name", "id"]);
        let projected = registry
            .dispatch("get", selector)
            .await
            .expect("selected note");
        assert_eq!(
            projected,
            json!({
                "id": note["id"], "kind": "observation", "tags": ["tag"],
                "display_name": "body", "attachments": null,
            })
        );
    }
    let again = registry.dispatch("get", args).await.expect("ordinary read");
    assert_eq!(
        serde_json::to_vec(&again).unwrap(),
        serde_json::to_vec(&full).unwrap()
    );
}

#[tokio::test]
async fn get_fields_refuses_invalid_selections_and_incompatible_options() {
    let (_, _, _, registry) = configured_kg_pack().await;
    let note = registry
        .dispatch("create", json!({"kind":"observation", "content":"42"}))
        .await
        .unwrap();
    for fields in [
        Value::Null,
        json!("content"),
        json!([]),
        json!([1]),
        json!(["id", "id"]),
        json!(["Content"]),
        json!(["entity_type"]),
        json!(["properties.tags"]),
        json!(["source_id"]),
    ] {
        registry
            .dispatch("get", json!({"id": note["id"], "fields": fields}))
            .await
            .expect_err("invalid projection");
    }
    let error = registry
        .dispatch(
            "get",
            json!({"id": note["id"], "fields":["content"], "parse_content":true}),
        )
        .await
        .expect_err("conflicting content projection");
    assert!(error.to_string().contains("parse_content"));
}

#[tokio::test]
async fn get_and_resolve_follow_merged_entity_with_explicit_marker() {
    let (rt, token, _pack, _registry) = configured_kg_pack().await;
    let mut builder = khive_runtime::VerbRegistryBuilder::new();
    builder.register(crate::KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");

    let into = rt
        .create_entity_with_embedding_report(&token, "concept", None, "Kept", None, None, vec![])
        .await
        .map(|(record, _report)| record)
        .expect("create into entity");
    let from = rt
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "Absorbed",
            None,
            None,
            vec![],
        )
        .await
        .map(|(record, _report)| record)
        .expect("create from entity");

    registry
        .dispatch(
            "merge",
            json!({
                "kind": "entity",
                "into_id": into.id.to_string(),
                "from_id": from.id.to_string(),
                "force": true,
            }),
        )
        .await
        .expect("merge dispatch must succeed");

    let got = registry
        .dispatch("get", json!({ "id": from.id.to_string() }))
        .await
        .expect("get must follow the merge redirect");
    assert_eq!(got["id"], json!(into.id));
    assert_eq!(
        got["redirected_from"],
        json!([from.id]),
        "get must expose redirected_from chain"
    );
    let projected = registry
        .dispatch(
            "get",
            json!({"id": from.id, "fields":["name","redirected_from"]}),
        )
        .await
        .expect("project kept entity");
    assert_eq!(
        projected,
        json!({"id": into.id, "kind": "concept", "name": "Kept", "redirected_from": [from.id]})
    );
    assert!(got["deleted_at"].is_null());

    let resolved = registry
        .dispatch("resolve", json!({ "refs": [from.id.to_string()] }))
        .await
        .expect("resolve must follow the merge redirect");
    assert_eq!(resolved["results"][0]["id"], json!(into.id));
    assert_eq!(resolved["results"][0]["redirected_from"], json!([from.id]));

    let tombstone = registry
        .dispatch(
            "get",
            json!({ "id": from.id.to_string(), "include_deleted": true }),
        )
        .await
        .expect("include_deleted must return the tombstone itself");
    assert_eq!(
        tombstone["id"],
        json!(from.id),
        "include_deleted must return the consumed tombstone"
    );
    assert_eq!(tombstone["merged_into"], json!(into.id));
    assert!(tombstone["redirected_from"].is_null());

    // The documented short-prefix form must reach the same disclosure:
    // absorbed entities are soft-deleted, so this exercises the
    // including-deleted prefix-resolution fallback in handle_get.
    let short = from.id.to_string().replace('-', "")[..8].to_string();
    let short_got = registry
        .dispatch("get", json!({ "id": short }))
        .await
        .expect("short id must follow the merge redirect");
    assert_eq!(short_got["id"], json!(into.id));
    assert_eq!(short_got["redirected_from"], json!([from.id]));

    let live = registry
        .dispatch("get", json!({ "id": into.id.to_string() }))
        .await
        .expect("live id must remain readable");
    assert!(live.get("redirected_from").is_none());
}

#[tokio::test]
async fn get_and_resolve_follow_two_merges_to_final_entity() {
    let (rt, token, _pack, _registry) = configured_kg_pack().await;
    let mut builder = khive_runtime::VerbRegistryBuilder::new();
    builder.register(crate::KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");

    let first = rt
        .create_entity_with_embedding_report(&token, "concept", None, "First", None, None, vec![])
        .await
        .map(|(record, _report)| record)
        .unwrap();
    let middle = rt
        .create_entity_with_embedding_report(&token, "concept", None, "Middle", None, None, vec![])
        .await
        .map(|(record, _report)| record)
        .unwrap();
    let final_entity = rt
        .create_entity_with_embedding_report(&token, "concept", None, "Final", None, None, vec![])
        .await
        .map(|(record, _report)| record)
        .unwrap();
    for (from, into) in [(first.id, middle.id), (middle.id, final_entity.id)] {
        registry
            .dispatch(
                "merge",
                json!({
                    "kind": "entity", "from_id": from, "into_id": into, "force": true
                }),
            )
            .await
            .expect("merge dispatch");
    }

    let got = registry
        .dispatch("get", json!({"id": first.id}))
        .await
        .expect("two-merge get must reach the final live entity");
    assert_eq!(got["id"], json!(final_entity.id));
    assert_eq!(got["redirected_from"], json!([first.id, middle.id]));
    let resolved = registry
        .dispatch("resolve", json!({"refs": [first.id.to_string()]}))
        .await
        .unwrap();
    assert_eq!(resolved["results"][0]["id"], json!(final_entity.id));
    assert_eq!(
        resolved["results"][0]["redirected_from"],
        json!([first.id, middle.id])
    );
}

#[tokio::test]
async fn get_and_resolve_distinguish_redirect_cycle_from_long_chain() {
    use khive_storage::{SqlStatement, SqlValue};

    let (rt, token, _pack, _registry) = configured_kg_pack().await;
    let mut builder = khive_runtime::VerbRegistryBuilder::new();
    builder.register(crate::KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");

    let a = rt
        .create_entity_with_embedding_report(&token, "concept", None, "Cycle A", None, None, vec![])
        .await
        .map(|(record, _report)| record)
        .unwrap();
    let b = rt
        .create_entity_with_embedding_report(&token, "concept", None, "Cycle B", None, None, vec![])
        .await
        .map(|(record, _report)| record)
        .unwrap();
    let mut writer = rt.sql().writer().await.expect("sql writer");
    for (from, into) in [(a.id, b.id), (b.id, a.id)] {
        writer
            .execute(SqlStatement {
                sql: "UPDATE entities SET deleted_at = 1, merged_into = ?1, version = version + 1 WHERE id = ?2".into(),
                params: vec![
                    SqlValue::Text(into.to_string()),
                    SqlValue::Text(from.to_string()),
                ],
                label: None,
            })
            .await
            .expect("seed redirect cycle");
    }
    drop(writer);
    for (verb, params) in [
        ("get", json!({"id": a.id})),
        ("resolve", json!({"refs": [a.id.to_string()]})),
    ] {
        let error = registry
            .dispatch(verb, params)
            .await
            .expect_err("cycle must fail");
        assert!(
            error.to_string().contains("redirect cycle detected"),
            "cycle must report redirect cycle detected, got {error}"
        );
    }

    let mut chain = Vec::new();
    for index in 0..34 {
        chain.push(
            rt.create_entity_with_embedding_report(
                &token,
                "concept",
                None,
                &format!("Chain {index}"),
                None,
                None,
                vec![],
            )
            .await
            .map(|(record, _report)| record)
            .unwrap()
            .id,
        );
    }
    let mut writer = rt.sql().writer().await.expect("sql writer");
    for pair in chain.windows(2) {
        writer
            .execute(SqlStatement {
                sql: "UPDATE entities SET deleted_at = 1, merged_into = ?1, version = version + 1 WHERE id = ?2".into(),
                params: vec![
                    SqlValue::Text(pair[1].to_string()),
                    SqlValue::Text(pair[0].to_string()),
                ],
                label: None,
            })
            .await
            .expect("seed long redirect chain");
    }
    drop(writer);
    for (verb, params) in [
        ("get", json!({"id": chain[0]})),
        ("resolve", json!({"refs": [chain[0].to_string()]})),
    ] {
        let error = registry
            .dispatch(verb, params)
            .await
            .expect_err("long chain must fail");
        assert!(
            error.to_string().contains("redirect chain too long"),
            "{error}"
        );
    }
}

#[tokio::test]
async fn get_rejects_a_live_entity_with_a_redirect_pointer() {
    use khive_storage::{SqlStatement, SqlValue};

    let (rt, token, _pack, _registry) = configured_kg_pack().await;
    let mut builder = khive_runtime::VerbRegistryBuilder::new();
    builder.register(crate::KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");

    let live = rt
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "Corrupt live",
            None,
            None,
            vec![],
        )
        .await
        .map(|(record, _report)| record)
        .unwrap();
    let kept = rt
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "Other live",
            None,
            None,
            vec![],
        )
        .await
        .map(|(record, _report)| record)
        .unwrap();
    let mut writer = rt.sql().writer().await.expect("sql writer");
    writer
        .execute(SqlStatement {
            sql: "UPDATE entities SET merged_into = ?1, version = version + 1 WHERE id = ?2".into(),
            params: vec![
                SqlValue::Text(kept.id.to_string()),
                SqlValue::Text(live.id.to_string()),
            ],
            label: None,
        })
        .await
        .expect("seed live redirect corruption");
    drop(writer);

    for args in [
        json!({"id": live.id}),
        json!({"id": live.id, "include_deleted": true}),
    ] {
        let error = registry
            .dispatch("get", args)
            .await
            .expect_err("corrupt live redirect must fail");
        assert!(
            error.to_string().contains("live entity")
                && error.to_string().contains("carries merged_into"),
            "corrupt live get must reject merged_into pointer, got {error}"
        );
    }
}

#[tokio::test]
async fn redirected_gate_recheck_preserves_implicit_and_explicit_namespace() {
    use std::sync::{Arc, Mutex};

    use khive_runtime::{
        Gate, GateDecision, GateError, GateRequest, RequestIdentity, RuntimeError,
    };
    use uuid::Uuid;

    type SeenGateRequests = Arc<Mutex<Vec<(String, Option<String>, String)>>>;

    #[derive(Debug)]
    struct NamespacePolicy {
        kept: Uuid,
        seen: SeenGateRequests,
    }
    impl Gate for NamespacePolicy {
        fn check(&self, request: &GateRequest) -> Result<GateDecision, GateError> {
            let id = match request.verb.as_str() {
                "get" => request.args["id"].as_str(),
                "resolve" => request.args["refs"][0].as_str(),
                _ => None,
            };
            if let Some(id) = id {
                let namespace = request.namespace.as_str();
                let explicit = request.args["namespace"].as_str();
                self.seen.lock().unwrap().push((
                    namespace.to_owned(),
                    explicit.map(str::to_owned),
                    id.to_owned(),
                ));
                let expected_scope = (namespace == "gate-tenant" && explicit.is_none())
                    || (namespace == "gate-scope" && explicit == Some("gate-scope"));
                if id == self.kept.to_string() && expected_scope {
                    return Ok(GateDecision::deny("kept entity denied in request scope"));
                }
            }
            Ok(GateDecision::allow())
        }
    }

    let (rt, token, _pack, _registry) = configured_kg_pack().await;
    let kept = rt
        .create_entity_with_embedding_report(&token, "concept", None, "Kept", None, None, vec![])
        .await
        .map(|(record, _report)| record)
        .unwrap();
    let consumed = rt
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "Consumed",
            None,
            None,
            vec![],
        )
        .await
        .map(|(record, _report)| record)
        .unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut builder = khive_runtime::VerbRegistryBuilder::new();
    builder.register(crate::KgPack::new(rt.clone()));
    builder.with_gate(Arc::new(NamespacePolicy {
        kept: kept.id,
        seen: Arc::clone(&seen),
    }));
    let registry = builder.build().expect("registry build");
    registry
        .dispatch(
            "merge",
            json!({
                "kind": "entity", "into_id": kept.id, "from_id": consumed.id, "force": true
            }),
        )
        .await
        .expect("merge dispatch");

    for (verb, args) in [
        ("get", json!({"id": consumed.id})),
        ("resolve", json!({"refs": [consumed.id.to_string()]})),
    ] {
        for (explicit, expected_namespace) in [(false, "gate-tenant"), (true, "gate-scope")] {
            seen.lock().unwrap().clear();
            let mut args = args.clone();
            if explicit {
                args["namespace"] = json!("gate-scope");
            }
            let error = registry
                .dispatch_with_identity(
                    verb,
                    args,
                    Some(RequestIdentity {
                        namespace: "gate-tenant".into(),
                        ..RequestIdentity::default()
                    }),
                )
                .await
                .expect_err("effective Gate must deny in the original request scope");
            assert!(
                matches!(error, RuntimeError::PermissionDenied { .. }),
                "{error}"
            );
            let seen = seen.lock().unwrap();
            assert_eq!(seen.len(), 2, "original and effective Gate checks must run");
            assert_eq!(seen[0].0, expected_namespace);
            assert_eq!(seen[1].0, expected_namespace);
            assert_eq!(seen[0].1.as_deref(), explicit.then_some("gate-scope"));
            assert_eq!(seen[1].1.as_deref(), explicit.then_some("gate-scope"));
            assert_eq!(seen[0].2, consumed.id.to_string());
            assert_eq!(seen[1].2, kept.id.to_string());
        }
    }
}

#[tokio::test]
async fn redirected_reads_recheck_the_effective_id_and_audit_the_denial() {
    use std::sync::Arc;

    use khive_runtime::{
        Gate, GateDecision, GateError, GateRequest, RequestIdentity, RuntimeError,
    };
    use khive_storage::{event::EventFilter, PageRequest};
    use khive_types::{EventKind, EventOutcome};
    use uuid::Uuid;

    #[derive(Debug)]
    struct DenyKept(Uuid);
    impl Gate for DenyKept {
        fn check(&self, request: &GateRequest) -> Result<GateDecision, GateError> {
            let kept = self.0.to_string();
            let denied = match request.verb.as_str() {
                "get" => request.args["id"].as_str() == Some(kept.as_str()),
                "resolve" => request.args["refs"].as_array().is_some_and(|refs| {
                    refs.iter()
                        .any(|reference| reference.as_str() == Some(kept.as_str()))
                }),
                _ => false,
            };
            Ok(if denied {
                GateDecision::deny("kept entity denied")
            } else {
                GateDecision::allow()
            })
        }
    }

    let (rt, token, _pack, _registry) = configured_kg_pack().await;
    let kept = rt
        .create_entity_with_embedding_report(&token, "concept", None, "Kept", None, None, vec![])
        .await
        .map(|(record, _report)| record)
        .unwrap();
    let consumed = rt
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "Consumed",
            None,
            None,
            vec![],
        )
        .await
        .map(|(record, _report)| record)
        .unwrap();
    let mut builder = khive_runtime::VerbRegistryBuilder::new();
    builder.register(crate::KgPack::new(rt.clone()));
    builder.with_gate(Arc::new(DenyKept(kept.id)));
    builder.with_runtime_event_store(&rt).expect("audit store");
    let registry = builder.build().expect("registry build");

    registry
        .dispatch(
            "merge",
            json!({
                "kind": "entity", "into_id": kept.id, "from_id": consumed.id, "force": true
            }),
        )
        .await
        .expect("merge dispatch");

    for (verb, args) in [
        ("get", json!({"id": consumed.id})),
        ("resolve", json!({"refs": [consumed.id.to_string()]})),
    ] {
        let request_id = if verb == "get" { 148_501 } else { 148_502 };
        let error = registry
            .dispatch_with_identity(
                verb,
                args,
                Some(RequestIdentity {
                    namespace: "local".into(),
                    request_id: Some(request_id),
                    ..RequestIdentity::default()
                }),
            )
            .await
            .expect_err("kept entity must be denied");
        assert!(
            matches!(error, RuntimeError::PermissionDenied { .. }),
            "{error}"
        );
        let events = rt
            .events(&token)
            .unwrap()
            .query_events(
                EventFilter {
                    kinds: vec![EventKind::Audit],
                    verbs: vec![verb.to_string()],
                    target_id: Some(kept.id),
                    ..EventFilter::default()
                },
                PageRequest {
                    offset: 0,
                    limit: 20,
                },
            )
            .await
            .unwrap();
        assert_eq!(events.items.len(), 1, "effective check must name K once");
        assert_eq!(events.items[0].outcome, EventOutcome::Denied);
        assert_eq!(events.items[0].target_id, Some(kept.id));
        let all_events = rt
            .events(&token)
            .unwrap()
            .query_events(
                EventFilter {
                    kinds: vec![EventKind::Audit],
                    verbs: vec![verb.to_string()],
                    ..EventFilter::default()
                },
                PageRequest {
                    offset: 0,
                    limit: 20,
                },
            )
            .await
            .unwrap();
        assert_eq!(all_events.items.len(), 2);
        assert!(
            all_events
                .items
                .iter()
                .all(|event| event.payload["resource"]["request_id"] == json!(request_id)),
            "denied redirect must correlate both Gate audit rows"
        );
    }
}

#[tokio::test]
async fn redirected_reads_audit_both_allowed_gate_consultations() {
    use khive_runtime::RequestIdentity;
    use khive_storage::{event::EventFilter, PageRequest};
    use khive_types::{EventKind, EventOutcome};

    let (rt, token, _pack, _registry) = configured_kg_pack().await;
    let kept = rt
        .create_entity_with_embedding_report(&token, "concept", None, "Kept", None, None, vec![])
        .await
        .map(|(record, _report)| record)
        .unwrap();
    let consumed = rt
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "Consumed",
            None,
            None,
            vec![],
        )
        .await
        .map(|(record, _report)| record)
        .unwrap();
    let mut builder = khive_runtime::VerbRegistryBuilder::new();
    builder.register(crate::KgPack::new(rt.clone()));
    builder.with_runtime_event_store(&rt).expect("audit store");
    let registry = builder.build().expect("registry build");

    registry
        .dispatch(
            "merge",
            json!({
                "kind": "entity", "into_id": kept.id, "from_id": consumed.id, "force": true
            }),
        )
        .await
        .expect("merge dispatch");

    for (verb, args) in [
        ("get", json!({"id": consumed.id})),
        ("resolve", json!({"refs": [consumed.id.to_string()]})),
    ] {
        let request_id = if verb == "get" { 148_503 } else { 148_504 };
        registry
            .dispatch_with_identity(
                verb,
                args,
                Some(RequestIdentity {
                    namespace: "local".into(),
                    request_id: Some(request_id),
                    ..RequestIdentity::default()
                }),
            )
            .await
            .expect("redirected read must be allowed");
        let events = rt
            .events(&token)
            .unwrap()
            .query_events(
                EventFilter {
                    kinds: vec![EventKind::Audit],
                    verbs: vec![verb.to_string()],
                    ..EventFilter::default()
                },
                PageRequest {
                    offset: 0,
                    limit: 20,
                },
            )
            .await
            .unwrap();
        assert_eq!(
            events.items.len(),
            2,
            "redirected read must audit original and effective Gate checks"
        );
        assert!(
            events
                .items
                .iter()
                .all(|event| event.payload["resource"]["request_id"] == json!(request_id)),
            "allowed redirect must correlate both Gate audit rows"
        );
        assert_eq!(
            events
                .items
                .iter()
                .filter(|event| {
                    event.target_id == Some(kept.id)
                        && event.outcome == EventOutcome::Success
                        && event.payload.get("record_kind").is_none()
                })
                .count(),
            1,
            "effective allow audit must name the kept id exactly once"
        );
        let completed_reads: Vec<_> = events
            .items
            .iter()
            .filter(|event| event.payload.get("record_kind").is_some())
            .collect();
        if verb == "get" {
            assert_eq!(completed_reads.len(), 1, "one resolved get subject audit");
            assert_eq!(completed_reads[0].target_id, Some(kept.id));
            assert_eq!(completed_reads[0].outcome, EventOutcome::Success);
            assert_eq!(completed_reads[0].payload["record_kind"], "concept");
        } else {
            assert!(
                completed_reads.is_empty(),
                "resolve has no declared subject"
            );
        }
    }
}

#[tokio::test]
async fn redirected_gate_outage_audits_kept_id_with_request_id() {
    use std::sync::Arc;

    use khive_runtime::{
        Gate, GateDecision, GateError, GateRequest, RequestIdentity, RuntimeError,
    };
    use khive_storage::{event::EventFilter, PageRequest};
    use khive_types::{EventKind, EventOutcome};
    use uuid::Uuid;

    #[derive(Debug)]
    struct FailKept(Uuid);
    impl Gate for FailKept {
        fn check(&self, request: &GateRequest) -> Result<GateDecision, GateError> {
            let kept = self.0.to_string();
            let targets_kept = match request.verb.as_str() {
                "get" => request.args["id"].as_str() == Some(kept.as_str()),
                "resolve" => request.args["refs"][0].as_str() == Some(kept.as_str()),
                _ => false,
            };
            if targets_kept {
                Err(GateError::Internal("effective target unavailable".into()))
            } else {
                Ok(GateDecision::allow())
            }
        }
    }

    let (rt, token, _pack, _registry) = configured_kg_pack().await;
    let kept = rt
        .create_entity_with_embedding_report(&token, "concept", None, "Kept", None, None, vec![])
        .await
        .map(|(record, _report)| record)
        .unwrap();
    let consumed = rt
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "Consumed",
            None,
            None,
            vec![],
        )
        .await
        .map(|(record, _report)| record)
        .unwrap();
    let mut builder = khive_runtime::VerbRegistryBuilder::new();
    builder.register(crate::KgPack::new(rt.clone()));
    builder.with_gate(Arc::new(FailKept(kept.id)));
    builder.with_runtime_event_store(&rt).expect("audit store");
    let registry = builder.build().expect("registry build");
    registry
        .dispatch(
            "merge",
            json!({
                "kind": "entity", "into_id": kept.id, "from_id": consumed.id, "force": true
            }),
        )
        .await
        .expect("merge dispatch");

    for (verb, args) in [
        ("get", json!({"id": consumed.id})),
        ("resolve", json!({"refs": [consumed.id.to_string()]})),
    ] {
        let request_id = if verb == "get" { 148_505 } else { 148_506 };
        let error = registry
            .dispatch_with_identity(
                verb,
                args,
                Some(RequestIdentity {
                    namespace: "local".into(),
                    request_id: Some(request_id),
                    ..RequestIdentity::default()
                }),
            )
            .await
            .expect_err("effective Gate outage must fail closed");
        assert!(
            matches!(error, RuntimeError::GateUnavailable { .. }),
            "{error}"
        );
        let events = rt
            .events(&token)
            .unwrap()
            .query_events(
                EventFilter {
                    kinds: vec![EventKind::Audit],
                    verbs: vec![verb.to_string()],
                    ..EventFilter::default()
                },
                PageRequest {
                    offset: 0,
                    limit: 20,
                },
            )
            .await
            .unwrap();
        assert_eq!(events.items.len(), 2);
        assert!(
            events
                .items
                .iter()
                .all(|event| event.payload["resource"]["request_id"] == json!(request_id)),
            "outage redirect must correlate both Gate audit rows"
        );
        assert_eq!(
            events
                .items
                .iter()
                .filter(|event| {
                    event.target_id == Some(kept.id) && event.outcome == EventOutcome::Error
                })
                .count(),
            1,
            "effective outage audit must name the kept id exactly once"
        );
    }
}

#[tokio::test]
async fn live_entity_read_has_one_gate_audit_and_no_redirect_marker() {
    use khive_storage::{event::EventFilter, PageRequest};
    use khive_types::EventKind;

    let (rt, token, _pack, _registry) = configured_kg_pack().await;
    let live = rt
        .create_entity_with_embedding_report(&token, "concept", None, "Live", None, None, vec![])
        .await
        .map(|(record, _report)| record)
        .unwrap();
    let mut builder = khive_runtime::VerbRegistryBuilder::new();
    builder.register(crate::KgPack::new(rt.clone()));
    builder.with_runtime_event_store(&rt).expect("audit store");
    let registry = builder.build().expect("registry build");

    let got = registry
        .dispatch("get", json!({"id": live.id}))
        .await
        .unwrap();
    assert_eq!(got["id"], json!(live.id));
    assert!(got.get("redirected_from").is_none());
    let events = rt
        .events(&token)
        .unwrap()
        .query_events(
            EventFilter {
                kinds: vec![EventKind::Audit],
                verbs: vec!["get".into()],
                ..EventFilter::default()
            },
            PageRequest {
                offset: 0,
                limit: 20,
            },
        )
        .await
        .unwrap();
    assert_eq!(events.items.len(), 1, "live get must consult the gate once");

    let resolved = registry
        .dispatch("resolve", json!({"refs": [live.id.to_string()]}))
        .await
        .unwrap();
    assert_eq!(resolved["results"][0]["id"], json!(live.id));
    assert!(resolved["results"][0].get("redirected_from").is_none());
    let resolve_events = rt
        .events(&token)
        .unwrap()
        .query_events(
            EventFilter {
                kinds: vec![EventKind::Audit],
                verbs: vec!["resolve".into()],
                ..EventFilter::default()
            },
            PageRequest {
                offset: 0,
                limit: 20,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        resolve_events.items.len(),
        1,
        "live resolve must consult the gate once"
    );
}

#[tokio::test]
async fn get_dispatch_short_prefix_with_include_deleted_returns_deleted_entity() {
    let (rt, token, _pack, _registry) = configured_kg_pack().await;
    let mut builder = khive_runtime::VerbRegistryBuilder::new();
    builder.register(crate::KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");

    let entity = rt
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "SoftDeleted",
            None,
            None,
            vec![],
        )
        .await
        .map(|(record, _report)| record)
        .expect("create entity");
    assert!(rt.delete_entity(&token, entity.id, false).await.unwrap());

    let short = entity.id.to_string().replace('-', "")[..8].to_string();
    let got = registry
        .dispatch("get", json!({ "id": short, "include_deleted": true }))
        .await
        .expect("short prefix + include_deleted must return the soft-deleted entity");
    assert_eq!(
        got.get("id").and_then(|v| v.as_str()),
        Some(entity.id.to_string().as_str())
    );
    assert!(
        got.get("deleted_at").and_then(|v| v.as_str()).is_some(),
        "deleted_at must be populated on the returned soft-deleted entity, got {got:?}"
    );
}

#[tokio::test]
async fn update_note_noop_keeps_version_and_reports_unchanged() {
    let (rt, token, _pack, registry) = configured_kg_pack().await;
    let note = rt
        .create_note(
            &token,
            "observation",
            Some("no-op update"),
            &"long content ".repeat(32),
            Some(0.4),
            Some(json!({
                "first": 1,
                "nullable": "keep",
                "tags": ["alpha", "beta"]
            })),
            vec![],
        )
        .await
        .expect("create note");

    let response = registry
        .dispatch(
            "update",
            json!({
                "id": note.id.to_string(),
                "kind": "note",
                "properties": {"tags": ["beta", "alpha"], "first": 1},
                "salience": 0.4,
            }),
        )
        .await
        .expect("equal normalized patch");

    assert_eq!(response["unchanged"], json!(true));
    assert_eq!(response["version"], json!(note.version));
    // #2697: the no-op answers with the stored row, not the patched snapshot;
    // the request's tag order must not leak into the response.
    assert_eq!(response["properties"]["tags"], json!(["alpha", "beta"]));
    let read_back = registry
        .dispatch("get", json!({"id": note.id.to_string()}))
        .await
        .expect("read back the stored row");
    assert_eq!(read_back["properties"]["tags"], json!(["alpha", "beta"]));
    assert_eq!(response["properties"], read_back["properties"]);

    let omitted = registry
        .dispatch("update", json!({"id": note.id.to_string(), "kind": "note"}))
        .await
        .expect("omitting a field must leave it unchanged");
    assert_eq!(omitted["unchanged"], json!(true));
    assert_eq!(omitted["version"], json!(note.version));

    let explicitly_null = registry
        .dispatch(
            "update",
            json!({
                "id": note.id.to_string(),
                "kind": "note",
                "properties": {"nullable": null}
            }),
        )
        .await
        .expect("an explicit null must be applied, not treated as omission");
    assert_ne!(explicitly_null["unchanged"], json!(true));
    assert_eq!(explicitly_null["version"], json!(note.version + 1));
    assert_eq!(explicitly_null["properties"]["nullable"], Value::Null);

    let changed = registry
        .dispatch(
            "update",
            json!({
                "id": note.id.to_string(),
                "kind": "note",
                "content": format!("{}x", "long content ".repeat(32)),
            }),
        )
        .await
        .expect("one-byte content change");
    assert_ne!(changed["unchanged"], json!(true));
    assert_eq!(changed["version"], json!(note.version + 2));
}

// #1669: `get(include_deleted=true)` must also reach soft-deleted notes and edges.

#[tokio::test]
async fn get_dispatch_include_deleted_returns_deleted_note_full_uuid() {
    let (rt, token, _pack, _registry) = configured_kg_pack().await;
    let mut builder = khive_runtime::VerbRegistryBuilder::new();
    builder.register(crate::KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");

    let note = rt
        .create_note(
            &token,
            "observation",
            None,
            "SoftDeleted note",
            None,
            None,
            vec![],
        )
        .await
        .expect("create note");
    assert!(rt.delete_note(&token, note.id, false).await.unwrap());

    let got = registry
        .dispatch(
            "get",
            json!({ "id": note.id.to_string(), "include_deleted": true }),
        )
        .await
        .expect("full-uuid + include_deleted must return the soft-deleted note");
    assert_eq!(
        got.get("id").and_then(|v| v.as_str()),
        Some(note.id.to_string().as_str())
    );
    assert!(
        got.get("deleted_at").and_then(|v| v.as_str()).is_some(),
        "deleted_at must be populated on the returned soft-deleted note, got {got:?}"
    );
}

#[tokio::test]
async fn get_dispatch_short_prefix_with_include_deleted_returns_deleted_note() {
    let (rt, token, _pack, _registry) = configured_kg_pack().await;
    let mut builder = khive_runtime::VerbRegistryBuilder::new();
    builder.register(crate::KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");

    let note = rt
        .create_note(
            &token,
            "observation",
            None,
            "SoftDeleted note",
            None,
            None,
            vec![],
        )
        .await
        .expect("create note");
    assert!(rt.delete_note(&token, note.id, false).await.unwrap());

    let short = note.id.to_string().replace('-', "")[..8].to_string();
    let got = registry
        .dispatch("get", json!({ "id": short, "include_deleted": true }))
        .await
        .expect("short prefix + include_deleted must return the soft-deleted note");
    assert_eq!(
        got.get("id").and_then(|v| v.as_str()),
        Some(note.id.to_string().as_str())
    );
}

#[tokio::test]
async fn get_dispatch_deleted_note_without_include_deleted_is_not_found() {
    let (rt, token, _pack, _registry) = configured_kg_pack().await;
    let mut builder = khive_runtime::VerbRegistryBuilder::new();
    builder.register(crate::KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");

    let note = rt
        .create_note(
            &token,
            "observation",
            None,
            "SoftDeleted note",
            None,
            None,
            vec![],
        )
        .await
        .expect("create note");
    assert!(rt.delete_note(&token, note.id, false).await.unwrap());

    let err = registry
        .dispatch("get", json!({ "id": note.id.to_string() }))
        .await
        .expect_err("deleted note without include_deleted must miss");
    assert!(
        matches!(err, khive_runtime::RuntimeError::NotFound(_)),
        "expected NotFound, got {err:?}"
    );
}

#[tokio::test]
async fn get_dispatch_include_deleted_returns_deleted_edge_full_uuid() {
    use khive_types::EdgeRelation;

    let (rt, token, _pack, _registry) = configured_kg_pack().await;
    let mut builder = khive_runtime::VerbRegistryBuilder::new();
    builder.register(crate::KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");

    let src = rt
        .create_entity_with_embedding_report(&token, "concept", None, "EdgeSrc", None, None, vec![])
        .await
        .map(|(record, _report)| record)
        .expect("create source entity");
    let tgt = rt
        .create_entity_with_embedding_report(&token, "concept", None, "EdgeTgt", None, None, vec![])
        .await
        .map(|(record, _report)| record)
        .expect("create target entity");
    let edge = rt
        .link(&token, src.id, tgt.id, EdgeRelation::Extends, 0.8, None)
        .await
        .expect("create edge");
    assert!(rt.delete_edge(&token, edge.id.into(), false).await.unwrap());

    let got = registry
        .dispatch(
            "get",
            json!({ "id": edge.id.to_string(), "include_deleted": true }),
        )
        .await
        .expect("full-uuid + include_deleted must return the soft-deleted edge");
    assert_eq!(
        got.get("id").and_then(|v| v.as_str()),
        Some(edge.id.to_string().as_str())
    );
    assert!(
        got.get("annotations").is_some(),
        "deleted-edge fallback must populate annotations like the live path, got {got:?}"
    );
    let projected = registry.dispatch("get", json!({
        "id": edge.id.to_string(), "include_deleted": true, "fields": ["weight","deleted_at"]
    })).await.expect("project deleted edge");
    assert_eq!(
        projected,
        json!({"id": got["id"], "kind": "edge", "weight": got["weight"], "deleted_at": got["deleted_at"]})
    );
}

#[tokio::test]
async fn get_dispatch_deleted_edge_without_include_deleted_is_not_found() {
    use khive_types::EdgeRelation;

    let (rt, token, _pack, _registry) = configured_kg_pack().await;
    let mut builder = khive_runtime::VerbRegistryBuilder::new();
    builder.register(crate::KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");

    let src = rt
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "EdgeSrc2",
            None,
            None,
            vec![],
        )
        .await
        .map(|(record, _report)| record)
        .expect("create source entity");
    let tgt = rt
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "EdgeTgt2",
            None,
            None,
            vec![],
        )
        .await
        .map(|(record, _report)| record)
        .expect("create target entity");
    let edge = rt
        .link(&token, src.id, tgt.id, EdgeRelation::Extends, 0.8, None)
        .await
        .expect("create edge");
    assert!(rt.delete_edge(&token, edge.id.into(), false).await.unwrap());

    let err = registry
        .dispatch("get", json!({ "id": edge.id.to_string() }))
        .await
        .expect_err("deleted edge without include_deleted must miss");
    assert!(
        matches!(err, khive_runtime::RuntimeError::NotFound(_)),
        "expected NotFound, got {err:?}"
    );
}

#[tokio::test]
async fn get_dispatch_on_plain_deleted_and_absent_ids_unchanged() {
    use khive_runtime::RuntimeError;

    let (rt, token, _pack, _registry) = configured_kg_pack().await;
    let mut builder = khive_runtime::VerbRegistryBuilder::new();
    builder.register(crate::KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");

    let entity = rt
        .create_entity_with_embedding_report(&token, "concept", None, "Deleted", None, None, vec![])
        .await
        .map(|(record, _report)| record)
        .expect("create entity");
    assert!(rt.delete_entity(&token, entity.id, false).await.unwrap());

    let deleted_err = registry
        .dispatch("get", json!({ "id": entity.id.to_string() }))
        .await
        .expect_err("get on a plain soft-deleted id must still miss");
    let RuntimeError::NotFound(msg) = deleted_err else {
        panic!("expected NotFound, got {deleted_err:?}");
    };
    assert!(
        !msg.contains("merged into"),
        "plain soft-delete must not gain a merge hint, got {msg:?}"
    );

    let absent = uuid::Uuid::new_v4();
    let absent_err = registry
        .dispatch("get", json!({ "id": absent.to_string() }))
        .await
        .expect_err("get on a never-existed id must miss");
    let RuntimeError::NotFound(msg) = absent_err else {
        panic!("expected NotFound, got {absent_err:?}");
    };
    assert!(
        !msg.contains("merged into"),
        "a never-existed id must not gain a merge hint, got {msg:?}"
    );
}

#[tokio::test]
async fn restore_note_refuses_a_live_key_holder_and_restores_when_free() {
    let (rt, token, pack, registry) = configured_kg_pack().await;
    let first = registry
        .dispatch(
            "create",
            json!({
                "kind": "note",
                "note_kind": "observation",
                "content": "first tombstone",
                "key": "restore-key"
            }),
        )
        .await
        .expect("create keyed note");
    let first_id = first["id"].as_str().expect("first id").to_owned();
    assert!(rt
        .delete_note(&token, first_id.parse().unwrap(), false)
        .await
        .expect("delete first note"));

    let second = registry
        .dispatch(
            "create",
            json!({
                "kind": "note",
                "note_kind": "observation",
                "content": "replacement holder",
                "key": "restore-key"
            }),
        )
        .await
        .expect("create replacement keyed note");
    let second_id = second["id"].as_str().expect("second id");
    let conflict = pack
        .handle_restore(&token, json!({"id": first_id}), &registry)
        .await
        .expect_err("restore must refuse a live key holder");
    let conflict_text = format!("{conflict}");
    assert!(conflict_text.contains("restore_key_conflict"));
    assert!(conflict_text.contains("restore-key"));
    assert!(conflict_text.contains(second_id));

    let tombstone = registry
        .dispatch("get", json!({"id": first_id, "include_deleted": true}))
        .await
        .expect("conflicting restore leaves tombstone intact");
    assert!(tombstone["deleted_at"].is_string());
    let live = registry
        .dispatch("get", json!({"id": second_id}))
        .await
        .expect("replacement holder remains live");
    assert_eq!(live["content"], "replacement holder");

    assert!(rt
        .delete_note(&token, second_id.parse().unwrap(), false)
        .await
        .expect("delete replacement"));
    let restored = pack
        .handle_restore(&token, json!({"id": first_id}), &registry)
        .await
        .expect("restore after freeing key");
    assert_eq!(restored["restored"], true);
    assert_eq!(restored["content"], "first tombstone");
    assert_eq!(restored["deleted_at"], Value::Null);
    // The restore response reports the version the store now holds: a
    // re-read returns the same number, one past the tombstone's version.
    let reread = registry
        .dispatch("get", json!({"id": first_id}))
        .await
        .expect("restored note reads back live");
    assert_eq!(reread["version"], restored["version"]);
    assert_eq!(
        reread["version"].as_i64().expect("version is an integer"),
        tombstone["version"]
            .as_i64()
            .expect("tombstone version is an integer")
            + 1
    );
}

#[tokio::test]
async fn include_deleted_and_restore_are_scoped_to_the_callers_namespace() {
    let rt = khive_runtime::KhiveRuntime::memory().expect("in-memory runtime");
    let token_a = rt
        .authorize(khive_runtime::Namespace::parse("restore-a").unwrap())
        .expect("authorize first namespace");
    let token_b = rt
        .authorize(khive_runtime::Namespace::parse("restore-b").unwrap())
        .expect("authorize second namespace");
    let mut builder = khive_runtime::VerbRegistryBuilder::new();
    let pack = crate::KgPack::new(rt.clone());
    builder.register(crate::KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");

    let entity = rt
        .create_entity_with_embedding_report(
            &token_a,
            "concept",
            None,
            "private tombstone",
            None,
            None,
            vec![],
        )
        .await
        .map(|(record, _report)| record)
        .expect("create entity");
    assert!(rt.delete_entity(&token_a, entity.id, false).await.unwrap());

    let owned = pack
        .handle_get(
            &token_a,
            &token_a,
            json!({"id": entity.id.to_string(), "include_deleted": true}),
            &registry,
        )
        .await
        .expect("owner can read tombstone");
    assert!(owned["deleted_at"].is_string());
    let foreign = pack
        .handle_get(
            &token_b,
            &token_b,
            json!({"id": entity.id.to_string(), "include_deleted": true}),
            &registry,
        )
        .await
        .expect_err("foreign caller cannot read tombstone");
    assert!(matches!(foreign, khive_runtime::RuntimeError::NotFound(_)));

    let restored = pack
        .handle_restore(&token_a, json!({"id": entity.id.to_string()}), &registry)
        .await
        .expect("owner can restore tombstone");
    assert_eq!(restored["restored"], true);
    let foreign_restore = pack
        .handle_restore(&token_b, json!({"id": entity.id.to_string()}), &registry)
        .await
        .expect_err("foreign caller cannot restore tombstone");
    assert!(matches!(
        foreign_restore,
        khive_runtime::RuntimeError::NotFound(_)
    ));
}

#[tokio::test]
async fn restore_kind_hint_does_not_disclose_a_foreign_tombstone() {
    // #2701: the restore preflight reads the row by id alone, so a kind hint
    // compared before ownership told a foreign caller the tombstone's kind.
    let rt = khive_runtime::KhiveRuntime::memory().expect("in-memory runtime");
    let token_a = rt
        .authorize(khive_runtime::Namespace::parse("hint-a").unwrap())
        .expect("authorize first namespace");
    let token_b = rt
        .authorize(khive_runtime::Namespace::parse("hint-b").unwrap())
        .expect("authorize second namespace");
    let mut builder = khive_runtime::VerbRegistryBuilder::new();
    let pack = crate::KgPack::new(rt.clone());
    builder.register(crate::KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");

    let entity = rt
        .create_entity_with_embedding_report(
            &token_a,
            "concept",
            None,
            "foreign tombstone",
            None,
            None,
            vec![],
        )
        .await
        .map(|(record, _report)| record)
        .expect("create entity");
    assert!(rt.delete_entity(&token_a, entity.id, false).await.unwrap());
    let note = rt
        .create_note(
            &token_a,
            "observation",
            None,
            "foreign note",
            None,
            None,
            vec![],
        )
        .await
        .expect("create note");
    assert!(rt.delete_note(&token_a, note.id, false).await.unwrap());

    // Every hint shape a foreign caller can send reads the same: NotFound,
    // never a kind mismatch that names the stored kind.
    let arms: [(uuid::Uuid, Option<&str>); 6] = [
        (entity.id, Some("person")),
        (entity.id, Some("concept")),
        (entity.id, None),
        (note.id, Some("decision")),
        (note.id, Some("observation")),
        (note.id, None),
    ];
    let mut foreign_messages = Vec::new();
    for (id, hint) in arms {
        let mut params = json!({"id": id.to_string()});
        if let Some(hint) = hint {
            params["kind"] = json!(hint);
        }
        let err = pack
            .handle_restore(&token_b, params, &registry)
            .await
            .expect_err("foreign caller must not restore or learn the kind");
        assert!(
            matches!(err, khive_runtime::RuntimeError::NotFound(_)),
            "hint {hint:?} on {id}: expected NotFound, got {err:?}"
        );
        let message = err.to_string();
        assert!(
            !message.contains("kind mismatch") && !message.contains("exists with kind"),
            "hint {hint:?} on {id} disclosed the kind: {message}"
        );
        foreign_messages.push(message.replace(&id.to_string(), "<id>"));
    }
    foreign_messages.dedup();
    assert_eq!(
        foreign_messages.len(),
        1,
        "hinted and hint-less foreign restores must be indistinguishable: {foreign_messages:?}"
    );

    // Control: the owner still gets the kind mismatch for a wrong hint, and
    // restores with the right one.
    let owner_mismatch = pack
        .handle_restore(
            &token_a,
            json!({"id": entity.id.to_string(), "kind": "person"}),
            &registry,
        )
        .await
        .expect_err("owner with a wrong hint gets the mismatch");
    assert!(
        matches!(owner_mismatch, khive_runtime::RuntimeError::InvalidInput(ref m) if m.contains("kind mismatch")),
        "owner control: {owner_mismatch:?}"
    );
    let restored = pack
        .handle_restore(
            &token_a,
            json!({"id": entity.id.to_string(), "kind": "concept"}),
            &registry,
        )
        .await
        .expect("owner restores with the right hint");
    assert_eq!(restored["restored"], true);
}

#[tokio::test]
async fn restoring_a_deleted_endpoint_restores_traversal_without_hiding_the_edge() {
    use khive_types::EdgeRelation;

    let (rt, token, pack, registry) = configured_kg_pack().await;
    let source = rt
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "traverse source",
            None,
            None,
            vec![],
        )
        .await
        .map(|(record, _report)| record)
        .expect("create source");
    let target = rt
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "traverse target",
            None,
            None,
            vec![],
        )
        .await
        .map(|(record, _report)| record)
        .expect("create target");
    let edge = rt
        .link(
            &token,
            source.id,
            target.id,
            EdgeRelation::Extends,
            0.8,
            None,
        )
        .await
        .expect("create edge");

    let before = registry
        .dispatch(
            "traverse",
            json!({"roots": [source.id.to_string()], "max_depth": 1}),
        )
        .await
        .expect("initial traversal");
    assert_eq!(before.as_array().map(Vec::len), Some(1));
    assert!(before[0]["nodes"]
        .as_array()
        .is_some_and(|nodes| nodes.len() >= 2));

    assert!(rt.delete_entity(&token, target.id, false).await.unwrap());
    let edge_read = registry
        .dispatch("get", json!({"id": edge.id.to_string()}))
        .await
        .expect("edge remains directly readable");
    assert_eq!(edge_read["id"], edge.id.to_string());
    let suppressed = registry
        .dispatch(
            "traverse",
            json!({"roots": [source.id.to_string()], "max_depth": 1}),
        )
        .await
        .expect("traversal after endpoint deletion");
    assert_eq!(suppressed.as_array().map(Vec::len), Some(1));
    assert_eq!(suppressed[0]["nodes"].as_array().map(Vec::len), Some(1));

    let restored = pack
        .handle_restore(&token, json!({"id": target.id.to_string()}), &registry)
        .await
        .expect("restore endpoint");
    assert_eq!(restored["restored"], true);
    let after = registry
        .dispatch(
            "traverse",
            json!({"roots": [source.id.to_string()], "max_depth": 1}),
        )
        .await
        .expect("traversal after endpoint restore");
    assert_eq!(
        after[0]["nodes"].as_array().map(Vec::len),
        before[0]["nodes"].as_array().map(Vec::len)
    );
}

#[tokio::test]
async fn resolve_dispatch_on_merged_uuid_returns_redirect_marker() {
    let (rt, token, _pack, _registry) = configured_kg_pack().await;
    let mut builder = khive_runtime::VerbRegistryBuilder::new();
    builder.register(crate::KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");
    let _ = token;

    let into = rt
        .create_entity_with_embedding_report(&token, "concept", None, "Kept", None, None, vec![])
        .await
        .map(|(record, _report)| record)
        .expect("create into entity");
    let from = rt
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "Absorbed",
            None,
            None,
            vec![],
        )
        .await
        .map(|(record, _report)| record)
        .expect("create from entity");

    registry
        .dispatch(
            "merge",
            json!({
                "kind": "entity",
                "into_id": into.id.to_string(),
                "from_id": from.id.to_string(),
                "force": true,
            }),
        )
        .await
        .expect("merge dispatch must succeed");

    let result = registry
        .dispatch("resolve", json!({ "refs": [from.id.to_string()] }))
        .await
        .expect("resolve dispatch must succeed (NotFound is a status, not an error)");

    assert_eq!(result["results"][0]["status"], "resolved");
    assert_eq!(result["results"][0]["id"], json!(into.id));
    assert_eq!(result["results"][0]["redirected_from"], json!([from.id]));
}

// The reason this change exists: before it, a create through the kg verbs left an
// audit row at the exec layer and no domain event at all, so the event plane could
// say what left the graph and not what entered it. This walks create, update and
// delete for both substrates and requires all six domain kinds, each exactly once
// and each carrying its own record as the target. Audit rows are emitted a layer
// above the pack registry, so they are outside this test's reach by construction;
// what is in reach is the half that was missing.
#[tokio::test]
async fn every_kg_write_emits_its_domain_event() {
    use khive_storage::{event::EventFilter, PageRequest};
    use khive_types::EventKind;
    use std::collections::BTreeMap;
    use uuid::Uuid;

    let (rt, token, pack, registry) = configured_kg_pack().await;

    let entity = pack
        .handle_create(
            &token,
            json!({
                "kind": "entity",
                "entity_kind": "concept",
                "name": "domain-event-arm",
            }),
            &registry,
        )
        .await
        .expect("create entity");
    let entity_id =
        Uuid::parse_str(entity["id"].as_str().expect("entity id")).expect("entity uuid");

    let note = pack
        .handle_create(
            &token,
            json!({
                "kind": "note",
                "note_kind": "observation",
                "content": "domain event arm",
            }),
            &registry,
        )
        .await
        .expect("create note");
    let note_id = Uuid::parse_str(note["id"].as_str().expect("note id")).expect("note uuid");

    pack.handle_update(
        &token,
        json!({"id": entity_id, "description": "updated by the domain event arm"}),
        &registry,
    )
    .await
    .expect("update entity");
    pack.handle_update(
        &token,
        json!({"id": note_id, "content": "domain event arm, updated"}),
        &registry,
    )
    .await
    .expect("update note");

    pack.handle_delete(&token, json!({"id": entity_id}), &registry)
        .await
        .expect("delete entity");
    pack.handle_delete(&token, json!({"id": note_id}), &registry)
        .await
        .expect("delete note");

    let page = rt
        .events(&token)
        .expect("event store")
        .query_events(
            EventFilter::default(),
            PageRequest {
                offset: 0,
                limit: 500,
            },
        )
        .await
        .expect("query every event in the namespace");

    let mut by_kind: BTreeMap<String, Vec<Option<Uuid>>> = BTreeMap::new();
    for event in &page.items {
        by_kind
            .entry(format!("{:?}", event.kind))
            .or_default()
            .push(event.target_id);
    }
    let census: Vec<(String, usize)> = by_kind
        .iter()
        .map(|(kind, targets)| (kind.clone(), targets.len()))
        .collect();

    for (kind, expected_target) in [
        (EventKind::EntityCreated, entity_id),
        (EventKind::EntityUpdated, entity_id),
        (EventKind::EntityDeleted, entity_id),
        (EventKind::NoteCreated, note_id),
        (EventKind::NoteUpdated, note_id),
        (EventKind::NoteDeleted, note_id),
    ] {
        let key = format!("{kind:?}");
        let targets = by_kind.get(&key).cloned().unwrap_or_default();
        assert_eq!(
            targets.len(),
            1,
            "expected exactly one {key} event; kind census was {census:?}"
        );
        assert_eq!(
            targets[0],
            Some(expected_target),
            "{key} must target the record it describes; kind census was {census:?}"
        );
    }
}

// `context` walks edges, and an edge endpoint is any record kind, but it used to
// hydrate record metadata from the entity store alone and silently skip whatever
// it could not find there. The visible symptom was the worst shape available: an
// empty neighbour list beside `dropped.neighbors == 0`, because the notes were
// dropped in assembly before the budget stage ever counted them, so both halves
// of the response were true and the caller had no way to tell.
//
// The fixture mixes substrates on purpose. An implementation that hydrates only
// entities returns one of three and fails the count; one that returns the notes
// without saying which store they came from fails the substrate assertion; one
// that returns them without their own kind fails the kind assertion, and kind is
// what tells a task from an observation.
// `handle_context` reaches the config-ledger seam, so the workspace census in
// khive-runtime requires this group. It is the first test in this crate to take it.
#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn context_returns_note_neighbours_and_names_their_substrate() {
    let (rt, token, pack, registry) = configured_kg_pack().await;

    let anchor = rt
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "context-substrate-anchor",
            None,
            None,
            vec![],
        )
        .await
        .map(|(record, _report)| record)
        .expect("create anchor");
    let sibling = rt
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "context-substrate-sibling",
            None,
            None,
            vec![],
        )
        .await
        .map(|(record, _report)| record)
        .expect("create sibling entity neighbour");
    let observation = rt
        .create_note(
            &token,
            "observation",
            None,
            "an observation about the anchor",
            None,
            None,
            vec![],
        )
        .await
        .expect("create observation");
    let question = rt
        .create_note(
            &token,
            "question",
            Some("a named question"),
            "why does the anchor exist",
            None,
            None,
            vec![],
        )
        .await
        .expect("create question");

    for (source, relation) in [
        (sibling.id, "extends"),
        (observation.id, "annotates"),
        (question.id, "annotates"),
    ] {
        pack.handle_link(
            &token,
            json!({
                "source_id": source,
                "target_id": anchor.id,
                "relation": relation,
            }),
            &registry,
        )
        .await
        .unwrap_or_else(|e| panic!("link {relation}: {e}"));
    }

    // The control: the neighbour walk itself sees all three. Any shortfall in
    // `context` below is therefore hydration and not the edges.
    let neighbours = pack
        .handle_neighbors(
            &token,
            json!({"node_id": anchor.id, "direction": "both"}),
            &registry,
        )
        .await
        .expect("neighbors");
    assert_eq!(
        neighbours
            .as_array()
            .expect("neighbors returns an array")
            .len(),
        3,
        "control: the neighbour walk must see all three endpoints: {neighbours}"
    );

    let ctx = pack
        .handle_context(
            &token,
            json!({"entity_ids": [anchor.id.to_string()], "hops": 1}),
            &registry,
        )
        .await
        .expect("context");

    let anchors = ctx["anchors"].as_array().expect("anchors array");
    assert_eq!(anchors.len(), 1, "one anchor was asked for: {ctx}");
    let returned = anchors[0]["neighbors"].as_array().expect("neighbors array");
    assert_eq!(
        returned.len(),
        3,
        "context must return every neighbour the walk found; dropped={:?} truncated={:?} got={returned:?}",
        ctx["dropped"],
        ctx["truncated"]
    );

    let mut by_id: std::collections::BTreeMap<String, &serde_json::Value> =
        std::collections::BTreeMap::new();
    for n in returned {
        by_id.insert(n["id"].as_str().expect("neighbour id").to_string(), n);
    }

    let entity_neighbour = by_id
        .get(&sibling.id.to_string())
        .expect("the entity neighbour must still be there");
    assert_eq!(entity_neighbour["substrate"], json!("entity"));
    assert_eq!(entity_neighbour["kind"], json!("concept"));

    let note_neighbour = by_id
        .get(&observation.id.to_string())
        .expect("the observation must be there");
    assert_eq!(note_neighbour["substrate"], json!("note"));
    assert_eq!(note_neighbour["kind"], json!("observation"));
    assert_eq!(
        note_neighbour["description"],
        json!("an observation about the anchor"),
        "a note's body stands in for a description"
    );

    let named_note = by_id
        .get(&question.id.to_string())
        .expect("the question must be there");
    assert_eq!(named_note["substrate"], json!("note"));
    assert_eq!(named_note["kind"], json!("question"));
    assert_eq!(named_note["name"], json!("a named question"));
}

/// `delete` names what it removed. The response `kind` used to be the caller's own
/// request parameter handed back, so a delete by a bare id or a hex prefix answered
/// `null` and a delete that named a kind answered that same string whatever the row
/// turned out to be. Neither value carried anything the server resolved, which is the
/// one thing a caller cannot work out for itself after the row is gone.
#[tokio::test]
async fn delete_reports_the_kind_it_resolved_not_the_one_it_was_given() {
    use crate::KgPack;
    use khive_runtime::{KhiveRuntime, Namespace, VerbRegistryBuilder};

    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(rt.clone()));
    let registry = builder.build().expect("registry build");
    let token = rt.authorize(Namespace::local()).expect("authorize local");

    // Entity, deleted by a bare id: the caller named no kind at all.
    let entity = rt
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "resolved kind subject",
            None,
            None,
            vec![],
        )
        .await
        .map(|(record, _report)| record)
        .expect("create entity");
    let out = registry
        .dispatch("delete", json!({"id": entity.id.to_string()}))
        .await
        .expect("delete by bare id must succeed");
    assert_eq!(out["deleted"], json!(true));
    assert_eq!(
        out["kind"],
        json!("concept"),
        "a bare-id delete must report the kind the row carried, not null: {out}"
    );

    // Note, deleted by a bare id: the other substrate, same question.
    let note = rt
        .create_note(
            &token,
            "insight",
            None,
            "resolved kind note",
            None,
            None,
            vec![],
        )
        .await
        .expect("create note");
    let out = registry
        .dispatch("delete", json!({"id": note.id.to_string()}))
        .await
        .expect("delete note by bare id must succeed");
    assert_eq!(out["kind"], json!("insight"), "note kind: {out}");

    // Deleted with the generic spelling: the specific kind still comes back. This is
    // the arm the old code passed by accident, because it echoed "entity" verbatim.
    let generic = rt
        .create_entity_with_embedding_report(
            &token,
            "project",
            None,
            "generic spelling subject",
            None,
            None,
            vec![],
        )
        .await
        .map(|(record, _report)| record)
        .expect("create entity");
    let out = registry
        .dispatch(
            "delete",
            json!({"id": generic.id.to_string(), "kind": "entity"}),
        )
        .await
        .expect("delete with the generic kind must succeed");
    assert_eq!(
        out["kind"],
        json!("project"),
        "a generic `entity` request must resolve to the specific kind: {out}"
    );

    // The mismatch guard is unchanged: naming the wrong kind still refuses, and this
    // arm is what stops the fix from being read as "kind is now ignored".
    let guarded = rt
        .create_entity_with_embedding_report(
            &token,
            "concept",
            None,
            "mismatch subject",
            None,
            None,
            vec![],
        )
        .await
        .map(|(record, _report)| record)
        .expect("create entity");
    let err = registry
        .dispatch(
            "delete",
            json!({"id": guarded.id.to_string(), "kind": "project"}),
        )
        .await
        .expect_err("a kind that does not match the row must refuse");
    assert!(
        format!("{err}").contains("kind mismatch"),
        "expected a kind mismatch refusal, got: {err}"
    );
}

// ---- scan: the secret gate's verdict without a write ----

/// The probe and the write path must agree on both signs, and the probe's
/// `message` must be byte-identical to the refusal the write returns, because
/// consumers use the probe to decide whether to spend the write at all.
#[tokio::test]
async fn scan_agrees_with_the_note_write_on_a_refused_and_an_accepted_body() {
    let (_rt, _token, _pack, registry) = configured_kg_pack().await;
    let secret = format!("sk-proj-{}", "A".repeat(80));
    let refused = format!("rotate this credential before the release: {secret}");

    let probe = registry
        .dispatch("scan", json!({"content": refused}))
        .await
        .expect("scan reports a refusal, it does not fail on one");
    assert_eq!(probe["would_refuse"], json!(true), "{probe}");
    assert_eq!(probe["location"], json!("note.content"), "{probe}");
    assert!(probe["detector"].is_string(), "{probe}");
    assert!(
        !probe.to_string().contains(&secret),
        "the probe response must never echo the candidate: {probe}"
    );

    let write_err = registry
        .dispatch("create", json!({"kind": "observation", "content": refused}))
        .await
        .expect_err("the write must refuse the same body");
    assert_eq!(
        Some(write_err.to_string().as_str()),
        probe["message"].as_str(),
        "probe message must equal the write's refusal text"
    );

    let clean = "a plain observation about the build cache".to_string();
    let probe = registry
        .dispatch("scan", json!({"content": clean}))
        .await
        .expect("scan succeeds on a clean body");
    assert_eq!(probe["would_refuse"], json!(false), "{probe}");
    assert!(probe["message"].is_null(), "{probe}");
    assert!(probe["detector"].is_null(), "{probe}");
    assert_eq!(probe["masked_preview"]["content"], json!(clean), "{probe}");
    registry
        .dispatch("create", json!({"kind": "observation", "content": clean}))
        .await
        .expect("the write must accept the same body");
}

/// A credential inside `properties` is refused by the write path with the
/// location `note.properties`; the probe reports the same field.
#[tokio::test]
async fn scan_locates_a_secret_in_properties_where_the_write_refuses_it() {
    let (_rt, _token, _pack, registry) = configured_kg_pack().await;
    let secret = format!("sk-proj-{}", "B".repeat(80));
    let params = json!({
        "content": "clean body",
        "name": "clean name",
        "properties": {"neighbor": "550e8400-e29b-41d4-a716-446655440000", "token": secret},
    });

    let probe = registry
        .dispatch("scan", params.clone())
        .await
        .expect("scan succeeds");
    assert_eq!(probe["would_refuse"], json!(true), "{probe}");
    assert_eq!(probe["location"], json!("note.properties"), "{probe}");
    assert!(!probe.to_string().contains(&secret), "{probe}");

    let mut write = params;
    write["kind"] = json!("observation");
    let write_err = registry
        .dispatch("create", write)
        .await
        .expect_err("the write must refuse");
    assert_eq!(
        Some(write_err.to_string().as_str()),
        probe["message"].as_str(),
        "{write_err}"
    );
}

/// `scan` takes only what a note write scans; an unknown field is refused so
/// a caller cannot believe a field was checked that never was.
#[tokio::test]
async fn scan_refuses_unknown_fields() {
    let (_rt, _token, _pack, registry) = configured_kg_pack().await;
    let err = registry
        .dispatch("scan", json!({"content": "x", "tags": ["a"]}))
        .await
        .expect_err("unknown field must be refused");
    assert!(err.to_string().contains("tags"), "{err}");
}

const ISSUE_2738_RESERVED_ERROR: &str = concat!(
    "invalid input: property key `khive:secret_gate` is runtime-owned and cannot be ",
    "created, replaced, merged, or removed by callers"
);

#[tokio::test]
async fn issue_2738_scan_reserved_key_matches_write_error() {
    let (_rt, _token, _pack, registry) = configured_kg_pack().await;
    for properties in [
        None,
        Some(Value::Null),
        Some(json!({})),
        Some(json!({"topic": "build"})),
    ] {
        let mut params = json!({"content": "ordinary observation", "name": "ordinary name"});
        if let Some(properties) = properties {
            params["properties"] = properties;
        }
        let before = registry.dispatch("stats", json!({})).await.unwrap();
        let probe = registry.dispatch("scan", params.clone()).await.unwrap();
        assert_eq!(
            probe,
            json!({
                "would_refuse": false, "detector": null, "trigger": null,
                "masked": null, "location": null, "message": null,
                "masked_preview": {"content": "ordinary observation", "name": "ordinary name"},
            })
        );
        assert_eq!(registry.dispatch("stats", json!({})).await.unwrap(), before);
        let expected_properties = params["properties"].clone();
        params["kind"] = json!("observation");
        let written = registry
            .dispatch("create", params)
            .await
            .expect("clean control writes");
        assert_eq!(written["properties"], expected_properties);
        assert_eq!(written["content"], "ordinary observation");
        let after = registry.dispatch("stats", json!({})).await.unwrap();
        assert_eq!(
            after["notes"].as_u64(),
            before["notes"].as_u64().map(|n| n + 1)
        );
    }

    for value in [Value::Null, json!(false), json!({}), json!("caller")] {
        let params = json!({
            "content": "ordinary observation", "name": "ordinary name",
            "properties": {"khive:secret_gate": value},
        });
        let before = registry.dispatch("stats", json!({})).await.unwrap();
        let mut write = params.clone();
        write["kind"] = json!("observation");
        let write_failure = registry
            .dispatch_with_disposition("create", write, None)
            .await
            .expect_err("reserved key write refuses");
        let (write_error, write_disposition) = write_failure.into_parts();
        assert!(matches!(
            &write_error,
            khive_runtime::RuntimeError::InvalidInput(_)
        ));
        assert_eq!(write_error.to_string(), ISSUE_2738_RESERVED_ERROR);
        assert_eq!(registry.dispatch("stats", json!({})).await.unwrap(), before);

        let scan_failure = registry
            .dispatch_with_disposition("scan", params, None)
            .await
            .expect_err("reserved top-level key must fail scan with the write error");
        let (scan_error, scan_disposition) = scan_failure.into_parts();
        assert!(matches!(
            &scan_error,
            khive_runtime::RuntimeError::InvalidInput(_)
        ));
        assert_eq!(scan_error.to_string(), ISSUE_2738_RESERVED_ERROR);
        assert_eq!(scan_error.to_string(), write_error.to_string());
        let write_payload = khive_runtime::runtime_error_value(write_error, write_disposition);
        let scan_payload = khive_runtime::runtime_error_value(scan_error, scan_disposition);
        assert_eq!(
            write_payload,
            json!({
                "kind": "runtime_error", "message": ISSUE_2738_RESERVED_ERROR,
                "domain_disposition": "unknown",
            })
        );
        assert_eq!(scan_payload, write_payload);
        assert_eq!(registry.dispatch("stats", json!({})).await.unwrap(), before);
    }
}

#[tokio::test]
async fn issue_2738_scan_nested_reserved_spelling_stays_content() {
    let (_rt, _token, _pack, registry) = configured_kg_pack().await;
    for properties in [
        json!({"metadata": {"khive:secret_gate": "ordinary"}}),
        json!({"metadata": [{"khive:secret_gate": null}]}),
        json!({"description": "khive:secret_gate"}),
        json!({"khive:secret_gate_extra": "ordinary", "Khive:secret_gate": false}),
    ] {
        let params = json!({
            "content": "ordinary observation", "name": "ordinary name",
            "properties": properties,
        });
        let before = registry.dispatch("stats", json!({})).await.unwrap();
        let probe = registry
            .dispatch("scan", params.clone())
            .await
            .expect("nested spelling scans clean");
        assert_eq!(
            probe,
            json!({
                "would_refuse": false, "detector": null, "trigger": null,
                "masked": null, "location": null, "message": null,
                "masked_preview": {"content": "ordinary observation", "name": "ordinary name"},
            })
        );
        assert_eq!(registry.dispatch("stats", json!({})).await.unwrap(), before);
        let mut write = params;
        write["kind"] = json!("observation");
        let written = registry
            .dispatch("create", write)
            .await
            .expect("nested spelling writes");
        let stored = registry
            .dispatch("get", json!({"id": written["id"]}))
            .await
            .unwrap();
        assert_eq!(written["properties"], properties);
        assert_eq!(stored["properties"], properties);
        assert_eq!(stored["content"], "ordinary observation");
        assert_eq!(stored["name"], "ordinary name");
        let after = registry.dispatch("stats", json!({})).await.unwrap();
        assert_eq!(
            after["notes"].as_u64(),
            before["notes"].as_u64().map(|n| n + 1)
        );
    }
}

#[tokio::test]
async fn issue_2738_scan_reserved_key_precedes_content_detectors() {
    let (_rt, _token, _pack, registry) = configured_kg_pack().await;
    let secret = format!("sk-proj-{}", "C".repeat(80));
    let cases = [
        (
            "note.content",
            json!({"content": secret, "name": "ordinary", "properties": {}}),
        ),
        (
            "note.name",
            json!({"content": "ordinary", "name": secret, "properties": {}}),
        ),
        (
            "note.properties",
            json!({"content": "ordinary", "name": "ordinary", "properties": {"token": secret}}),
        ),
    ];
    // Establish every detector control before the first assertion that fails on the old scan.
    for (location, params) in &cases {
        let before = registry.dispatch("stats", json!({})).await.unwrap();
        let probe = registry
            .dispatch("scan", params.clone())
            .await
            .expect("detector verdict");
        assert_eq!(probe["would_refuse"], true);
        assert_eq!(probe["location"].as_str(), Some(*location));
        assert!(probe["detector"].is_string());
        assert!(!probe.to_string().contains(&secret));
        let mut write = params.clone();
        write["kind"] = json!("observation");
        let write_error = registry
            .dispatch("create", write)
            .await
            .expect_err("detector write refuses");
        assert!(matches!(
            &write_error,
            khive_runtime::RuntimeError::SecretDetected(_)
        ));
        assert_eq!(probe["message"], json!(write_error.to_string()));
        assert_eq!(registry.dispatch("stats", json!({})).await.unwrap(), before);
    }

    for (_location, mut params) in cases {
        params["properties"]["khive:secret_gate"] = json!({});
        let before = registry.dispatch("stats", json!({})).await.unwrap();
        let mut write = params.clone();
        write["kind"] = json!("observation");
        let write_error = registry
            .dispatch("create", write)
            .await
            .expect_err("reservation wins on write");
        assert!(matches!(
            &write_error,
            khive_runtime::RuntimeError::InvalidInput(_)
        ));
        assert_eq!(write_error.to_string(), ISSUE_2738_RESERVED_ERROR);
        let scan_error = registry
            .dispatch("scan", params)
            .await
            .expect_err("reservation must precede content, name and properties detectors");
        assert!(matches!(
            &scan_error,
            khive_runtime::RuntimeError::InvalidInput(_)
        ));
        assert_eq!(scan_error.to_string(), write_error.to_string());
        assert!(!scan_error.to_string().contains(&secret));
        assert_eq!(registry.dispatch("stats", json!({})).await.unwrap(), before);
    }
}

// #2750: `similar_existing` is the field a caller reads to decide whether to
// link instead of create, so the distinction it has to keep is between "the
// comparison ran and nothing qualified" and "the comparison did not run".
// Emitting the array only when non-empty made those the same observation.
//
// The near-duplicate arm uses the SAME name on purpose: its job is to prove the
// array carries candidates and their shape, not to measure how fuzzy the scorer
// is. A fixture that also depended on the scorer's tolerance would fail for two
// unrelated reasons and distinguish neither.
#[tokio::test]
async fn issue2750_entity_create_always_reports_similar_existing_and_whether_it_could_look() {
    let (_rt, token, pack, registry) = configured_kg_endpoint_test_surface();

    // The comparison runs against a store with no other concept, so the empty
    // array here is an ANSWER. Before the fix the field was absent and a caller
    // could not tell this from a search that failed.
    let first = pack
        .handle_create(
            &token,
            json!({"kind": "concept", "name": "Vector quantization"}),
            &registry,
        )
        .await
        .expect("first entity creates");
    assert_eq!(
        first["similar_existing"],
        json!([]),
        "an entity create must report the comparison's result, even when empty: {first}"
    );
    assert_eq!(
        first["similar_existing_unavailable_reason"],
        Value::Null,
        "the comparison ran, so nothing is unavailable: {first}"
    );

    let second = pack
        .handle_create(
            &token,
            json!({"kind": "concept", "name": "Vector quantization"}),
            &registry,
        )
        .await
        .expect("near-duplicate entity creates");
    let candidates = second["similar_existing"]
        .as_array()
        .expect("similar_existing is an array");
    let candidate = candidates
        .iter()
        .find(|c| c["id"] == first["id"])
        .unwrap_or_else(|| panic!("the first entity must be offered as a candidate: {second}"));
    assert_eq!(candidate["name"], json!("Vector quantization"));
    assert!(
        candidate["score"].as_f64().is_some_and(|s| s >= 0.1),
        "a candidate carries the score that admitted it: {candidate}"
    );
    assert!(candidates.len() <= 3, "at most three candidates: {second}");
    assert_eq!(second["similar_existing_unavailable_reason"], Value::Null);

    // Opting out suppresses both fields together. Without this arm, a change
    // that emitted `similar_existing: []` unconditionally would satisfy every
    // assertion above while quietly reporting a comparison nobody asked for.
    let skipped = pack
        .handle_create(
            &token,
            json!({
                "kind": "concept",
                "name": "Vector quantization",
                "skip_dedup_check": true,
            }),
            &registry,
        )
        .await
        .expect("opted-out entity creates");
    assert!(
        skipped.get("similar_existing").is_none()
            && skipped.get("similar_existing_unavailable_reason").is_none(),
        "skip_dedup_check suppresses both fields: {skipped}"
    );

    // Notes have no dedup comparison at all, so neither field may appear —
    // an empty array there would assert something was checked that never was.
    let note = pack
        .handle_create(
            &token,
            json!({"kind": "observation", "content": "Vector quantization"}),
            &registry,
        )
        .await
        .expect("note creates");
    assert!(
        note.get("similar_existing").is_none()
            && note.get("similar_existing_unavailable_reason").is_none(),
        "a note create reports no dedup comparison: {note}"
    );
}

#[tokio::test]
async fn singleton_entity_create_content_refusal_names_description() {
    use crate::KgPack;
    use khive_runtime::{KhiveRuntime, RuntimeConfig, VerbRegistryBuilder};

    fn record_counts(runtime: &KhiveRuntime) -> (i64, i64) {
        runtime
            .backend()
            .pool()
            .writer()
            .expect("fixture writer")
            .autocommit(|conn| {
                let entities = conn.query_row("SELECT COUNT(*) FROM entities", [], |row| {
                    row.get::<_, i64>(0)
                })?;
                let notes =
                    conn.query_row("SELECT COUNT(*) FROM notes", [], |row| row.get::<_, i64>(0))?;
                Ok((entities, notes))
            })
            .expect("actual stored record counts")
    }

    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        ..RuntimeConfig::no_embeddings()
    })
    .unwrap();
    let token = runtime
        .authorize(khive_runtime::Namespace::local())
        .unwrap();
    let pack = KgPack::new(runtime.clone());
    let mut builder = VerbRegistryBuilder::new();
    builder.register(KgPack::new(runtime.clone()));
    let registry = builder.build().expect("KG registry");
    let before = record_counts(&runtime);
    for kind in ["entity", "concept"] {
        let error = pack
            .handle_create(
                &token,
                json!({
                    "kind": kind, "entity_kind": "concept", "name": "wrong substrate field",
                    "content": "must not be silently discarded", "skip_dedup_check": true,
                }),
                &registry,
            )
            .await
            .expect_err("singleton entity content must refuse");
        let message = error.to_string();
        assert!(
            message.contains("content"),
            "refusal names content: {message}"
        );
        assert!(
            message.contains("description"),
            "refusal names the correct entity field: {message}"
        );
        assert_eq!(
            record_counts(&runtime),
            before,
            "refusal writes neither entities nor notes"
        );
    }
    // Preserve the original typed decoder error rather than replacing it with
    // the new valid-string wrong-substrate diagnostic.
    let malformed = pack
        .handle_create(
            &token,
            json!({
                "kind": "concept", "name": "malformed content", "content": 17,
            }),
            &registry,
        )
        .await
        .expect_err("non-string content still fails decoding");
    assert!(
        malformed.to_string().contains("invalid type"),
        "{malformed}"
    );
    assert_eq!(record_counts(&runtime), before);

    let entity = pack
        .handle_create(
            &token,
            json!({
                "kind": "concept", "name": "proper entity", "description": "entity description",
                "skip_dedup_check": true,
            }),
            &registry,
        )
        .await
        .expect("proper description succeeds");
    let entity_id = uuid::Uuid::parse_str(entity["id"].as_str().unwrap()).unwrap();
    assert_eq!(
        runtime
            .get_entity(&token, entity_id)
            .await
            .unwrap()
            .description
            .as_deref(),
        Some("entity description")
    );
    let note = pack
        .handle_create(
            &token,
            json!({
                "kind": "note", "content": "ordinary note content", "skip_dedup_check": true,
            }),
            &registry,
        )
        .await
        .expect("note content stays valid");
    let note_id = uuid::Uuid::parse_str(note["id"].as_str().unwrap()).unwrap();
    assert_eq!(
        runtime
            .notes(&token)
            .unwrap()
            .get_note(note_id)
            .await
            .unwrap()
            .unwrap()
            .content,
        "ordinary note content"
    );
    assert_eq!(record_counts(&runtime), (before.0 + 1, before.1 + 1));
}
