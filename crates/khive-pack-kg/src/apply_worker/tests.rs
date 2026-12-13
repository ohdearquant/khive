use super::*;
use async_trait::async_trait;
use khive_runtime::{
    EdgeListFilter, EmbedderProvider, KhiveRuntime, Namespace, VerbRegistryBuilder,
};
use khive_storage::types::{PageRequest, SqlStatement, SqlValue};
use khive_types::{Id128, NoteDraft, ProposalChangeset, ProposalCreatedPayload};
use lattice_embed::{EmbedError, EmbeddingModel, EmbeddingService, MAX_TEXT_BYTES};
use uuid::Uuid;

#[tokio::test]
async fn canonical_committed_reindex_failure_preserves_applying_and_cannot_replay() {
    let (rt, tok) = setup();
    ensure_schema(&rt).await;
    let entity = rt
        .create_entity_with_embedding_report(
            &tok,
            "concept",
            None,
            "CanonicalBeforeReindexFailure",
            None,
            None,
            vec![],
        )
        .await
        .unwrap()
        .0;
    let envelope = khive_changeset::Envelope::new(
        "fixture",
        "fixture-family",
        khive_types::Timestamp::from_secs(1),
    );
    let op = serde_json::json!({"op":"update","target_id":entity.id,
        "patch":{"target":"entity","name":"CanonicalCommitted"},
        "preimage":{"target":"entity","name":"CanonicalBeforeReindexFailure"}});
    let proposal_id = Uuid::new_v4();
    seed_proposal_created_event(
        &rt,
        &tok,
        proposal_id,
        ProposalChangeset::Canonical {
            schema_version: khive_changeset::CURRENT_SCHEMA_VERSION,
            delta: format!("{}\n{op}\n", serde_json::to_string(&envelope).unwrap()),
        },
    )
    .await;
    insert_projection_row(&rt, &tok, proposal_id, "approved").await;
    replace_fts_entities_with_incompatible_table(&rt).await;
    let registry = build_registry(&rt);
    let worker = ProposalApplyWorker::new(rt.clone());
    worker
        .maybe_apply(&tok, proposal_id, &registry, None)
        .await
        .unwrap();
    let committed = rt.get_entity(&tok, entity.id).await.unwrap();
    assert_eq!(committed.name, "CanonicalCommitted");
    let row = ProposalsProjectionWorker::new(rt.clone())
        .get_proposal_row(&tok, proposal_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.status, "applying");
    let events = rt.events(&tok).unwrap();
    assert_eq!(
        events
            .count_events(EventFilter {
                kinds: vec![EventKind::ProposalApplied],
                payload_proposal_id: Some(proposal_id),
                ..Default::default()
            })
            .await
            .unwrap(),
        0
    );
    worker
        .maybe_apply(&tok, proposal_id, &registry, None)
        .await
        .unwrap();
    assert_eq!(
        rt.get_entity(&tok, entity.id).await.unwrap().updated_at,
        committed.updated_at
    );
}

struct TruncationService;

#[async_trait]
impl EmbeddingService for TruncationService {
    async fn embed(
        &self,
        texts: &[String],
        _model: EmbeddingModel,
    ) -> Result<Vec<Vec<f32>>, EmbedError> {
        Ok(texts.iter().map(|_| vec![0.5]).collect())
    }

    fn supports_model(&self, _model: EmbeddingModel) -> bool {
        true
    }

    fn name(&self) -> &'static str {
        "proposal-truncation-test"
    }
}

struct TruncationProvider;

#[async_trait]
impl EmbedderProvider for TruncationProvider {
    fn name(&self) -> &str {
        "proposal-truncation-test"
    }

    fn dimensions(&self) -> usize {
        1
    }

    async fn build(&self) -> khive_runtime::RuntimeResult<std::sync::Arc<dyn EmbeddingService>> {
        Ok(std::sync::Arc::new(TruncationService))
    }
}

fn setup() -> (KhiveRuntime, NamespaceToken) {
    let rt = KhiveRuntime::memory().expect("in-memory runtime");
    let tok = rt.authorize(Namespace::local()).unwrap();
    (rt, tok)
}

fn build_registry(rt: &KhiveRuntime) -> VerbRegistry {
    let mut builder = VerbRegistryBuilder::new();
    builder.register(crate::KgPack::new(rt.clone()));
    builder.build().expect("registry build")
}

async fn ensure_schema(rt: &KhiveRuntime) {
    let sql = rt.sql();
    let mut writer = sql.writer().await.expect("writer");
    writer
        .execute(SqlStatement {
            sql: "\
            CREATE TABLE IF NOT EXISTS proposals_open (\
                proposal_id TEXT PRIMARY KEY, \
                namespace TEXT NOT NULL, \
                proposer TEXT NOT NULL, \
                title TEXT NOT NULL, \
                status TEXT NOT NULL, \
                created_at INTEGER NOT NULL, \
                updated_at INTEGER NOT NULL, \
                expiry INTEGER, \
                last_decision TEXT, \
                review_count INTEGER NOT NULL DEFAULT 0, \
                approve_count INTEGER NOT NULL DEFAULT 0, \
                reject_count INTEGER NOT NULL DEFAULT 0\
            )"
            .to_string(),
            params: vec![],
            label: Some("test.ensure_schema".into()),
        })
        .await
        .expect("create table");
}

async fn replace_fts_entities_with_incompatible_table(rt: &KhiveRuntime) {
    let sql = rt.sql();
    let mut writer = sql.writer().await.expect("writer for FTS fault setup");
    writer
        .execute_script(
            "DROP TABLE fts_entities; \
             CREATE TABLE fts_entities (broken_column TEXT);"
                .to_string(),
        )
        .await
        .expect("replace FTS table to inject post-commit reindex failure");
}

async fn install_committed_edge_resolution_fault(rt: &KhiveRuntime) {
    let sql = rt.sql();
    let mut writer = sql
        .writer()
        .await
        .expect("writer for edge-resolution fault setup");
    writer
        .execute_script(
            "CREATE TRIGGER test_rewrite_committed_edge \
             AFTER INSERT ON graph_edges \
             WHEN NEW.relation = 'extends' \
             BEGIN \
               UPDATE graph_edges \
               SET relation = 'variant_of', updated_at = updated_at + 1 \
               WHERE namespace = NEW.namespace AND id = NEW.id; \
             END;"
                .to_string(),
        )
        .await
        .expect("install edge-resolution fault trigger");
}

async fn insert_projection_row(
    rt: &KhiveRuntime,
    tok: &NamespaceToken,
    proposal_id: Uuid,
    status: &str,
) {
    let now = chrono::Utc::now().timestamp_micros();
    let ns = tok.namespace().as_str().to_owned();
    let sql = rt.sql();
    let mut writer = sql.writer().await.expect("writer");
    writer
        .execute(SqlStatement {
            sql: "INSERT OR REPLACE INTO proposals_open \
              (proposal_id, namespace, proposer, title, status, created_at, updated_at, \
               approve_count, reject_count, review_count) \
              VALUES (?1, ?2, 'alice', 'Test', ?3, ?4, ?4, 1, 0, 1)"
                .to_string(),
            params: vec![
                SqlValue::Text(proposal_id.to_string()),
                SqlValue::Text(ns),
                SqlValue::Text(status.to_string()),
                SqlValue::Integer(now),
            ],
            label: Some("test.insert_projection_row".into()),
        })
        .await
        .expect("insert row");
}

async fn seed_proposal_created_event(
    rt: &KhiveRuntime,
    tok: &NamespaceToken,
    proposal_id: Uuid,
    changeset: ProposalChangeset,
) {
    let payload = ProposalCreatedPayload {
        proposal_id: Id128::from_u128(proposal_id.as_u128()),
        proposer: "alice".to_string(),
        title: "Test".to_string(),
        description: "desc".to_string(),
        changeset,
        reviewers: vec![],
        expiry: None,
        parent_id: None,
    };
    let payload_json = serde_json::to_value(&payload).expect("serialize");
    let mut event = khive_storage::event::Event::new(
        tok.namespace().as_str(),
        "propose",
        EventKind::ProposalCreated,
        khive_storage::SubstrateKind::Entity,
        "alice",
    );
    event.payload = payload_json;
    event.aggregate_kind = Some("proposal".to_string());
    event.aggregate_id = Some(proposal_id);
    rt.events(tok)
        .expect("event store")
        .append_event(event)
        .await
        .expect("append event");
}

#[tokio::test]
async fn changeset_adapter_builds_atomic_plans_for_supported_proposal_writes() {
    let (rt, tok) = setup();
    ensure_schema(&rt).await;
    let source = rt
        .create_entity_with_embedding_report(&tok, "concept", None, "Source", None, None, vec![])
        .await
        .map(|(record, _report)| record)
        .expect("create source");
    let target = rt
        .create_entity_with_embedding_report(&tok, "concept", None, "Target", None, None, vec![])
        .await
        .map(|(record, _report)| record)
        .expect("create target");
    let registry = build_registry(&rt);
    let worker = ProposalApplyWorker::new(rt);

    let cases = [
        (
            ProposalChangeset::AddEntity {
                entity: EntityDraft {
                    kind: "concept".to_string(),
                    name: "PlannedEntity".to_string(),
                    description: None,
                    properties: None,
                    tags: vec![],
                },
            },
            "add_entity",
        ),
        (
            ProposalChangeset::AddNote {
                note: NoteDraft {
                    kind: "observation".to_string(),
                    name: None,
                    content: "Planned note".to_string(),
                    properties: None,
                },
            },
            "add_note",
        ),
        (
            ProposalChangeset::UpdateEntity {
                id: Id128::from_u128(source.id.as_u128()),
                patch: khive_types::ProposalEntityPatch {
                    name: Some("UpdatedSource".to_string()),
                    description: None,
                    properties: None,
                    tags: None,
                    entity_type: None,
                },
            },
            "update",
        ),
        (
            ProposalChangeset::AddEdge {
                source: Id128::from_u128(source.id.as_u128()),
                target: Id128::from_u128(target.id.as_u128()),
                relation: khive_types::EdgeRelation::Extends,
                weight: Some(0.8),
                metadata: None,
            },
            "link",
        ),
        (
            ProposalChangeset::SupersedeEntity {
                old: Id128::from_u128(source.id.as_u128()),
                new: Id128::from_u128(target.id.as_u128()),
            },
            "link",
        ),
    ];

    for (changeset, expected) in cases {
        let prepared = worker
            .prepare_changeset(&tok, &changeset, &registry, &mut WriteBudget::new(None))
            .await
            .expect("prepare changeset");
        let super::worker::PreparedApply::Atomic { plans, .. } = prepared else {
            panic!("expected atomic prepared apply for {expected}");
        };
        assert_eq!(plans.len(), 1);
        let actual = match &plans[0] {
            khive_runtime::AtomicOpPlan::AddEntity(_) => "add_entity",
            khive_runtime::AtomicOpPlan::AddNote(_) => "add_note",
            khive_runtime::AtomicOpPlan::Update(_) => "update",
            khive_runtime::AtomicOpPlan::Link(_) => "link",
            other => panic!("unexpected plan for {expected}: {other:?}"),
        };
        assert_eq!(actual, expected);
    }
}

#[tokio::test]
async fn legacy_add_edge_matches_regular_link_plan_for_same_namespace_memories() {
    use super::worker::{PendingCreatedRecord, PreparedApply};
    use khive_runtime::{atomic_prepare::prepare_op, AtomicOpPlan};
    use khive_storage::Note;
    use khive_types::EdgeRelation;

    let (rt, _) = setup();
    let namespace = Namespace::parse("proposal-link-fixture").unwrap();
    let tok = rt.authorize(namespace).unwrap();
    let registry = build_registry(&rt);
    let source = Note::new(tok.namespace().as_str(), "memory", "Current note");
    let target = Note::new(tok.namespace().as_str(), "memory", "Previous note");
    let endpoints = (source.id, target.id);
    let notes = rt.notes(&tok).unwrap();
    notes.upsert_note(source).await.unwrap();
    notes.upsert_note(target).await.unwrap();

    let relation = EdgeRelation::Supersedes;
    let changeset = ProposalChangeset::AddEdge {
        source: Id128::from_u128(endpoints.0.as_u128()),
        target: Id128::from_u128(endpoints.1.as_u128()),
        relation,
        weight: Some(0.5),
        metadata: None,
    };
    let PreparedApply::Atomic {
        plans,
        created_records,
    } = ProposalApplyWorker::new(rt.clone())
        .prepare_changeset(&tok, &changeset, &registry, &mut WriteBudget::new(None))
        .await
        .expect("prepare legacy proposal link")
    else {
        panic!("expected atomic link preparation from legacy AddEdge");
    };
    let [AtomicOpPlan::Link(legacy)] = plans.as_slice() else {
        panic!("expected one link plan from legacy AddEdge");
    };
    let regular = prepare_op(
        &rt,
        &tok,
        "link",
        &serde_json::json!({
            "source_id": endpoints.0,
            "target_id": endpoints.1,
            "relation": relation.as_str(),
            "weight": 0.5,
            "metadata": null,
        }),
    )
    .await
    .expect("prepare regular link");
    let AtomicOpPlan::Link(regular) = regular else {
        panic!("expected a regular link plan");
    };

    assert_eq!((legacy.source_id(), legacy.target_id()), endpoints);
    assert_eq!((regular.source_id(), regular.target_id()), endpoints);
    assert_eq!(legacy.disposition(), regular.disposition());
    let [PendingCreatedRecord::Edge {
        source_id,
        target_id,
        relation: planned_relation,
    }] = created_records.as_slice()
    else {
        panic!("expected one created-edge receipt binding");
    };
    assert_eq!(
        (*source_id, *target_id, *planned_relation),
        (endpoints.0, endpoints.1, relation)
    );
}

#[tokio::test]
async fn legacy_add_edge_supersedes_onto_foreign_memory_refuses_as_link_does() {
    use khive_runtime::atomic_prepare::prepare_op;
    use khive_storage::Note;
    use khive_types::EdgeRelation;

    let (rt, _) = setup();
    let namespace = Namespace::parse("proposal-link-fixture").unwrap();
    let foreign = Namespace::parse("proposal-foreign-fixture").unwrap();
    let foreign_tok = rt.authorize(foreign.clone()).unwrap();
    let tok = rt
        .authorize_with_visibility(namespace, vec![foreign])
        .unwrap();
    let registry = build_registry(&rt);
    let source = Note::new(tok.namespace().as_str(), "memory", "Current note");
    let target = Note::new(foreign_tok.namespace().as_str(), "memory", "Foreign note");
    let endpoints = (source.id, target.id);
    rt.notes(&tok).unwrap().upsert_note(source).await.unwrap();
    rt.notes(&foreign_tok)
        .unwrap()
        .upsert_note(target)
        .await
        .unwrap();

    let relation = EdgeRelation::Supersedes;
    let changeset = ProposalChangeset::AddEdge {
        source: Id128::from_u128(endpoints.0.as_u128()),
        target: Id128::from_u128(endpoints.1.as_u128()),
        relation,
        weight: Some(0.5),
        metadata: None,
    };
    let legacy = match ProposalApplyWorker::new(rt.clone())
        .prepare_changeset(&tok, &changeset, &registry, &mut WriteBudget::new(None))
        .await
    {
        Err(error) => error,
        Ok(_) => panic!("legacy_add_edge_supersedes_foreign_target_prepared"),
    };
    let regular = match prepare_op(
        &rt,
        &tok,
        "link",
        &serde_json::json!({
            "source_id": endpoints.0,
            "target_id": endpoints.1,
            "relation": relation.as_str(),
            "weight": 0.5,
            "metadata": null,
        }),
    )
    .await
    {
        Err(error) => error,
        Ok(_) => panic!("link_supersedes_foreign_target_prepared"),
    };

    let khive_runtime::RuntimeError::InvalidInput(message) = &legacy else {
        panic!("legacy AddEdge must refuse as InvalidInput: {legacy:?}");
    };
    assert_eq!(
        message,
        "link: the memory row a supersedes edge names is in namespace proposal-foreign-fixture; \
         a supersede may name only a memory row in the write namespace proposal-link-fixture, \
         in the shared namespace local, or in a namespace the caller owns, as \
         memory.apply_batch requires"
    );
    assert_eq!(legacy.to_string(), regular.to_string());
}

/// #3293: proposal apply must not bypass the generic KG registry-row boundary.
/// Each case was accepted for preparation before the proposal-specific guard.
#[tokio::test]
async fn proposal_apply_refuses_registry_tags_for_create_update_and_merge() {
    let (rt, tok) = setup();
    let protected = rt
        .create_entity_with_embedding_report(
            &tok,
            "project",
            None,
            "Protected tool row",
            None,
            None,
            vec!["ToOl-ReGiStRy".to_string()],
        )
        .await
        .map(|(record, _report)| record)
        .expect("trusted fixture creates registry row");
    let ordinary = rt
        .create_entity_with_embedding_report(
            &tok,
            "project",
            None,
            "Ordinary row",
            None,
            None,
            vec![],
        )
        .await
        .map(|(record, _report)| record)
        .expect("create ordinary row");
    let registry = build_registry(&rt);
    let worker = ProposalApplyWorker::new(rt);

    let cases = [
        (
            "add tagged entity",
            ProposalChangeset::AddEntity {
                entity: EntityDraft {
                    kind: "project".to_string(),
                    name: "Forged registry row".to_string(),
                    description: None,
                    properties: None,
                    tags: vec!["TOOL-REGISTRY".to_string()],
                },
            },
        ),
        (
            "update protected entity",
            ProposalChangeset::UpdateEntity {
                id: Id128::from_u128(protected.id.as_u128()),
                patch: khive_types::ProposalEntityPatch {
                    name: None,
                    description: None,
                    properties: Some(serde_json::json!({"source": "exec:/tmp/other"})),
                    tags: None,
                    entity_type: None,
                },
            },
        ),
        (
            "add protected tag through update",
            ProposalChangeset::UpdateEntity {
                id: Id128::from_u128(ordinary.id.as_u128()),
                patch: khive_types::ProposalEntityPatch {
                    name: None,
                    description: None,
                    properties: None,
                    tags: Some(vec!["tool-registry".to_string()]),
                    entity_type: None,
                },
            },
        ),
        (
            "merge into protected entity",
            ProposalChangeset::MergeEntities {
                into: Id128::from_u128(protected.id.as_u128()),
                from: Id128::from_u128(ordinary.id.as_u128()),
            },
        ),
        (
            "merge protected entity into ordinary",
            ProposalChangeset::MergeEntities {
                into: Id128::from_u128(ordinary.id.as_u128()),
                from: Id128::from_u128(protected.id.as_u128()),
            },
        ),
    ];

    for (label, changeset) in cases {
        let error = worker
            .prepare_changeset(&tok, &changeset, &registry, &mut WriteBudget::new(None))
            .await
            .err()
            .expect(label);
        assert!(
            error.to_string().contains("tool-registry"),
            "{label} should refuse the protected tag: {error}"
        );
    }
}

#[tokio::test]
async fn apply_worker_atomic_update_preserves_explicit_description_clear() {
    let (rt, tok) = setup();
    ensure_schema(&rt).await;
    let entity = rt
        .create_entity_with_embedding_report(
            &tok,
            "concept",
            None,
            "ClearDescription",
            Some("remove me"),
            None,
            vec![],
        )
        .await
        .map(|(record, _report)| record)
        .expect("create entity");
    let proposal_id = Uuid::new_v4();
    let changeset = ProposalChangeset::UpdateEntity {
        id: Id128::from_u128(entity.id.as_u128()),
        patch: khive_types::ProposalEntityPatch {
            name: None,
            description: Some(None),
            properties: None,
            tags: None,
            entity_type: None,
        },
    };
    seed_proposal_created_event(&rt, &tok, proposal_id, changeset).await;
    insert_projection_row(&rt, &tok, proposal_id, "approved").await;

    let registry = build_registry(&rt);
    ProposalApplyWorker::new(rt.clone())
        .maybe_apply(&tok, proposal_id, &registry, None)
        .await
        .expect("apply proposal");

    let updated = rt
        .get_entity(&tok, entity.id)
        .await
        .expect("get updated entity");
    assert_eq!(updated.description, None);
}

#[tokio::test]
async fn apply_worker_returns_atomic_update_truncation_report() {
    let (rt, tok) = setup();
    rt.register_embedder(TruncationProvider);
    ensure_schema(&rt).await;
    let entity = rt
        .create_entity_with_embedding_report(
            &tok,
            "concept",
            None,
            "ProposalTruncation",
            None,
            None,
            vec![],
        )
        .await
        .map(|(record, _report)| record)
        .expect("create entity");
    let proposal_id = Uuid::new_v4();
    let changeset = ProposalChangeset::UpdateEntity {
        id: Id128::from_u128(entity.id.as_u128()),
        patch: khive_types::ProposalEntityPatch {
            name: None,
            description: Some(Some("x".repeat(MAX_TEXT_BYTES + 1))),
            properties: None,
            tags: None,
            entity_type: None,
        },
    };
    seed_proposal_created_event(&rt, &tok, proposal_id, changeset).await;
    insert_projection_row(&rt, &tok, proposal_id, "approved").await;

    let registry = build_registry(&rt);
    let report = ProposalApplyWorker::new(rt)
        .maybe_apply_with_report(&tok, proposal_id, &registry, None)
        .await
        .expect("apply proposal");

    assert_eq!(report.truncated, 1);
    assert!(report.discarded_bytes > 0);
}

#[tokio::test]
async fn committed_post_commit_failure_stays_applying_and_is_not_replayed() {
    let (rt, tok) = setup();
    ensure_schema(&rt).await;
    let entity = rt
        .create_entity_with_embedding_report(
            &tok,
            "concept",
            None,
            "CommittedBeforeReindexFailure",
            None,
            None,
            vec![],
        )
        .await
        .map(|(record, _report)| record)
        .expect("create entity");
    let proposal_id = Uuid::new_v4();
    seed_proposal_created_event(
        &rt,
        &tok,
        proposal_id,
        ProposalChangeset::UpdateEntity {
            id: Id128::from_u128(entity.id.as_u128()),
            patch: khive_types::ProposalEntityPatch {
                name: Some("CommittedAfterReindexFailure".to_string()),
                description: None,
                properties: None,
                tags: None,
                entity_type: None,
            },
        },
    )
    .await;
    insert_projection_row(&rt, &tok, proposal_id, "approved").await;

    // The base entity plan never touches FTS. An incompatible ordinary table
    // occupies the name so the store's IF NOT EXISTS setup cannot repair it;
    // the real deferred reindex fails only after run_atomic_unit reports
    // Committed.
    replace_fts_entities_with_incompatible_table(&rt).await;

    let registry = build_registry(&rt);
    let worker = ProposalApplyWorker::new(rt.clone());
    worker
        .maybe_apply(&tok, proposal_id, &registry, None)
        .await
        .expect("committed degradation is reconciled, not returned as retryable failure");

    let committed = rt
        .get_entity(&tok, entity.id)
        .await
        .expect("committed entity row");
    assert_eq!(committed.name, "CommittedAfterReindexFailure");
    let committed_updated_at = committed.updated_at;

    let projection = ProposalsProjectionWorker::new(rt.clone());
    let row = projection
        .get_proposal_row(&tok, proposal_id)
        .await
        .expect("get proposal row")
        .expect("proposal row");
    assert_eq!(
        row.status, "applying",
        "durable mutation requiring reconciliation must never return to approved"
    );

    let event_store = rt.events(&tok).expect("event store");
    let applied_events = event_store
        .query_events(
            EventFilter {
                kinds: vec![EventKind::ProposalApplied],
                payload_proposal_id: Some(proposal_id),
                ..Default::default()
            },
            PageRequest {
                offset: 0,
                limit: 10,
            },
        )
        .await
        .expect("query applied events");
    assert!(
        applied_events.items.is_empty(),
        "post-commit degradation must publish neither Failed nor premature Success"
    );

    worker
        .maybe_apply(&tok, proposal_id, &registry, None)
        .await
        .expect("repeated worker pass must skip applying proposal");
    let after_repeat = rt
        .get_entity(&tok, entity.id)
        .await
        .expect("entity after repeated worker pass");
    assert_eq!(after_repeat.name, "CommittedAfterReindexFailure");
    assert_eq!(
        after_repeat.updated_at, committed_updated_at,
        "an applying proposal must not replay its durable changeset"
    );
    let applied_events = event_store
        .query_events(
            EventFilter {
                kinds: vec![EventKind::ProposalApplied],
                payload_proposal_id: Some(proposal_id),
                ..Default::default()
            },
            PageRequest {
                offset: 0,
                limit: 10,
            },
        )
        .await
        .expect("query applied events after repeat");
    assert!(applied_events.items.is_empty());
}

#[tokio::test]
async fn committed_created_record_resolution_failure_is_not_reverted_or_replayed() {
    let (rt, tok) = setup();
    ensure_schema(&rt).await;
    let source = rt
        .create_entity_with_embedding_report(
            &tok,
            "concept",
            None,
            "ResolutionFaultSource",
            None,
            None,
            vec![],
        )
        .await
        .map(|(record, _report)| record)
        .expect("create source");
    let target = rt
        .create_entity_with_embedding_report(
            &tok,
            "concept",
            None,
            "ResolutionFaultTarget",
            None,
            None,
            vec![],
        )
        .await
        .map(|(record, _report)| record)
        .expect("create target");
    let proposal_id = Uuid::new_v4();
    seed_proposal_created_event(
        &rt,
        &tok,
        proposal_id,
        ProposalChangeset::AddEdge {
            source: Id128::from_u128(source.id.as_u128()),
            target: Id128::from_u128(target.id.as_u128()),
            relation: khive_types::EdgeRelation::Extends,
            weight: Some(1.0),
            metadata: None,
        },
    )
    .await;
    insert_projection_row(&rt, &tok, proposal_id, "approved").await;

    // The trigger runs inside the real atomic commit and rewrites only the
    // just-inserted natural key. The edge remains durably present, while the
    // post-commit lookup by the requested key deterministically returns none.
    install_committed_edge_resolution_fault(&rt).await;

    let registry = build_registry(&rt);
    let worker = ProposalApplyWorker::new(rt.clone());
    worker
        .maybe_apply(&tok, proposal_id, &registry, None)
        .await
        .expect("created-record reconciliation failure is non-retryable");

    let edges = rt
        .list_edges(
            &tok,
            EdgeListFilter {
                source_id: Some(source.id),
                ..Default::default()
            },
            10,
            0,
        )
        .await
        .expect("list committed edge");
    assert_eq!(edges.len(), 1, "the base edge insert must be durable");
    assert_eq!(edges[0].relation.as_str(), "variant_of");
    let committed_updated_at = edges[0].updated_at;

    let projection = ProposalsProjectionWorker::new(rt.clone());
    let row = projection
        .get_proposal_row(&tok, proposal_id)
        .await
        .expect("get proposal row")
        .expect("proposal row");
    assert_eq!(row.status, "applying");

    let event_store = rt.events(&tok).expect("event store");
    let applied_events = event_store
        .query_events(
            EventFilter {
                kinds: vec![EventKind::ProposalApplied],
                payload_proposal_id: Some(proposal_id),
                ..Default::default()
            },
            PageRequest {
                offset: 0,
                limit: 10,
            },
        )
        .await
        .expect("query applied events");
    assert!(
        applied_events.items.is_empty(),
        "resolution degradation must emit neither Failed nor Success"
    );

    worker
        .maybe_apply(&tok, proposal_id, &registry, None)
        .await
        .expect("repeated worker pass must skip applying proposal");
    let edges_after_repeat = rt
        .list_edges(
            &tok,
            EdgeListFilter {
                source_id: Some(source.id),
                ..Default::default()
            },
            10,
            0,
        )
        .await
        .expect("list edge after repeated worker pass");
    assert_eq!(edges_after_repeat.len(), 1);
    assert_eq!(edges_after_repeat[0].updated_at, committed_updated_at);
    let row = projection
        .get_proposal_row(&tok, proposal_id)
        .await
        .expect("get proposal row after repeat")
        .expect("proposal row after repeat");
    assert_eq!(
        row.status, "applying",
        "a replay attempt would fail/revert this injected write"
    );
    let applied_events = event_store
        .query_events(
            EventFilter {
                kinds: vec![EventKind::ProposalApplied],
                payload_proposal_id: Some(proposal_id),
                ..Default::default()
            },
            PageRequest {
                offset: 0,
                limit: 10,
            },
        )
        .await
        .expect("query applied events after repeat");
    assert!(
        applied_events.items.is_empty(),
        "repeat must emit neither the success nor failure a replay would produce"
    );
}

#[tokio::test]
async fn apply_worker_atomic_note_plan_commits_note_and_fts_document() {
    let (rt, tok) = setup();
    ensure_schema(&rt).await;
    let proposal_id = Uuid::new_v4();
    let changeset = ProposalChangeset::AddNote {
        note: NoteDraft {
            kind: "observation".to_string(),
            name: Some("AtomicProposalNote".to_string()),
            content: "Committed through the proposal plan".to_string(),
            properties: None,
        },
    };
    seed_proposal_created_event(&rt, &tok, proposal_id, changeset).await;
    insert_projection_row(&rt, &tok, proposal_id, "approved").await;

    let registry = build_registry(&rt);
    ProposalApplyWorker::new(rt.clone())
        .maybe_apply(&tok, proposal_id, &registry, None)
        .await
        .expect("apply proposal");

    let notes = rt
        .notes(&tok)
        .expect("notes store")
        .query_notes(
            tok.namespace().as_str(),
            None,
            PageRequest {
                offset: 0,
                limit: 100,
            },
        )
        .await
        .expect("query notes");
    let note = notes
        .items
        .iter()
        .find(|note| note.name.as_deref() == Some("AtomicProposalNote"))
        .expect("created note");
    let document = rt
        .text_for_notes(&tok)
        .expect("note text store")
        .get_document(tok.namespace().as_str(), note.id)
        .await
        .expect("get FTS document");
    assert!(document.is_some());
}

#[tokio::test]
async fn apply_worker_applies_add_edge_changeset() {
    let (rt, tok) = setup();
    ensure_schema(&rt).await;

    // Create two entities to link.
    let e1 = rt
        .create_entity_with_embedding_report(&tok, "concept", None, "EntityA", None, None, vec![])
        .await
        .map(|(record, _report)| record)
        .expect("create e1");
    let e2 = rt
        .create_entity_with_embedding_report(&tok, "concept", None, "EntityB", None, None, vec![])
        .await
        .map(|(record, _report)| record)
        .expect("create e2");

    let proposal_id = Uuid::new_v4();
    let changeset = ProposalChangeset::AddEdge {
        source: Id128::from_u128(e1.id.as_u128()),
        target: Id128::from_u128(e2.id.as_u128()),
        relation: khive_types::EdgeRelation::Extends,
        weight: Some(1.0),
        metadata: None,
    };

    // Seed the ProposalCreated event in the event store.
    seed_proposal_created_event(&rt, &tok, proposal_id, changeset).await;

    // Seed the projection row in 'approved' state (1 approve, 0 rejects).
    insert_projection_row(&rt, &tok, proposal_id, "approved").await;

    let registry = build_registry(&rt);
    let worker = ProposalApplyWorker::new(rt.clone());
    worker
        .maybe_apply(&tok, proposal_id, &registry, None)
        .await
        .expect("maybe_apply must succeed");

    // Verify: edge exists in graph store (source = e1).
    let edges = rt
        .list_edges(
            &tok,
            khive_runtime::EdgeListFilter {
                source_id: Some(e1.id),
                ..Default::default()
            },
            100,
            0,
        )
        .await
        .expect("list_edges");
    assert!(
        !edges.is_empty(),
        "apply_worker must have created an edge between EntityA and EntityB"
    );

    // Verify: ProposalApplied event was emitted.
    let event_store = rt.events(&tok).expect("event store");
    let applied_events = event_store
        .query_events(
            EventFilter {
                kinds: vec![EventKind::ProposalApplied],
                payload_proposal_id: Some(proposal_id),
                ..Default::default()
            },
            PageRequest {
                offset: 0,
                limit: 10,
            },
        )
        .await
        .expect("query events");
    assert_eq!(
        applied_events.items.len(),
        1,
        "exactly one ProposalApplied event must be emitted"
    );

    // Verify: projection status updated to 'applied'.
    let projection = ProposalsProjectionWorker::new(rt.clone());
    let row = projection
        .get_proposal_row(&tok, proposal_id)
        .await
        .expect("get row")
        .expect("row must exist");
    assert_eq!(row.status, "applied");
}

// ── retire_edge and supersede_edge ───────────────────────────────────────────

fn id128(id: Uuid) -> Id128 {
    Id128::from_u128(id.as_u128())
}

async fn concept(rt: &KhiveRuntime, tok: &NamespaceToken, name: &str) -> Uuid {
    rt.create_entity_with_embedding_report(tok, "concept", None, name, None, None, vec![])
        .await
        .map(|(record, _report)| record.id)
        .expect("create entity")
}

async fn live_edges(
    rt: &KhiveRuntime,
    tok: &NamespaceToken,
    source: Uuid,
    target: Uuid,
) -> Vec<khive_storage::types::Edge> {
    rt.list_edges(
        tok,
        EdgeListFilter {
            source_id: Some(source),
            target_id: Some(target),
            ..Default::default()
        },
        100,
        0,
    )
    .await
    .expect("list edges")
}

async fn link(registry: &VerbRegistry, source: Uuid, target: Uuid, relation: &str) {
    registry
        .dispatch(
            "link",
            serde_json::json!({"source_id": source, "target_id": target, "relation": relation}),
        )
        .await
        .expect("link");
}

/// Seed an approved proposal, run the apply worker once, and return every
/// `ProposalApplied` result recorded for it.
async fn approve_and_apply(
    rt: &KhiveRuntime,
    tok: &NamespaceToken,
    registry: &VerbRegistry,
    changeset: ProposalChangeset,
) -> Vec<khive_types::ApplyResult> {
    let proposal_id = Uuid::new_v4();
    seed_proposal_created_event(rt, tok, proposal_id, changeset).await;
    insert_projection_row(rt, tok, proposal_id, "approved").await;
    ProposalApplyWorker::new(rt.clone())
        .maybe_apply(tok, proposal_id, registry, None)
        .await
        .expect("maybe_apply");
    rt.events(tok)
        .expect("event store")
        .query_events(
            EventFilter {
                kinds: vec![EventKind::ProposalApplied],
                payload_proposal_id: Some(proposal_id),
                ..Default::default()
            },
            PageRequest {
                offset: 0,
                limit: 10,
            },
        )
        .await
        .expect("query events")
        .items
        .into_iter()
        .map(|event| {
            serde_json::from_value::<khive_types::ProposalAppliedPayload>(event.payload)
                .expect("applied payload")
                .result
        })
        .collect()
}

#[tokio::test]
async fn retire_edge_soft_deletes_the_live_edge_and_restore_brings_it_back() {
    let (rt, tok) = setup();
    ensure_schema(&rt).await;
    let registry = build_registry(&rt);
    let a = concept(&rt, &tok, "RetireSource").await;
    let b = concept(&rt, &tok, "RetireTarget").await;
    link(&registry, a, b, "extends").await;
    let edge = live_edges(&rt, &tok, a, b)
        .await
        .pop()
        .expect("edge exists");

    let results = approve_and_apply(
        &rt,
        &tok,
        &registry,
        ProposalChangeset::RetireEdge {
            source: id128(a),
            target: id128(b),
            relation: khive_types::EdgeRelation::Extends,
        },
    )
    .await;
    assert!(
        matches!(results.as_slice(), [khive_types::ApplyResult::Success { created_records }] if created_records.is_empty()),
        "{results:?}"
    );
    assert!(
        live_edges(&rt, &tok, a, b).await.is_empty(),
        "edge must no longer be live"
    );
    let tombstone = rt
        .get_edge_including_deleted(&tok, edge.id.0)
        .await
        .unwrap()
        .expect("a soft delete keeps the row");
    assert!(tombstone.deleted_at.is_some());

    let (restored, changed) = rt
        .restore_edge(&tok, edge.id.0)
        .await
        .unwrap()
        .expect("restore the retired edge");
    assert!(changed);
    assert!(restored.deleted_at.is_none());
    assert_eq!(live_edges(&rt, &tok, a, b).await.len(), 1);
}

#[tokio::test]
async fn retire_edge_matches_a_symmetric_edge_named_in_either_order() {
    let (rt, tok) = setup();
    ensure_schema(&rt).await;
    let registry = build_registry(&rt);
    let a = concept(&rt, &tok, "PeerOne").await;
    let b = concept(&rt, &tok, "PeerTwo").await;
    link(&registry, a, b, "competes_with").await;
    assert_eq!(
        live_edges(&rt, &tok, a, b).await.len() + live_edges(&rt, &tok, b, a).await.len(),
        1
    );

    let results = approve_and_apply(
        &rt,
        &tok,
        &registry,
        ProposalChangeset::RetireEdge {
            source: id128(b),
            target: id128(a),
            relation: khive_types::EdgeRelation::CompetesWith,
        },
    )
    .await;
    assert!(
        matches!(
            results.as_slice(),
            [khive_types::ApplyResult::Success { .. }]
        ),
        "{results:?}"
    );
    assert!(live_edges(&rt, &tok, a, b).await.is_empty());
    assert!(live_edges(&rt, &tok, b, a).await.is_empty());
}

#[tokio::test]
async fn retire_edge_without_a_live_edge_fails_and_writes_nothing() {
    let (rt, tok) = setup();
    ensure_schema(&rt).await;
    let registry = build_registry(&rt);
    let a = concept(&rt, &tok, "KeepSource").await;
    let b = concept(&rt, &tok, "KeepTarget").await;
    link(&registry, a, b, "extends").await;

    let results = approve_and_apply(
        &rt,
        &tok,
        &registry,
        ProposalChangeset::RetireEdge {
            source: id128(a),
            target: id128(b),
            relation: khive_types::EdgeRelation::DependsOn,
        },
    )
    .await;
    assert!(
        matches!(
            results.as_slice(),
            [khive_types::ApplyResult::Failed { .. }]
        ),
        "{results:?}"
    );
    assert_eq!(
        live_edges(&rt, &tok, a, b).await.len(),
        1,
        "the extends edge is untouched"
    );
}

#[tokio::test]
async fn supersede_edge_retires_the_old_edge_and_adds_the_new_one() {
    let (rt, tok) = setup();
    ensure_schema(&rt).await;
    let registry = build_registry(&rt);
    let a = concept(&rt, &tok, "SupersedeSource").await;
    let b = concept(&rt, &tok, "OldTarget").await;
    let c = concept(&rt, &tok, "NewTarget").await;
    link(&registry, a, b, "extends").await;

    let results = approve_and_apply(
        &rt,
        &tok,
        &registry,
        ProposalChangeset::SupersedeEdge {
            old: khive_types::ProposalEdgeKey {
                source: id128(a),
                target: id128(b),
                relation: khive_types::EdgeRelation::Extends,
            },
            new: khive_types::ProposalEdgeDraft {
                source: id128(a),
                target: id128(c),
                relation: khive_types::EdgeRelation::Extends,
                weight: Some(0.5),
                metadata: None,
            },
        },
    )
    .await;
    assert!(
        live_edges(&rt, &tok, a, b).await.is_empty(),
        "old edge retired"
    );
    let new_edges = live_edges(&rt, &tok, a, c).await;
    assert_eq!(new_edges.len(), 1, "new edge added");
    assert_eq!(new_edges[0].weight, 0.5);
    let [khive_types::ApplyResult::Success { created_records }] = results.as_slice() else {
        panic!("expected one successful apply, got {results:?}");
    };
    assert_eq!(created_records, &vec![id128(new_edges[0].id.0)]);
}

#[tokio::test]
async fn supersede_edge_whose_new_edge_cannot_be_added_keeps_the_old_edge() {
    let (rt, tok) = setup();
    ensure_schema(&rt).await;
    let registry = build_registry(&rt);
    let a = concept(&rt, &tok, "StaySource").await;
    let b = concept(&rt, &tok, "StayTarget").await;
    link(&registry, a, b, "extends").await;

    let missing = Uuid::new_v4();
    let results = approve_and_apply(
        &rt,
        &tok,
        &registry,
        ProposalChangeset::SupersedeEdge {
            old: khive_types::ProposalEdgeKey {
                source: id128(a),
                target: id128(b),
                relation: khive_types::EdgeRelation::Extends,
            },
            new: khive_types::ProposalEdgeDraft {
                source: id128(a),
                target: id128(missing),
                relation: khive_types::EdgeRelation::Extends,
                weight: None,
                metadata: None,
            },
        },
    )
    .await;
    assert!(
        matches!(
            results.as_slice(),
            [khive_types::ApplyResult::Failed { .. }]
        ),
        "{results:?}"
    );
    assert_eq!(
        live_edges(&rt, &tok, a, b).await.len(),
        1,
        "neither half lands when the new edge is refused"
    );
}

#[tokio::test]
async fn apply_worker_skips_non_approved_proposals() {
    let (rt, tok) = setup();
    ensure_schema(&rt).await;

    let proposal_id = Uuid::new_v4();
    // Projection row is 'open' — should not apply.
    insert_projection_row(&rt, &tok, proposal_id, "open").await;

    let registry = build_registry(&rt);
    let worker = ProposalApplyWorker::new(rt.clone());
    worker
        .maybe_apply(&tok, proposal_id, &registry, None)
        .await
        .expect("maybe_apply must succeed without error");

    // Verify no ProposalApplied event was emitted.
    let event_store = rt.events(&tok).expect("event store");
    let applied = event_store
        .query_events(
            EventFilter {
                kinds: vec![EventKind::ProposalApplied],
                payload_proposal_id: Some(proposal_id),
                ..Default::default()
            },
            PageRequest {
                offset: 0,
                limit: 10,
            },
        )
        .await
        .expect("query");
    assert_eq!(
        applied.items.len(),
        0,
        "no ProposalApplied event should be emitted for a non-approved proposal"
    );
}

/// C2 regression: apply worker must reject invalid entity kinds the same way `create` does.
#[tokio::test]
async fn apply_worker_rejects_invalid_entity_kind() {
    let (rt, tok) = setup();
    ensure_schema(&rt).await;

    let proposal_id = Uuid::new_v4();
    // Changeset references an invalid entity kind (not in the closed taxonomy).
    let changeset = ProposalChangeset::AddEntity {
        entity: EntityDraft {
            kind: "invalidkind".to_string(),
            name: "BadEntity".to_string(),
            description: Some("should fail".to_string()),
            properties: None,
            tags: vec![],
        },
    };

    seed_proposal_created_event(&rt, &tok, proposal_id, changeset).await;
    insert_projection_row(&rt, &tok, proposal_id, "approved").await;

    let registry = build_registry(&rt);
    let worker = ProposalApplyWorker::new(rt.clone());
    worker
        .maybe_apply(&tok, proposal_id, &registry, None)
        .await
        .expect("maybe_apply itself must succeed (errors emitted as ProposalApplied{Failed})");

    // The apply must have emitted a ProposalApplied{Failed} event, not success.
    let event_store = rt.events(&tok).expect("event store");
    let applied_events = event_store
        .query_events(
            EventFilter {
                kinds: vec![EventKind::ProposalApplied],
                payload_proposal_id: Some(proposal_id),
                ..Default::default()
            },
            PageRequest {
                offset: 0,
                limit: 10,
            },
        )
        .await
        .expect("query events");

    assert_eq!(
        applied_events.items.len(),
        1,
        "ProposalApplied event must be emitted"
    );

    // Verify no entity with that name was created.
    let entities = rt
        .list_entities(&tok, None, None, 100, 0)
        .await
        .expect("list_entities");
    assert!(
        !entities.iter().any(|e| e.name == "BadEntity"),
        "entity with invalid kind must not be created in the KG"
    );
}

/// H2 regression: apply worker must not mutate the KG when proposal withdrawn before worker runs.
#[tokio::test]
async fn apply_worker_skips_kg_mutation_when_withdrawn_after_approve() {
    let (rt, tok) = setup();
    ensure_schema(&rt).await;

    let proposal_id = Uuid::new_v4();
    let changeset = ProposalChangeset::AddEntity {
        entity: EntityDraft {
            kind: "concept".to_string(),
            name: "ShouldNotExist".to_string(),
            description: Some("withdrawn before apply".to_string()),
            properties: None,
            tags: vec![],
        },
    };

    seed_proposal_created_event(&rt, &tok, proposal_id, changeset).await;

    // Start in 'withdrawn' status — simulates: approve → withdraw both landed
    // before the apply worker runs.
    insert_projection_row(&rt, &tok, proposal_id, "withdrawn").await;

    let registry = build_registry(&rt);
    let worker = ProposalApplyWorker::new(rt.clone());
    worker
        .maybe_apply(&tok, proposal_id, &registry, None)
        .await
        .expect("maybe_apply must succeed without error");

    // Assert: no ProposalApplied event was emitted (worker bailed out early).
    let event_store = rt.events(&tok).expect("event store");
    let applied_events = event_store
        .query_events(
            EventFilter {
                kinds: vec![EventKind::ProposalApplied],
                payload_proposal_id: Some(proposal_id),
                ..Default::default()
            },
            PageRequest {
                offset: 0,
                limit: 10,
            },
        )
        .await
        .expect("query applied events");
    assert_eq!(
        applied_events.items.len(),
        0,
        "H2: no ProposalApplied event must be emitted when proposal is withdrawn"
    );

    // Assert: no entity was created in the KG.
    let entities = rt
        .list_entities(&tok, None, None, 100, 0)
        .await
        .expect("list_entities");
    assert!(
        !entities.iter().any(|e| e.name == "ShouldNotExist"),
        "H2: KG must not be mutated when proposal was withdrawn before apply"
    );
}

/// C3 regression: apply worker must reject invalid note kinds the same way `create` does.
#[tokio::test]
async fn apply_worker_rejects_invalid_note_kind() {
    let (rt, tok) = setup();
    ensure_schema(&rt).await;

    let proposal_id = Uuid::new_v4();
    let changeset = ProposalChangeset::AddNote {
        note: NoteDraft {
            kind: "invalidnotekind".to_string(),
            name: Some("BadNote".to_string()),
            content: "should fail".to_string(),
            properties: None,
        },
    };

    seed_proposal_created_event(&rt, &tok, proposal_id, changeset).await;
    insert_projection_row(&rt, &tok, proposal_id, "approved").await;

    let registry = build_registry(&rt);
    let worker = ProposalApplyWorker::new(rt.clone());
    worker
        .maybe_apply(&tok, proposal_id, &registry, None)
        .await
        .expect("maybe_apply itself must succeed (errors emitted as ProposalApplied{Failed})");

    // The apply must have emitted a ProposalApplied{Failed} event, not success.
    let event_store = rt.events(&tok).expect("event store");
    let applied_events = event_store
        .query_events(
            EventFilter {
                kinds: vec![EventKind::ProposalApplied],
                payload_proposal_id: Some(proposal_id),
                ..Default::default()
            },
            PageRequest {
                offset: 0,
                limit: 10,
            },
        )
        .await
        .expect("query events");

    assert_eq!(
        applied_events.items.len(),
        1,
        "C3: ProposalApplied event must be emitted"
    );

    // Verify no note with that name was created.
    let notes = rt
        .notes(&tok)
        .expect("notes store")
        .query_notes(
            tok.namespace().as_str(),
            None,
            PageRequest {
                offset: 0,
                limit: 100,
            },
        )
        .await
        .expect("query_notes");
    assert!(
        !notes
            .items
            .iter()
            .any(|n| n.name.as_deref() == Some("BadNote")),
        "C3: note with invalid kind must not be created in the KG"
    );
}

/// #423 regression: a legacy queued multi-step Compound (AddEntity then an
/// AddEdge with a phantom target) must not leak the entity write — the whole
/// compound is rejected before any step is applied.
#[tokio::test]
async fn apply_worker_rejects_legacy_multi_step_compound_without_partial_entity_write() {
    let (rt, tok) = setup();
    ensure_schema(&rt).await;

    let proposal_id = Uuid::new_v4();
    let changeset = ProposalChangeset::Compound {
        steps: vec![
            ProposalChangeset::AddEntity {
                entity: make_entity_draft("AtomicLeak"),
            },
            ProposalChangeset::AddEdge {
                source: Id128::from_u128(Uuid::new_v4().as_u128()),
                target: Id128::from_u128(Uuid::new_v4().as_u128()),
                relation: khive_types::EdgeRelation::Extends,
                weight: Some(1.0),
                metadata: None,
            },
        ],
    };

    seed_proposal_created_event(&rt, &tok, proposal_id, changeset).await;
    insert_projection_row(&rt, &tok, proposal_id, "approved").await;

    let registry = build_registry(&rt);
    let worker = ProposalApplyWorker::new(rt.clone());
    worker
        .maybe_apply(&tok, proposal_id, &registry, None)
        .await
        .expect("maybe_apply must succeed (rejection emitted as ProposalApplied{Failed})");

    // No entity leaked from the first (successful-looking) step.
    let entities = rt
        .list_entities(&tok, None, None, 100, 0)
        .await
        .expect("list_entities");
    assert!(
        !entities.iter().any(|e| e.name == "AtomicLeak"),
        "#423: multi-step Compound must not leak the AddEntity write"
    );

    // Exactly one ProposalApplied{Failed} event, applied_step_count == 0.
    let event_store = rt.events(&tok).expect("event store");
    let applied_events = event_store
        .query_events(
            EventFilter {
                kinds: vec![EventKind::ProposalApplied],
                payload_proposal_id: Some(proposal_id),
                ..Default::default()
            },
            PageRequest {
                offset: 0,
                limit: 10,
            },
        )
        .await
        .expect("query events");
    assert_eq!(
        applied_events.items.len(),
        1,
        "#423: exactly one ProposalApplied event must be emitted"
    );
    let payload_str = applied_events.items[0].payload.to_string();
    assert!(
        payload_str.contains("multi-step Compound"),
        "#423: failure payload must mention multi-step Compound; got: {payload_str}"
    );
    assert!(
        payload_str.contains("supplied 2 steps, supported maximum 1"),
        "{payload_str}"
    );
    assert!(
        payload_str.contains("\"applied_step_count\":0"),
        "#423: failure payload must report zero applied steps; got: {payload_str}"
    );
}

/// #423 regression: `propose` itself must reject multi-step Compound changesets
/// up front, before a proposal is even created.
#[tokio::test]
async fn propose_rejects_multi_step_compound_until_atomic_apply() {
    let (rt, _tok) = setup();
    ensure_schema(&rt).await;

    let registry = build_registry(&rt);
    let params = serde_json::json!({
        "title": "Multi-step compound",
        "description": "should be rejected",
        "changeset": {
            "kind": "compound",
            "steps": [
                {"kind": "add_entity", "entity": {"kind": "concept", "name": "A"}},
                {"kind": "add_entity", "entity": {"kind": "concept", "name": "B"}}
            ]
        }
    });
    let err = registry
        .dispatch("propose", params)
        .await
        .expect_err("multi-step Compound propose must fail");
    match err {
        RuntimeError::InvalidInput(msg) => {
            assert_eq!(
                msg, "multi-step Compound proposals are not supported until atomic proposal apply is available \
                      (supplied 2 steps, supported maximum 1)"
            );
        }
        other => panic!("unexpected error variant: {other}"),
    }
}

/// #424 regression: `AddEntity` proposals must accept pack-local entity kinds
/// (e.g. `resource`) even though `khive_types::EntityKind` does not know them.
#[tokio::test]
async fn apply_add_entity_accepts_pack_local_resource_kind() {
    let (rt, tok) = setup();
    ensure_schema(&rt).await;

    let proposal_id = Uuid::new_v4();
    let changeset = ProposalChangeset::AddEntity {
        entity: EntityDraft {
            kind: "resource".to_string(),
            name: "ProposedResource".to_string(),
            description: None,
            properties: None,
            tags: vec![],
        },
    };

    seed_proposal_created_event(&rt, &tok, proposal_id, changeset).await;
    insert_projection_row(&rt, &tok, proposal_id, "approved").await;

    let registry = build_registry(&rt);
    let worker = ProposalApplyWorker::new(rt.clone());
    worker
        .maybe_apply(&tok, proposal_id, &registry, None)
        .await
        .expect("maybe_apply must succeed");

    let entities = rt
        .list_entities(&tok, None, None, 100, 0)
        .await
        .expect("list_entities");
    let created = entities
        .iter()
        .find(|e| e.name == "ProposedResource")
        .expect("#424: ProposedResource must be created");
    assert_eq!(
        created.kind, "resource",
        "#424: kind must resolve to resource"
    );
}

/// #424 regression: `AddEntity` proposals must reject whitespace-only names the
/// same way the normal `create` handler does, with zero net writes.
#[tokio::test]
async fn apply_add_entity_rejects_whitespace_name_without_write() {
    let (rt, tok) = setup();
    ensure_schema(&rt).await;

    let proposal_id = Uuid::new_v4();
    let changeset = ProposalChangeset::AddEntity {
        entity: EntityDraft {
            kind: "concept".to_string(),
            name: "   ".to_string(),
            description: None,
            properties: None,
            tags: vec![],
        },
    };

    seed_proposal_created_event(&rt, &tok, proposal_id, changeset).await;
    insert_projection_row(&rt, &tok, proposal_id, "approved").await;

    let entities_before = rt
        .list_entities(&tok, None, None, 100, 0)
        .await
        .expect("list_entities");

    let registry = build_registry(&rt);
    let worker = ProposalApplyWorker::new(rt.clone());
    worker
        .maybe_apply(&tok, proposal_id, &registry, None)
        .await
        .expect("maybe_apply must succeed (errors emitted as ProposalApplied{Failed})");

    let entities_after = rt
        .list_entities(&tok, None, None, 100, 0)
        .await
        .expect("list_entities");
    assert_eq!(
        entities_before.len(),
        entities_after.len(),
        "#424: whitespace-only name must result in zero net writes"
    );

    let event_store = rt.events(&tok).expect("event store");
    let applied_events = event_store
        .query_events(
            EventFilter {
                kinds: vec![EventKind::ProposalApplied],
                payload_proposal_id: Some(proposal_id),
                ..Default::default()
            },
            PageRequest {
                offset: 0,
                limit: 10,
            },
        )
        .await
        .expect("query events");
    assert_eq!(applied_events.items.len(), 1);
    let payload_str = applied_events.items[0].payload.to_string();
    assert!(
        payload_str.contains("name must not be empty"),
        "#424: failure payload must mention the empty-name guard; got: {payload_str}"
    );
}

// ---- Write-budget tests ------------------------------------------------

fn make_entity_draft(name: &str) -> EntityDraft {
    EntityDraft {
        kind: "concept".to_string(),
        name: name.to_string(),
        description: None,
        properties: None,
        tags: vec![],
    }
}

/// Over-budget flat Compound: 3 AddEntity steps, budget=Some(2).
/// Expects: ProposalApplied{Failed} with WriteBudgetExceeded, zero new entities.
#[tokio::test]
async fn budget_exceeded_flat_compound_creates_zero_rows() {
    let (rt, tok) = setup();
    ensure_schema(&rt).await;

    let proposal_id = Uuid::new_v4();
    let changeset = ProposalChangeset::Compound {
        steps: vec![
            ProposalChangeset::AddEntity {
                entity: make_entity_draft("BudgetA"),
            },
            ProposalChangeset::AddEntity {
                entity: make_entity_draft("BudgetB"),
            },
            ProposalChangeset::AddEntity {
                entity: make_entity_draft("BudgetC"),
            },
        ],
    };

    seed_proposal_created_event(&rt, &tok, proposal_id, changeset).await;
    insert_projection_row(&rt, &tok, proposal_id, "approved").await;

    let entities_before = rt
        .list_entities(&tok, None, None, 100, 0)
        .await
        .expect("list_entities");

    let registry = build_registry(&rt);
    let worker = ProposalApplyWorker::new(rt.clone());
    worker
        .maybe_apply(&tok, proposal_id, &registry, Some(2))
        .await
        .expect("maybe_apply must succeed (budget error emitted as ProposalApplied{Failed})");

    // Verify: ProposalApplied{Failed} was emitted.
    let event_store = rt.events(&tok).expect("event store");
    let applied_events = event_store
        .query_events(
            EventFilter {
                kinds: vec![EventKind::ProposalApplied],
                payload_proposal_id: Some(proposal_id),
                ..Default::default()
            },
            PageRequest {
                offset: 0,
                limit: 10,
            },
        )
        .await
        .expect("query events");
    assert_eq!(
        applied_events.items.len(),
        1,
        "budget: ProposalApplied event must be emitted on over-budget"
    );
    // #423: multi-step Compound is now rejected for containment before the
    // budget check ever runs, so the failure reason is the containment
    // message rather than WriteBudgetExceeded. The all-or-nothing outcome
    // (zero new entity rows) is what this test actually guards.
    let payload_str = applied_events.items[0].payload.to_string();
    assert!(
        payload_str.contains("WriteBudgetExceeded")
            || payload_str.contains("write budget exceeded")
            || payload_str.contains("multi-step Compound"),
        "budget: failure payload must mention WriteBudgetExceeded or multi-step Compound; got: {payload_str}"
    );

    // Verify: zero new entity rows (all-or-nothing guarantee).
    let entities_after = rt
        .list_entities(&tok, None, None, 100, 0)
        .await
        .expect("list_entities");
    assert_eq!(
        entities_before.len(),
        entities_after.len(),
        "budget: over-budget apply must create zero new entity rows"
    );
}

/// #423 superseded this scenario: a 2-step Compound (previously "in-budget,
/// applies fully") is now rejected outright as a multi-step Compound before
/// the budget check runs, regardless of budget. Renamed from
/// `budget_in_budget_flat_compound_applies_fully` to reflect the new contract.
#[tokio::test]
async fn budget_in_budget_flat_compound_is_rejected_as_multi_step() {
    let (rt, tok) = setup();
    ensure_schema(&rt).await;

    let proposal_id = Uuid::new_v4();
    let changeset = ProposalChangeset::Compound {
        steps: vec![
            ProposalChangeset::AddEntity {
                entity: make_entity_draft("InBudgetA"),
            },
            ProposalChangeset::AddEntity {
                entity: make_entity_draft("InBudgetB"),
            },
        ],
    };

    seed_proposal_created_event(&rt, &tok, proposal_id, changeset).await;
    insert_projection_row(&rt, &tok, proposal_id, "approved").await;

    let registry = build_registry(&rt);
    let worker = ProposalApplyWorker::new(rt.clone());
    worker
        .maybe_apply(&tok, proposal_id, &registry, Some(2))
        .await
        .expect("maybe_apply must succeed (rejection emitted as ProposalApplied{Failed})");

    let entities = rt
        .list_entities(&tok, None, None, 100, 0)
        .await
        .expect("list_entities");
    assert!(
        !entities.iter().any(|e| e.name == "InBudgetA"),
        "#423: multi-step Compound must not apply any step, including InBudgetA"
    );
    assert!(
        !entities.iter().any(|e| e.name == "InBudgetB"),
        "#423: multi-step Compound must not apply any step, including InBudgetB"
    );
}

/// Nested Compound: outer has 1 AddEntity + inner Compound with 2 AddEntity.
/// Now rejected as multi-step Compound (#423) before the budget check runs;
/// zero-write invariant still holds either way.
#[tokio::test]
async fn budget_nested_compound_counts_recursively() {
    let (rt, tok) = setup();
    ensure_schema(&rt).await;

    let proposal_id = Uuid::new_v4();
    let changeset = ProposalChangeset::Compound {
        steps: vec![
            ProposalChangeset::AddEntity {
                entity: make_entity_draft("NestedOuter"),
            },
            ProposalChangeset::Compound {
                steps: vec![
                    ProposalChangeset::AddEntity {
                        entity: make_entity_draft("NestedInnerA"),
                    },
                    ProposalChangeset::AddEntity {
                        entity: make_entity_draft("NestedInnerB"),
                    },
                ],
            },
        ],
    };

    seed_proposal_created_event(&rt, &tok, proposal_id, changeset).await;
    insert_projection_row(&rt, &tok, proposal_id, "approved").await;

    let entities_before = rt
        .list_entities(&tok, None, None, 100, 0)
        .await
        .expect("list_entities");

    let registry = build_registry(&rt);
    let worker = ProposalApplyWorker::new(rt.clone());
    worker
        .maybe_apply(&tok, proposal_id, &registry, Some(2))
        .await
        .expect("maybe_apply must succeed (error as ProposalApplied{Failed})");

    let entities_after = rt
        .list_entities(&tok, None, None, 100, 0)
        .await
        .expect("list_entities");
    assert_eq!(
        entities_before.len(),
        entities_after.len(),
        "budget: nested over-budget must create zero rows"
    );
}

/// Some(0) budget: AddEdge-only changeset still applies; no new entity rows needed.
#[tokio::test]
async fn budget_some_zero_allows_edge_only_changeset() {
    let (rt, tok) = setup();
    ensure_schema(&rt).await;

    // Pre-create two entities outside the proposal.
    let e1 = rt
        .create_entity_with_embedding_report(&tok, "concept", None, "EdgeSrc", None, None, vec![])
        .await
        .map(|(record, _report)| record)
        .expect("create e1");
    let e2 = rt
        .create_entity_with_embedding_report(&tok, "concept", None, "EdgeDst", None, None, vec![])
        .await
        .map(|(record, _report)| record)
        .expect("create e2");

    let proposal_id = Uuid::new_v4();
    let changeset = ProposalChangeset::AddEdge {
        source: Id128::from_u128(e1.id.as_u128()),
        target: Id128::from_u128(e2.id.as_u128()),
        relation: khive_types::EdgeRelation::Extends,
        weight: Some(1.0),
        metadata: None,
    };

    seed_proposal_created_event(&rt, &tok, proposal_id, changeset).await;
    insert_projection_row(&rt, &tok, proposal_id, "approved").await;

    let registry = build_registry(&rt);
    let worker = ProposalApplyWorker::new(rt.clone());
    worker
        .maybe_apply(&tok, proposal_id, &registry, Some(0))
        .await
        .expect("maybe_apply must succeed");

    // Verify edge was created despite budget=Some(0).
    let edges = rt
        .list_edges(
            &tok,
            khive_runtime::EdgeListFilter {
                source_id: Some(e1.id),
                ..Default::default()
            },
            100,
            0,
        )
        .await
        .expect("list_edges");
    assert!(
        !edges.is_empty(),
        "budget: Some(0) must not block AddEdge-only changeset"
    );
}

/// WriteBudget unit test: consume_new_entry() honours the limit.
#[test]
fn write_budget_consume_enforces_limit() {
    let mut budget = WriteBudget::new(Some(2));
    assert!(budget.consume_new_entry().is_ok(), "first consume ok");
    assert!(budget.consume_new_entry().is_ok(), "second consume ok");
    let err = budget.consume_new_entry().expect_err("third must fail");
    match err {
        RuntimeError::WriteBudgetExceeded {
            max_new_entries,
            attempted_new_entries,
        } => {
            assert_eq!(max_new_entries, 2);
            assert_eq!(attempted_new_entries, 3);
        }
        other => panic!("unexpected error: {other}"),
    }
}

/// WriteBudget unit test: None budget never fails.
#[test]
fn write_budget_none_is_unlimited() {
    let mut budget = WriteBudget::new(None);
    for _ in 0..1000 {
        assert!(budget.consume_new_entry().is_ok());
    }
}

/// count_new_entries unit test: flat and nested Compound.
#[test]
fn count_new_entries_recursive() {
    let flat = ProposalChangeset::Compound {
        steps: vec![
            ProposalChangeset::AddEntity {
                entity: make_entity_draft("X"),
            },
            ProposalChangeset::AddNote {
                note: khive_types::NoteDraft {
                    kind: "observation".to_string(),
                    name: None,
                    content: "c".to_string(),
                    properties: None,
                },
            },
            ProposalChangeset::AddEdge {
                source: Id128::from_u128(0),
                target: Id128::from_u128(1),
                relation: khive_types::EdgeRelation::Extends,
                weight: None,
                metadata: None,
            },
        ],
    };
    assert_eq!(
        count_new_entries(&flat),
        2,
        "AddEntity + AddNote = 2; AddEdge = 0"
    );

    let nested = ProposalChangeset::Compound {
        steps: vec![
            ProposalChangeset::AddEntity {
                entity: make_entity_draft("Y"),
            },
            ProposalChangeset::Compound {
                steps: vec![
                    ProposalChangeset::AddEntity {
                        entity: make_entity_draft("Z"),
                    },
                    ProposalChangeset::AddNote {
                        note: khive_types::NoteDraft {
                            kind: "observation".to_string(),
                            name: None,
                            content: "c".to_string(),
                            properties: None,
                        },
                    },
                ],
            },
        ],
    };
    assert_eq!(count_new_entries(&nested), 3, "1 + 2 nested = 3");
}

struct ProposalMetadataFixture {
    runtime: KhiveRuntime,
    token: NamespaceToken,
    registry: VerbRegistry,
    source: Uuid,
    target: Uuid,
    relation: &'static str,
}

impl ProposalMetadataFixture {
    async fn new(source_kind: &str, target_kind: &str, relation: &'static str) -> Self {
        let runtime = KhiveRuntime::new(khive_runtime::RuntimeConfig {
            db_path: None,
            ..khive_runtime::RuntimeConfig::no_embeddings()
        })
        .unwrap();
        ensure_schema(&runtime).await;
        let token = runtime.authorize(Namespace::local()).unwrap();
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("local".into()));
        builder.register(crate::KgPack::new(runtime.clone()));
        let registry = builder.build().unwrap();
        let source = runtime
            .create_entity_with_embedding_report(
                &token,
                source_kind,
                None,
                "MetadataSource",
                None,
                None,
                vec![],
            )
            .await
            .unwrap()
            .0
            .id;
        let target = runtime
            .create_entity_with_embedding_report(
                &token,
                target_kind,
                None,
                "MetadataTarget",
                None,
                None,
                vec![],
            )
            .await
            .unwrap()
            .0
            .id;
        registry
            .dispatch(
                "create",
                serde_json::json!({"kind":"observation", "content":"Unchanged metadata fixture note"}),
            )
            .await
            .unwrap();
        let fixture = Self {
            runtime,
            token,
            registry,
            source,
            target,
            relation,
        };
        fixture.reset_edge().await;
        fixture
    }

    fn link_args(&self, metadata: Option<serde_json::Value>) -> serde_json::Value {
        let mut args = serde_json::json!({
            "source_id":self.source, "target_id":self.target,
            "relation":self.relation, "weight":0.25
        });
        if let Some(metadata) = metadata {
            args["metadata"] = metadata;
        }
        args
    }

    async fn reset_edge(&self) {
        let mut args = self.link_args(Some(
            serde_json::json!({"fixture":"before", "optional":false}),
        ));
        args["weight"] = serde_json::json!(0.75);
        self.registry.dispatch("link", args).await.unwrap();
    }

    async fn domain_rows(&self) -> serde_json::Value {
        let mut reader = self.runtime.sql().reader().await.unwrap();
        let mut snapshots = Vec::new();
        for table in ["entities", "notes", "graph_edges"] {
            let rows = reader
                .query_all(SqlStatement::new(
                    format!("SELECT * FROM {table} ORDER BY id"),
                    vec![],
                ))
                .await
                .unwrap();
            assert!(
                !rows.is_empty(),
                "{table} must have a nonempty refusal baseline"
            );
            snapshots.push(serde_json::json!({"table":table, "rows":rows}));
        }
        serde_json::json!(snapshots)
    }

    async fn edge(&self) -> serde_json::Value {
        let rows = self
            .runtime
            .list_edges(
                &self.token,
                EdgeListFilter {
                    source_id: Some(self.source),
                    target_id: Some(self.target),
                    ..Default::default()
                },
                10,
                0,
            )
            .await
            .unwrap();
        assert_eq!(rows.len(), 1, "the fixture has one natural-key edge");
        serde_json::to_value(&rows[0]).unwrap()
    }

    async fn propose(&self, metadata: Option<serde_json::Value>) -> Uuid {
        let mut changeset = serde_json::json!({
            "kind":"add_edge", "source":self.source, "target":self.target,
            "relation":self.relation, "weight":0.25
        });
        if let Some(value) = &metadata {
            changeset["metadata"] = value.clone();
        }
        let response = self
            .registry
            .dispatch(
                "propose",
                serde_json::json!({
                    "title":"Edge metadata intent", "description":"Preserve supplied edge metadata",
                    "changeset":changeset
                }),
            )
            .await
            .unwrap();
        let id = Uuid::parse_str(response["full_id"].as_str().unwrap()).unwrap();
        let stored = self
            .runtime
            .events(&self.token)
            .unwrap()
            .query_events(
                EventFilter {
                    kinds: vec![EventKind::ProposalCreated],
                    payload_proposal_id: Some(id),
                    ..Default::default()
                },
                PageRequest {
                    offset: 0,
                    limit: 10,
                },
            )
            .await
            .unwrap();
        assert_eq!(stored.items.len(), 1);
        let intent = &stored.items[0].payload["changeset"];
        assert_eq!(intent["source"], self.source.to_string());
        assert_eq!(intent["target"], self.target.to_string());
        assert_eq!(intent["relation"], self.relation);
        assert_eq!(intent["weight"], 0.25);
        assert_eq!(
            intent.get("metadata"),
            metadata.as_ref().filter(|value| !value.is_null()),
            "the immutable proposal event must retain the caller's metadata"
        );
        id
    }

    async fn approve(&self, id: Uuid) -> khive_types::ApplyResult {
        self.registry
            .dispatch("review", serde_json::json!({"id":id,"decision":"approve"}))
            .await
            .unwrap();
        let applied = self
            .runtime
            .events(&self.token)
            .unwrap()
            .query_events(
                EventFilter {
                    kinds: vec![EventKind::ProposalApplied],
                    payload_proposal_id: Some(id),
                    ..Default::default()
                },
                PageRequest {
                    offset: 0,
                    limit: 10,
                },
            )
            .await
            .unwrap();
        assert_eq!(
            applied.items.len(),
            1,
            "read the actual apply outcome, not review's acknowledgement"
        );
        let payload: khive_types::ProposalAppliedPayload =
            serde_json::from_value(applied.items[0].payload.clone()).unwrap();
        assert_eq!(payload.proposal_id, Id128::from_u128(id.as_u128()));
        payload.result
    }

    async fn assert_success(
        &self,
        metadata: Option<serde_json::Value>,
        expected: serde_json::Value,
    ) {
        self.registry
            .dispatch("link", self.link_args(metadata.clone()))
            .await
            .unwrap();
        let direct = self.edge().await;
        assert_eq!(
            direct["metadata"], expected,
            "direct link is the compatibility control"
        );
        self.reset_edge().await;
        let before = self.edge().await;
        let id = self.propose(metadata).await;
        assert_eq!(
            self.edge().await,
            before,
            "proposing must not write the edge"
        );
        let result = self.approve(id).await;
        let edge = self.edge().await;
        let khive_types::ApplyResult::Success { created_records } = result else {
            panic!("expected an applied edge, got {result:?}");
        };
        assert_eq!(
            created_records,
            vec![Id128::from_u128(
                Uuid::parse_str(edge["id"].as_str().unwrap())
                    .unwrap()
                    .as_u128()
            )]
        );
        assert_eq!(
            edge["id"], before["id"],
            "existing natural-key identity is retained"
        );
        assert_eq!(
            edge["metadata"], expected,
            "proposal metadata must reach the persisted edge"
        );
        assert_eq!(edge["metadata"], direct["metadata"]);
        assert_eq!(edge["weight"], direct["weight"]);
        assert_eq!(edge["weight"], 0.25);
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn proposal_add_edge_metadata_round_trips_and_matches_link() {
    let rich = serde_json::json!({"optional":false, "context":{"values":[1,true,null], "label":"evidence"}});
    ProposalMetadataFixture::new("concept", "concept", "extends")
        .await
        .assert_success(Some(rich.clone()), rich)
        .await;
    for kind in [
        "build",
        "runtime",
        "data",
        "artifact",
        "tooling",
        "normative",
    ] {
        let explicit =
            serde_json::json!({"dependency_kind":kind,"optional":true,"purpose":"supplied"});
        ProposalMetadataFixture::new("project", "project", "depends_on")
            .await
            .assert_success(Some(explicit.clone()), explicit)
            .await;
    }
    ProposalMetadataFixture::new("project", "project", "depends_on")
        .await
        .assert_success(
            Some(serde_json::json!({"optional":false,"context":"inferred"})),
            serde_json::json!({"optional":false,"context":"inferred","dependency_kind":"build"}),
        )
        .await;
    let no_default = serde_json::json!({"optional":true,"context":"no inferred qualifier"});
    ProposalMetadataFixture::new("service", "project", "depends_on")
        .await
        .assert_success(Some(no_default.clone()), no_default)
        .await;
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn proposal_add_edge_metadata_invalid_values_match_link_without_domain_writes() {
    let cases = [
        (
            "depends_on",
            serde_json::json!("not an object"),
            "metadata must be a JSON object",
        ),
        (
            "depends_on",
            serde_json::json!([]),
            "metadata must be a JSON object",
        ),
        (
            "depends_on",
            serde_json::json!(42),
            "metadata must be a JSON object",
        ),
        (
            "depends_on",
            serde_json::json!(false),
            "metadata must be a JSON object",
        ),
        (
            "depends_on",
            serde_json::json!({"optional":null}),
            "metadata.optional must be a boolean",
        ),
        (
            "depends_on",
            serde_json::json!({"optional":"yes"}),
            "metadata.optional must be a boolean",
        ),
        (
            "depends_on",
            serde_json::json!({"optional":1}),
            "metadata.optional must be a boolean",
        ),
        (
            "depends_on",
            serde_json::json!({"dependency_kind":null}),
            "dependency_kind must be a string",
        ),
        (
            "depends_on",
            serde_json::json!({"dependency_kind":7}),
            "dependency_kind must be a string",
        ),
        (
            "depends_on",
            serde_json::json!({"dependency_kind":"unknown"}),
            "unknown dependency_kind",
        ),
        (
            "extends",
            serde_json::json!({"dependency_kind":"runtime"}),
            "dependency_kind is only valid on depends_on",
        ),
    ];
    for (relation, metadata, reason) in cases {
        let kind = if relation == "depends_on" {
            "project"
        } else {
            "concept"
        };
        let fixture = ProposalMetadataFixture::new(kind, kind, relation).await;
        let before = fixture.domain_rows().await;
        let direct = fixture
            .registry
            .dispatch("link", fixture.link_args(Some(metadata.clone())))
            .await
            .expect_err("direct link must refuse invalid metadata");
        assert!(matches!(&direct, RuntimeError::InvalidInput(_)));
        assert!(direct.to_string().contains(reason), "{direct}");
        assert_eq!(fixture.domain_rows().await, before);
        let id = fixture.propose(Some(metadata)).await;
        assert_eq!(
            fixture.domain_rows().await,
            before,
            "draft creation must not mutate domain rows"
        );
        let result = fixture.approve(id).await;
        let khive_types::ApplyResult::Failed {
            error,
            applied_step_count,
        } = result
        else {
            panic!("invalid metadata must fail at apply before writes, got {result:?}");
        };
        assert_eq!(applied_step_count, 0);
        assert_eq!(
            error,
            direct.to_string(),
            "both routes must use the same metadata validator"
        );
        assert_eq!(
            fixture.domain_rows().await,
            before,
            "refused apply must preserve all domain rows"
        );
        let projection = ProposalsProjectionWorker::new(fixture.runtime.clone())
            .get_proposal_row(&fixture.token, id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            projection.status, "approved",
            "retain the existing failed-apply lifecycle"
        );
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn proposal_add_edge_metadata_absent_null_and_empty_follow_link() {
    for metadata in [
        None,
        Some(serde_json::Value::Null),
        Some(serde_json::json!({})),
    ] {
        let ordinary = metadata
            .clone()
            .filter(|value| !value.is_null())
            .unwrap_or(serde_json::Value::Null);
        ProposalMetadataFixture::new("concept", "concept", "extends")
            .await
            .assert_success(metadata.clone(), ordinary.clone())
            .await;
        ProposalMetadataFixture::new("project", "project", "depends_on")
            .await
            .assert_success(
                metadata.clone(),
                serde_json::json!({"dependency_kind":"build"}),
            )
            .await;
        ProposalMetadataFixture::new("service", "project", "depends_on")
            .await
            .assert_success(metadata, ordinary)
            .await;
    }
}

mod supersede_liveness {
    use super::*;
    use khive_runtime::{AtomicOpFailure, AtomicRunOutcome, EventAttribution, RuntimeConfig};
    use khive_storage::{Event, LinkId, Note};
    use khive_types::{
        ApplyResult, EdgeRelation, ProposalAppliedPayload, ProposalDecision,
        ProposalReviewedPayload, SubstrateKind,
    };
    use serde_json::{json, Value};

    struct Fixture {
        runtime: KhiveRuntime,
        registry: VerbRegistry,
        reviewer: NamespaceToken,
        old: Uuid,
        new: Uuid,
        notes: [Uuid; 2],
        invalid: Vec<Uuid>,
    }

    impl Fixture {
        async fn new() -> Self {
            let runtime = KhiveRuntime::new(RuntimeConfig {
                db_path: None,
                packs: vec!["kg".into()],
                brain_profile: None,
                actor_id: Some("apply-reviewer".into()),
                events_split: None,
                ..RuntimeConfig::no_embeddings()
            })
            .unwrap();
            let reviewer = runtime.authorize(Namespace::local()).unwrap();
            let mut builder = VerbRegistryBuilder::new();
            builder.with_actor_id(Some("apply-proposer".into()));
            builder.register(crate::KgPack::new(runtime.clone()));
            let registry = builder.build().unwrap();
            runtime.install_edge_rules(registry.all_edge_rules());
            let mut fixture = Self {
                runtime,
                registry,
                reviewer,
                old: Uuid::nil(),
                new: Uuid::nil(),
                notes: [Uuid::nil(); 2],
                invalid: Vec::new(),
            };
            fixture.old = fixture.entity("Old", "local").await;
            fixture.new = fixture.entity("New", "local").await;
            for index in 0..2 {
                fixture.notes[index] = id(&fixture
                    .call(
                        "create",
                        json!({
                            "kind": "observation", "content": format!("Live ordinary note {index}"),
                            "skip_dedup_check": true
                        }),
                    )
                    .await);
                let stored = fixture
                    .runtime
                    .notes(&fixture.reviewer)
                    .unwrap()
                    .get_note(fixture.notes[index])
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(stored.kind, "observation");
                assert!(stored.deleted_at.is_none());
            }
            let memory = Note::new("local", "memory", "Typed memory-note substrate");
            fixture
                .runtime
                .notes(&fixture.reviewer)
                .unwrap()
                .upsert_note(memory.clone())
                .await
                .unwrap();
            assert_eq!(
                serde_json::to_value(
                    fixture
                        .runtime
                        .notes(&fixture.reviewer)
                        .unwrap()
                        .get_note(memory.id)
                        .await
                        .unwrap()
                        .unwrap()
                )
                .unwrap(),
                serde_json::to_value(&memory).unwrap()
            );
            let linked = fixture
                .call(
                    "link",
                    json!({
                        "source_id": fixture.old, "target_id": fixture.new, "relation": "contains"
                    }),
                )
                .await;
            let edge_id = id(&linked);
            let edge = fixture
                .runtime
                .graph(&fixture.reviewer)
                .unwrap()
                .get_edge(LinkId(edge_id))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(edge.relation, EdgeRelation::Contains);
            let entity_event = fixture
                .events(EventFilter {
                    kinds: vec![EventKind::EntityCreated],
                    target_id: Some(fixture.old),
                    ..Default::default()
                })
                .await;
            assert_eq!(entity_event.len(), 1);
            let deleted = fixture.entity("Already deleted", "local").await;
            fixture.call("delete", json!({"id": deleted})).await;
            fixture.invalid = vec![
                Uuid::new_v4(),
                fixture.notes[0],
                memory.id,
                edge_id,
                entity_event[0].id,
                deleted,
            ];
            for invalid in &fixture.invalid {
                assert!(matches!(
                    fixture
                        .runtime
                        .get_entity(&fixture.reviewer, *invalid)
                        .await,
                    Err(RuntimeError::NotFound(_))
                ));
            }
            // Real immutable proposal history and the production projection predate every case.
            fixture
                .call(
                    "propose",
                    json!({
                        "title": "Retained history", "description": "Persisted unrelated proposal", "changeset": {"kind": "add_entity",
                            "entity": {"kind": "concept", "name": "Unapplied history"}}
                    }),
                )
                .await;
            let domain = fixture.domain().await;
            for key in ["entities", "notes", "edges", "entity_fts", "note_fts"] {
                assert!(
                    !domain[key].as_array().unwrap().is_empty(),
                    "nonempty {key}"
                );
            }
            assert!(!fixture.events(EventFilter::default()).await.is_empty());
            fixture
        }

        async fn call(&self, verb: &str, params: Value) -> Value {
            self.registry.dispatch(verb, params).await.unwrap()
        }

        async fn entity(&self, name: &str, namespace: &str) -> Uuid {
            let result = self
                .call(
                    "create",
                    json!({
                        "kind": "concept", "name": name, "namespace": namespace,
                        "description": format!("Searchable {name} entity"),
                        "properties": {"fixture": name}, "skip_dedup_check": true
                    }),
                )
                .await;
            let id = id(&result);
            let stored = self.runtime.get_entity(&self.reviewer, id).await.unwrap();
            assert_eq!(stored.namespace, namespace);
            assert!(stored.deleted_at.is_none());
            id
        }

        async fn domain(&self) -> Value {
            let mut reader = self.runtime.sql().reader().await.unwrap();
            let mut result = serde_json::Map::new();
            for (name, query) in [
                ("entities", "SELECT * FROM entities ORDER BY id"),
                ("notes", "SELECT * FROM notes ORDER BY id"),
                ("edges", "SELECT * FROM graph_edges ORDER BY id"),
                (
                    "entity_fts",
                    "SELECT rowid, * FROM fts_entities ORDER BY rowid",
                ),
                ("note_fts", "SELECT rowid, * FROM fts_notes ORDER BY rowid"),
            ] {
                let rows = reader
                    .query_all(SqlStatement::new(query, vec![]))
                    .await
                    .unwrap();
                result.insert(name.into(), serde_json::to_value(rows).unwrap());
            }
            Value::Object(result)
        }

        async fn events(&self, filter: EventFilter) -> Vec<Event> {
            let store = self.runtime.events(&self.reviewer).unwrap();
            let page = store
                .query_events(
                    filter.clone(),
                    PageRequest {
                        limit: 1000,
                        offset: 0,
                    },
                )
                .await
                .unwrap();
            assert_eq!(
                store.count_events(filter).await.unwrap(),
                page.items.len() as u64
            );
            page.items
        }

        async fn projection(&self, proposal: Uuid) -> Value {
            let rows = self.runtime.sql().reader().await.unwrap().query_all(SqlStatement::new(
                "SELECT proposal_id, namespace, proposer, title, status, created_at, CASE WHEN proposal_id = ?1 THEN NULL ELSE updated_at END AS updated_at, expiry, last_decision, review_count, approve_count, reject_count FROM proposals_open ORDER BY proposal_id",
                vec![SqlValue::Text(proposal.to_string())],
            )).await.unwrap();
            // Only this proposal's updated_at may change during applying -> approved.
            // Every other projection row, timestamp and review counter stays exact.
            assert!(!rows.is_empty());
            serde_json::to_value(rows).unwrap()
        }

        async fn approve(&self, proposal: Uuid) {
            let projection = ProposalsProjectionWorker::new(self.runtime.clone());
            let open = projection
                .get_proposal_row(&self.reviewer, proposal)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(open.status, "open");
            assert_eq!(open.proposer, "apply-proposer");
            assert_ne!(open.proposer, self.reviewer.actor().id);
            let payload = ProposalReviewedPayload {
                proposal_id: Id128::from_u128(proposal.as_u128()),
                reviewer: self.reviewer.actor().id.clone(),
                decision: ProposalDecision::Approve,
                comment: Some("Approve before a separately scheduled apply".into()),
            };
            let mut event = Event::new(
                "local",
                "review",
                EventKind::ProposalReviewed,
                SubstrateKind::Entity,
                &payload.reviewer,
            );
            event.payload = serde_json::to_value(&payload).unwrap();
            event.aggregate_kind = Some("proposal".into());
            event.aggregate_id = Some(proposal);
            let expected = EventAttribution::from_token(&self.reviewer).stamp(event.clone());
            let (changed, event_id) = projection
                .reviewed_and_emit(&self.reviewer, &payload, event, true)
                .await
                .unwrap();
            assert!(changed);
            assert_eq!(event_id, expected.id);
            assert_eq!(
                self.runtime
                    .events(&self.reviewer)
                    .unwrap()
                    .get_event(event_id)
                    .await
                    .unwrap()
                    .unwrap(),
                expected
            );
            let approved = projection
                .get_proposal_row(&self.reviewer, proposal)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(approved.proposal_id, proposal.to_string());
            assert_eq!(approved.proposer, "apply-proposer");
            assert_eq!(approved.status, "approved");
            assert_eq!(approved.approve_count, 1);
            assert_eq!(approved.reject_count, 0);
            let counters = self
                .runtime
                .sql()
                .reader()
                .await
                .unwrap()
                .query_row(SqlStatement::new(
                    "SELECT review_count, last_decision FROM proposals_open WHERE proposal_id = ?1",
                    vec![SqlValue::Text(proposal.to_string())],
                ))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(counters.i64_or_none("review_count"), Some(1));
            assert_eq!(counters.text_or_none("last_decision"), Some("approve"));
            assert!(self.applied(proposal).await.is_empty());
        }

        async fn propose(&self, changeset: &ProposalChangeset) -> Uuid {
            let response = self
                .call(
                    "propose",
                    json!({
                        "title": "Apply-time entity liveness", "description": "Two stored entities",
                        "changeset": changeset
                    }),
                )
                .await;
            assert_eq!(response["status"], "open");
            let proposal = id(&response);
            self.approve(proposal).await;
            proposal
        }

        async fn historical(&self, changeset: ProposalChangeset) -> Uuid {
            let proposal = Uuid::new_v4();
            let payload = ProposalCreatedPayload {
                proposal_id: Id128::from_u128(proposal.as_u128()),
                proposer: "apply-proposer".into(),
                title: "Historical supersession".into(),
                description: "Persisted before entity-only admission".into(),
                changeset,
                reviewers: vec![],
                expiry: None,
                parent_id: None,
            };
            let mut event = Event::new(
                "local",
                "propose",
                EventKind::ProposalCreated,
                SubstrateKind::Entity,
                "apply-proposer",
            );
            event.payload = serde_json::to_value(&payload).unwrap();
            event.aggregate_kind = Some("proposal".into());
            event.aggregate_id = Some(proposal);
            let event = EventAttribution::from_token(&self.reviewer).stamp(event);
            let event_id = event.id;
            self.runtime
                .events(&self.reviewer)
                .unwrap()
                .append_event(event.clone())
                .await
                .unwrap();
            ProposalsProjectionWorker::new(self.runtime.clone())
                .on_proposal_created(
                    &self.reviewer,
                    proposal,
                    &payload.proposer,
                    &payload.title,
                    None,
                )
                .await
                .unwrap();
            assert_eq!(
                self.runtime
                    .events(&self.reviewer)
                    .unwrap()
                    .get_event(event_id)
                    .await
                    .unwrap()
                    .unwrap(),
                event
            );
            self.approve(proposal).await;
            proposal
        }

        async fn applied(&self, proposal: Uuid) -> Vec<Event> {
            self.events(EventFilter {
                kinds: vec![EventKind::ProposalApplied],
                payload_proposal_id: Some(proposal),
                ..Default::default()
            })
            .await
        }

        async fn failed_without_domain_write(&self, proposal: Uuid, raw_error: String) {
            let domain = self.domain().await;
            let projection = self.projection(proposal).await;
            let history = self.events(EventFilter::default()).await;
            assert!(self.applied(proposal).await.is_empty());
            ProposalApplyWorker::new(self.runtime.clone())
                .maybe_apply(&self.reviewer, proposal, &self.registry, None)
                .await
                .unwrap();
            let applied = self.applied(proposal).await;
            assert_eq!(applied.len(), 1);
            let payload: ProposalAppliedPayload =
                serde_json::from_value(applied[0].payload.clone()).unwrap();
            assert_eq!(payload.proposal_id, Id128::from_u128(proposal.as_u128()));
            assert_eq!(payload.applied_by, "system:propose-apply");
            assert_eq!(
                applied[0].actor,
                format!(
                    "{}:{}",
                    self.reviewer.actor().kind,
                    self.reviewer.actor().id
                )
            );
            assert_eq!(
                payload.result,
                ApplyResult::Failed {
                    error: RuntimeError::NotFound(raw_error).to_string(),
                    applied_step_count: 0
                }
            );
            assert_eq!(self.domain().await, domain);
            assert_eq!(self.projection(proposal).await, projection);
            let after = self.events(EventFilter::default()).await;
            assert_eq!(after.len(), history.len() + 1);
            for old in history {
                assert_eq!(after.iter().find(|event| event.id == old.id), Some(&old));
            }
        }

        async fn assert_edge(&self, source: Uuid, target: Uuid) {
            let graph = self.runtime.graph(&self.reviewer).unwrap();
            let edge = graph
                .get_edge_by_natural_key_including_deleted(
                    "local",
                    source,
                    target,
                    EdgeRelation::Supersedes,
                )
                .await
                .unwrap()
                .unwrap();
            assert_eq!(edge.source_id, source);
            assert_eq!(edge.target_id, target);
            assert_eq!(edge.relation, EdgeRelation::Supersedes);
            assert!(edge.deleted_at.is_none());
            assert!(graph
                .get_edge_by_natural_key_including_deleted(
                    "local",
                    target,
                    source,
                    EdgeRelation::Supersedes
                )
                .await
                .unwrap()
                .is_none());
        }
    }

    fn id(value: &Value) -> Uuid {
        let text = value["id"].as_str().unwrap();
        let id = Uuid::parse_str(text).unwrap();
        assert_eq!(text, id.to_string());
        id
    }

    fn supersede(old: Uuid, new: Uuid, nested: bool) -> ProposalChangeset {
        let step = ProposalChangeset::SupersedeEntity {
            old: Id128::from_u128(old.as_u128()),
            new: Id128::from_u128(new.as_u128()),
        };
        if nested {
            ProposalChangeset::Compound {
                steps: vec![ProposalChangeset::Compound { steps: vec![step] }],
            }
        } else {
            step
        }
    }

    #[tokio::test]
    async fn approved_supersession_refuses_deleted_and_merged_operands() {
        for old_operand in [true, false] {
            for merged in [false, true] {
                for nested in [false, true] {
                    let f = Fixture::new().await;
                    let proposal = f.propose(&supersede(f.old, f.new, nested)).await;
                    let invalid = if old_operand { f.old } else { f.new };
                    let detail = if merged {
                        let kept_name = if old_operand { "Old kept" } else { "New kept" };
                        let kept = f.entity(kept_name, "local").await;
                        f.call("merge", json!({"into_id": kept, "from_id": invalid}))
                            .await;
                        let tombstone = f
                            .runtime
                            .get_entity_including_deleted(&f.reviewer, invalid)
                            .await
                            .unwrap()
                            .unwrap();
                        assert!(tombstone.deleted_at.is_some());
                        assert_eq!(tombstone.merged_into, Some(kept));
                        format!("{invalid} was merged into {kept}; query the kept id")
                    } else {
                        f.call("delete", json!({"id": invalid})).await;
                        assert!(f
                            .runtime
                            .get_entity_including_deleted(&f.reviewer, invalid)
                            .await
                            .unwrap()
                            .unwrap()
                            .deleted_at
                            .is_some());
                        format!("entity {invalid}")
                    };
                    assert!(matches!(f.runtime.get_entity(&f.reviewer, invalid).await,
                        Err(RuntimeError::NotFound(message)) if message == detail));
                    f.failed_without_domain_write(
                        proposal,
                        format!("{invalid} does not name a live entity: {detail}"),
                    )
                    .await;
                }
            }
        }
    }

    #[tokio::test]
    async fn historical_supersession_refuses_non_entity_operands() {
        let f = Fixture::new().await;
        // Run the legal generic note pair first: omitting the entity precondition
        // must reach an erroneous successful apply, not an unrelated missing-ID refusal.
        for nested in [false, true] {
            let proposal = f
                .historical(supersede(f.notes[0], f.notes[1], nested))
                .await;
            f.failed_without_domain_write(
                proposal,
                format!(
                    "{} does not name a live entity: entity {}",
                    f.notes[0], f.notes[0]
                ),
            )
            .await;
        }
        for invalid in &f.invalid {
            for old_operand in [true, false] {
                for nested in [false, true] {
                    let (old, new) = if old_operand {
                        (*invalid, f.new)
                    } else {
                        (f.old, *invalid)
                    };
                    let proposal = f.historical(supersede(old, new, nested)).await;
                    f.failed_without_domain_write(
                        proposal,
                        format!("{invalid} does not name a live entity: entity {invalid}"),
                    )
                    .await;
                }
            }
        }
        // The underlying link contract admits note-to-note Supersedes; only the
        // proposal's entity precondition rejects this historical changeset.
        f.call(
            "link",
            json!({"source_id": f.notes[1], "target_id": f.notes[0],
            "relation": "supersedes"}),
        )
        .await;
        f.assert_edge(f.notes[1], f.notes[0]).await;
    }

    #[tokio::test]
    async fn approved_supersession_applies_cross_namespace_and_restored_entities() {
        let f = Fixture::new().await;
        let old = f.entity("Cross namespace old", "old-space").await;
        let new = f.entity("Cross namespace new", "new-space").await;
        let proposal = f.propose(&supersede(old, new, true)).await;
        let worker = ProposalApplyWorker::new(f.runtime.clone());
        worker
            .maybe_apply(&f.reviewer, proposal, &f.registry, None)
            .await
            .unwrap();
        f.assert_edge(new, old).await;
        let applied = f.applied(proposal).await;
        assert_eq!(applied.len(), 1);
        let payload: ProposalAppliedPayload =
            serde_json::from_value(applied[0].payload.clone()).unwrap();
        assert!(
            matches!(payload.result, ApplyResult::Success { ref created_records } if created_records.is_empty())
        );
        let row = ProposalsProjectionWorker::new(f.runtime.clone())
            .get_proposal_row(&f.reviewer, proposal)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.status, "applied");
        assert_eq!((row.approve_count, row.reject_count), (1, 0));
        let stable = f.domain().await;
        let history = f.events(EventFilter::default()).await;
        worker
            .maybe_apply(&f.reviewer, proposal, &f.registry, None)
            .await
            .unwrap();
        assert_eq!(f.domain().await, stable);
        assert_eq!(f.events(EventFilter::default()).await, history);

        let retry = f.propose(&supersede(f.old, f.new, false)).await;
        f.call("delete", json!({"id": f.old})).await;
        f.failed_without_domain_write(
            retry,
            format!("{} does not name a live entity: entity {}", f.old, f.old),
        )
        .await;
        let (restored, changed) = f
            .runtime
            .restore_entity(&f.reviewer, f.old)
            .await
            .unwrap()
            .unwrap();
        assert!(changed);
        assert_eq!(restored.id, f.old);
        assert!(restored.deleted_at.is_none());
        worker
            .maybe_apply(&f.reviewer, retry, &f.registry, None)
            .await
            .unwrap();
        f.assert_edge(f.new, f.old).await;
        let results = f.applied(retry).await;
        assert_eq!(results.len(), 2);
        let payloads: Vec<ProposalAppliedPayload> = results
            .iter()
            .map(|event| serde_json::from_value(event.payload.clone()).unwrap())
            .collect();
        assert_eq!(
            payloads
                .iter()
                .filter(|payload| matches!(payload.result, ApplyResult::Failed { .. }))
                .count(),
            1
        );
        assert_eq!(
            payloads
                .iter()
                .filter(|payload| matches!(payload.result, ApplyResult::Success { .. }))
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn prepared_supersession_rolls_back_after_either_endpoint_is_deleted() {
        for old_operand in [true, false] {
            let f = Fixture::new().await;
            let worker = ProposalApplyWorker::new(f.runtime.clone());
            let changeset = supersede(f.old, f.new, false);
            assert!(f
                .runtime
                .graph(&f.reviewer)
                .unwrap()
                .get_edge_by_natural_key_including_deleted(
                    "local",
                    f.new,
                    f.old,
                    EdgeRelation::Supersedes
                )
                .await
                .unwrap()
                .is_none());
            let prepared = worker
                .prepare_changeset(
                    &f.reviewer,
                    &changeset,
                    &f.registry,
                    &mut WriteBudget::new(None),
                )
                .await
                .unwrap();
            let super::super::worker::PreparedApply::Atomic { plans, .. } = prepared else {
                panic!("supersession uses the canonical atomic writer");
            };
            assert_eq!(plans.len(), 1);
            let invalid = if old_operand { f.old } else { f.new };
            f.call("delete", json!({"id": invalid})).await;
            let domain = f.domain().await;
            let history = f.events(EventFilter::default()).await;
            let outcome = khive_runtime::run_atomic_unit(f.runtime.sql().as_ref(), plans)
                .await
                .unwrap();
            assert!(
                matches!(
                    outcome,
                    AtomicRunOutcome::RolledBack {
                        failed_op_index: 0,
                        failure: AtomicOpFailure::GuardFailed { observed: 0, .. }
                    }
                ),
                "the applying writer must reject the stale endpoint: {outcome:?}"
            );
            assert_eq!(f.domain().await, domain);
            assert_eq!(f.events(EventFilter::default()).await, history);

            let healthy_old = f.entity("Healthy old", "local").await;
            let healthy_new = f.entity("Healthy new", "local").await;
            let prepared = worker
                .prepare_changeset(
                    &f.reviewer,
                    &supersede(healthy_old, healthy_new, false),
                    &f.registry,
                    &mut WriteBudget::new(None),
                )
                .await
                .unwrap();
            let super::super::worker::PreparedApply::Atomic { plans, .. } = prepared else {
                panic!("healthy supersession uses the same writer");
            };
            let links_before = f
                .events(EventFilter {
                    kinds: vec![EventKind::LinkCreated],
                    ..Default::default()
                })
                .await;
            let outcome = khive_runtime::run_atomic_unit(f.runtime.sql().as_ref(), plans)
                .await
                .unwrap();
            assert!(matches!(outcome, AtomicRunOutcome::Committed { .. }));
            f.assert_edge(healthy_new, healthy_old).await;
            let links_after = f
                .events(EventFilter {
                    kinds: vec![EventKind::LinkCreated],
                    ..Default::default()
                })
                .await;
            assert_eq!(links_after.len(), links_before.len() + 1);
            for prior in links_before {
                assert_eq!(
                    links_after.iter().find(|event| event.id == prior.id),
                    Some(&prior)
                );
            }
        }
    }
}
